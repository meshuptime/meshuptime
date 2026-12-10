package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/datasource/schema"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// dataSourceBase holds the client every data source needs.
type dataSourceBase struct {
	client *client.Client
}

func (d *dataSourceBase) Configure(_ context.Context, req datasource.ConfigureRequest, resp *datasource.ConfigureResponse) {
	if req.ProviderData == nil {
		return
	}
	c, ok := req.ProviderData.(*client.Client)
	if !ok {
		resp.Diagnostics.AddError("Unexpected provider data", fmt.Sprintf("Got %T, want *client.Client.", req.ProviderData))
		return
	}
	d.client = c
}

// ---- meshuptime_system ----------------------------------------------------------------------

var _ datasource.DataSourceWithConfigure = (*systemDataSource)(nil)

// NewSystemDataSource is the meshuptime_system data source.
func NewSystemDataSource() datasource.DataSource { return &systemDataSource{} }

type systemDataSource struct{ dataSourceBase }

type systemModel struct {
	NodeID           types.String `tfsdk:"node_id"`
	NodeName         types.String `tfsdk:"node_name"`
	Region           types.String `tfsdk:"region"`
	AppVersion       types.String `tfsdk:"app_version"`
	GitSHA           types.String `tfsdk:"git_sha"`
	SchemaVersion    types.Int64  `tfsdk:"schema_version"`
	CorrosionVersion types.String `tfsdk:"corrosion_version"`
	MeshMode         types.String `tfsdk:"mesh_mode"`
	StartedAt        types.String `tfsdk:"started_at"`
}

func (d *systemDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_system"
}

func (d *systemDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	str := func(desc string) schema.StringAttribute {
		return schema.StringAttribute{MarkdownDescription: desc, Computed: true}
	}
	resp.Schema = schema.Schema{
		MarkdownDescription: "The node at the provider's endpoint: its identity, build and mode.",
		Attributes: map[string]schema.Attribute{
			"node_id":           str("Node id."),
			"node_name":         str("Node name."),
			"region":            str("Region."),
			"app_version":       str("meshuptime version."),
			"git_sha":           str("Git commit of the build."),
			"schema_version":    schema.Int64Attribute{MarkdownDescription: "Storage schema version this build requires.", Computed: true},
			"corrosion_version": str("Pinned Corrosion release."),
			"mesh_mode":         str("`standalone` or `mesh`."),
			"started_at":        str("When the process started (RFC 3339)."),
		},
	}
}

func (d *systemDataSource) Read(ctx context.Context, _ datasource.ReadRequest, resp *datasource.ReadResponse) {
	s, err := d.client.System(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Could not read the system description", err.Error())
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &systemModel{
		NodeID:           types.StringValue(s.NodeID),
		NodeName:         types.StringValue(s.NodeName),
		Region:           types.StringValue(s.Region),
		AppVersion:       types.StringValue(s.AppVersion),
		GitSHA:           types.StringValue(s.GitSHA),
		SchemaVersion:    types.Int64Value(s.SchemaVersion),
		CorrosionVersion: types.StringValue(s.CorrosionVersion),
		MeshMode:         types.StringValue(s.MeshMode),
		StartedAt:        types.StringValue(s.StartedAt),
	})...)
}

// ---- meshuptime_nodes -----------------------------------------------------------------------

var _ datasource.DataSourceWithConfigure = (*nodesDataSource)(nil)

// NewNodesDataSource is the meshuptime_nodes data source.
func NewNodesDataSource() datasource.DataSource { return &nodesDataSource{} }

type nodesDataSource struct{ dataSourceBase }

type nodesModel struct {
	Nodes []nodeModel `tfsdk:"nodes"`
}

type nodeModel struct {
	ID            types.String  `tfsdk:"id"`
	Name          types.String  `tfsdk:"name"`
	Region        types.String  `tfsdk:"region"`
	DeploymentID  types.String  `tfsdk:"deployment_id"`
	AppVersion    types.String  `tfsdk:"app_version"`
	SchemaVersion types.Int64   `tfsdk:"schema_version"`
	Roles         types.List    `tfsdk:"roles"`
	Capabilities  types.List    `tfsdk:"capabilities"`
	Capacity      types.Int64   `tfsdk:"capacity"`
	Labels        types.Map     `tfsdk:"labels"`
	RegisteredAt  types.String  `tfsdk:"registered_at"`
	Local         types.Bool    `tfsdk:"local"`
	Liveness      types.String  `tfsdk:"liveness"`
	Ready         types.Bool    `tfsdk:"ready"`
	Latitude      types.Float64 `tfsdk:"latitude"`
	Longitude     types.Float64 `tfsdk:"longitude"`
}

func (d *nodesDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_nodes"
}

func (d *nodesDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	str := func(desc string) schema.StringAttribute {
		return schema.StringAttribute{MarkdownDescription: desc, Computed: true}
	}
	resp.Schema = schema.Schema{
		MarkdownDescription: "Every registered node, as the node at the provider's endpoint sees them.",
		Attributes: map[string]schema.Attribute{
			"nodes": schema.ListNestedAttribute{
				MarkdownDescription: "The nodes.",
				Computed:            true,
				NestedObject: schema.NestedAttributeObject{
					Attributes: map[string]schema.Attribute{
						"id":             str("Node id."),
						"name":           str("Node name."),
						"region":         str("Region."),
						"deployment_id":  str("Deployment id."),
						"app_version":    str("meshuptime version."),
						"schema_version": schema.Int64Attribute{MarkdownDescription: "Storage schema version.", Computed: true},
						"roles":          schema.ListAttribute{MarkdownDescription: "Roles.", ElementType: types.StringType, Computed: true},
						"capabilities":   schema.ListAttribute{MarkdownDescription: "Capabilities.", ElementType: types.StringType, Computed: true},
						"capacity":       schema.Int64Attribute{MarkdownDescription: "Capacity.", Computed: true},
						"labels":         schema.MapAttribute{MarkdownDescription: "Labels.", ElementType: types.StringType, Computed: true},
						"registered_at":  str("When the node registered (RFC 3339)."),
						"local":          schema.BoolAttribute{MarkdownDescription: "Whether this is the node at the provider's endpoint.", Computed: true},
						"liveness":       str("`self`, `unknown`, `alive`, `suspect`, `down` or `left`, as the serving node observes it."),
						"ready":          schema.BoolAttribute{MarkdownDescription: "Readiness from the node's latest heartbeat; null when unknown.", Computed: true},
						"latitude":       schema.Float64Attribute{MarkdownDescription: "Latitude, when the node has a location.", Computed: true},
						"longitude":      schema.Float64Attribute{MarkdownDescription: "Longitude, when the node has a location.", Computed: true},
					},
				},
			},
		},
	}
}

func (d *nodesDataSource) Read(ctx context.Context, _ datasource.ReadRequest, resp *datasource.ReadResponse) {
	list, err := d.client.Nodes(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Could not list nodes", err.Error())
		return
	}
	out := nodesModel{Nodes: make([]nodeModel, 0, len(list.Items))}
	for _, n := range list.Items {
		roles, diags := stringList(n.Roles)
		resp.Diagnostics.Append(diags...)
		caps, diags := stringList(n.Capabilities)
		resp.Diagnostics.Append(diags...)
		labels, diags := types.MapValueFrom(ctx, types.StringType, n.Labels)
		resp.Diagnostics.Append(diags...)
		m := nodeModel{
			ID:            types.StringValue(n.ID),
			Name:          types.StringValue(n.Name),
			Region:        types.StringValue(n.Region),
			DeploymentID:  types.StringValue(n.DeploymentID),
			AppVersion:    types.StringValue(n.AppVersion),
			SchemaVersion: types.Int64Value(n.SchemaVersion),
			Roles:         roles,
			Capabilities:  caps,
			Capacity:      types.Int64Value(n.Capacity),
			Labels:        labels,
			RegisteredAt:  types.StringValue(n.RegisteredAt),
			Local:         types.BoolValue(n.Local),
			Liveness:      types.StringValue(n.Liveness),
			Ready:         types.BoolPointerValue(n.Ready),
			Latitude:      types.Float64Null(),
			Longitude:     types.Float64Null(),
		}
		if n.Geo != nil {
			m.Latitude = types.Float64Value(n.Geo.Lat)
			m.Longitude = types.Float64Value(n.Geo.Lon)
		}
		out.Nodes = append(out.Nodes, m)
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &out)...)
}

// ---- meshuptime_mesh ------------------------------------------------------------------------

var _ datasource.DataSourceWithConfigure = (*meshDataSource)(nil)

// NewMeshDataSource is the meshuptime_mesh data source.
func NewMeshDataSource() datasource.DataSource { return &meshDataSource{} }

type meshDataSource struct{ dataSourceBase }

type meshModel struct {
	LocalNodeID   types.String `tfsdk:"local_node_id"`
	LocalIsolated types.Bool   `tfsdk:"local_isolated"`
	Peers         []peerModel  `tfsdk:"peers"`
}

type peerModel struct {
	ID            types.String `tfsdk:"id"`
	Name          types.String `tfsdk:"name"`
	Region        types.String `tfsdk:"region"`
	Liveness      types.String `tfsdk:"liveness"`
	AppVersion    types.String `tfsdk:"app_version"`
	SchemaVersion types.Int64  `tfsdk:"schema_version"`
	Ready         types.Bool   `tfsdk:"ready"`
}

func (d *meshDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mesh"
}

func (d *meshDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	str := func(desc string) schema.StringAttribute {
		return schema.StringAttribute{MarkdownDescription: desc, Computed: true}
	}
	resp.Schema = schema.Schema{
		MarkdownDescription: "The mesh as the node at the provider's endpoint sees it: itself and its peers' liveness.",
		Attributes: map[string]schema.Attribute{
			"local_node_id": str("The serving node's id."),
			"local_isolated": schema.BoolAttribute{
				MarkdownDescription: "The serving node's own storage reads are failing, so the peer liveness below is frozen.",
				Computed:            true,
			},
			"peers": schema.ListNestedAttribute{
				MarkdownDescription: "The nodes the serving node knows, with their liveness (`self` marks the serving node).",
				Computed:            true,
				NestedObject: schema.NestedAttributeObject{
					Attributes: map[string]schema.Attribute{
						"id":             str("Node id."),
						"name":           str("Node name."),
						"region":         str("Region."),
						"liveness":       str("`self`, `unknown`, `alive`, `suspect`, `down` or `left`."),
						"app_version":    str("meshuptime version."),
						"schema_version": schema.Int64Attribute{MarkdownDescription: "Storage schema version.", Computed: true},
						"ready":          schema.BoolAttribute{MarkdownDescription: "Readiness from the latest heartbeat; null when unknown.", Computed: true},
					},
				},
			},
		},
	}
}

func (d *meshDataSource) Read(ctx context.Context, _ datasource.ReadRequest, resp *datasource.ReadResponse) {
	m, err := d.client.Mesh(ctx)
	if err != nil {
		resp.Diagnostics.AddError("Could not read the mesh", err.Error())
		return
	}
	out := meshModel{
		LocalNodeID:   types.StringValue(m.LocalNodeID),
		LocalIsolated: types.BoolValue(m.LocalIsolated),
		Peers:         make([]peerModel, 0, len(m.Peers)),
	}
	for _, p := range m.Peers {
		out.Peers = append(out.Peers, peerModel{
			ID:            types.StringValue(p.ID),
			Name:          types.StringValue(p.Name),
			Region:        types.StringValue(p.Region),
			Liveness:      types.StringValue(p.Liveness),
			AppVersion:    types.StringValue(p.AppVersion),
			SchemaVersion: types.Int64Value(p.SchemaVersion),
			Ready:         types.BoolPointerValue(p.Ready),
		})
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &out)...)
}
