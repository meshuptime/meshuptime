// Package provider implements the meshuptime Terraform/OpenTofu provider.
package provider

import (
	"context"
	"os"

	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/provider"
	"github.com/hashicorp/terraform-plugin-framework/provider/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// Environment variables the provider configuration falls back to.
const (
	EnvEndpoint = "MESHUPTIME_ENDPOINT"
	EnvToken    = "MESHUPTIME_TOKEN"
)

var _ provider.Provider = (*meshuptimeProvider)(nil)

type meshuptimeProvider struct {
	version string
}

// New returns a provider factory for the given build version.
func New(version string) func() provider.Provider {
	return func() provider.Provider {
		return &meshuptimeProvider{version: version}
	}
}

type providerModel struct {
	Endpoint types.String `tfsdk:"endpoint"`
	Token    types.String `tfsdk:"token"`
}

func (p *meshuptimeProvider) Metadata(_ context.Context, _ provider.MetadataRequest, resp *provider.MetadataResponse) {
	resp.TypeName = "meshuptime"
	resp.Version = p.version
}

func (p *meshuptimeProvider) Schema(_ context.Context, _ provider.SchemaRequest, resp *provider.SchemaResponse) {
	resp.Schema = schema.Schema{
		MarkdownDescription: "Manage monitors, notification channels, maintenance windows, status pages and announcements, and read " +
			"its nodes and mesh.\n\nmeshuptime replicates writes between nodes asynchronously, so point the provider " +
			"at **one node** (not a load balancer): a monitor created on one node can be unknown to another for a moment.",
		Attributes: map[string]schema.Attribute{
			"endpoint": schema.StringAttribute{
				MarkdownDescription: "Base URL of one meshuptime node, e.g. `https://node-1.example.net`. " +
					"Falls back to `" + EnvEndpoint + "`.",
				Optional: true,
			},
			"token": schema.StringAttribute{
				MarkdownDescription: "Bearer token: grant the read and write scopes for the resources you manage (`monitors`, `notifications`, `incidents`, `status_pages`, `announcements`), plus `nodes:read`, `mesh:read` and " +
					"`system:read` for the corresponding data sources. A cluster token from `meshuptime tokens create` is recommended: " +
					"it belongs to the install, not to a user. Falls back to `" + EnvToken + "`.",
				Optional:  true,
				Sensitive: true,
			},
		},
	}
}

func (p *meshuptimeProvider) Configure(ctx context.Context, req provider.ConfigureRequest, resp *provider.ConfigureResponse) {
	var cfg providerModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if cfg.Endpoint.IsUnknown() {
		resp.Diagnostics.AddAttributeError(path.Root("endpoint"), "Unknown endpoint",
			"The endpoint must be known when the provider is configured; it cannot come from a resource created in the same run.")
	}
	if cfg.Token.IsUnknown() {
		resp.Diagnostics.AddAttributeError(path.Root("token"), "Unknown token",
			"The token must be known when the provider is configured; it cannot come from a resource created in the same run.")
	}
	if resp.Diagnostics.HasError() {
		return
	}

	endpoint := os.Getenv(EnvEndpoint)
	if !cfg.Endpoint.IsNull() {
		endpoint = cfg.Endpoint.ValueString()
	}
	token := os.Getenv(EnvToken)
	if !cfg.Token.IsNull() {
		token = cfg.Token.ValueString()
	}
	if endpoint == "" {
		resp.Diagnostics.AddAttributeError(path.Root("endpoint"), "Missing endpoint",
			"Set `endpoint` in the provider block or the "+EnvEndpoint+" environment variable.")
	}
	if token == "" {
		resp.Diagnostics.AddAttributeError(path.Root("token"), "Missing token",
			"Set `token` in the provider block or the "+EnvToken+" environment variable.")
	}
	if resp.Diagnostics.HasError() {
		return
	}

	c, err := client.New(client.Options{
		Endpoint:  endpoint,
		Token:     token,
		UserAgent: "terraform-provider-meshuptime/" + p.version + " (+" + req.TerraformVersion + ")",
	})
	if err != nil {
		resp.Diagnostics.AddAttributeError(path.Root("endpoint"), "Invalid provider configuration", err.Error())
		return
	}
	resp.ResourceData = c
	resp.DataSourceData = c
}

func (p *meshuptimeProvider) Resources(context.Context) []func() resource.Resource {
	return []func() resource.Resource{
		NewMonitorResource,
		channelResource,
		maintenanceResource,
		statusPageResource,
		announcementResource,
	}
}

func (p *meshuptimeProvider) DataSources(context.Context) []func() datasource.DataSource {
	return []func() datasource.DataSource{
		NewSystemDataSource,
		NewNodesDataSource,
		NewMeshDataSource,
	}
}
