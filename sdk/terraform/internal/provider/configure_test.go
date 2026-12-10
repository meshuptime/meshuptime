package provider

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/provider"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// str is a configuration value: a string, nil for null, or tftypes.UnknownValue.
func str(v any) tftypes.Value { return tftypes.NewValue(tftypes.String, v) }

func configure(t *testing.T, endpoint, token tftypes.Value) provider.ConfigureResponse {
	t.Helper()
	p := New("test")()
	var s provider.SchemaResponse
	p.Schema(context.Background(), provider.SchemaRequest{}, &s)
	cfg := tfsdk.Config{Schema: s.Schema, Raw: tftypes.NewValue(s.Schema.Type().TerraformType(context.Background()),
		map[string]tftypes.Value{"endpoint": endpoint, "token": token})}
	var resp provider.ConfigureResponse
	p.Configure(context.Background(), provider.ConfigureRequest{Config: cfg, TerraformVersion: "1.15.3"}, &resp)
	return resp
}

// seenBy is a node that records the Authorization and User-Agent it is sent.
func seenBy(t *testing.T) (string, func() (auth, ua string)) {
	var mu sync.Mutex
	var auth, ua string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		auth, ua = r.Header.Get("Authorization"), r.Header.Get("User-Agent")
		mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"node_id":"n1","node_name":"a","region":"r","app_version":"v","git_sha":"g","schema_version":1,` +
			`"corrosion_version":"c","mesh_mode":"standalone","started_at":"t"}`))
	}))
	t.Cleanup(srv.Close)
	return srv.URL, func() (string, string) { mu.Lock(); defer mu.Unlock(); return auth, ua }
}

// callWith makes one request with the client Configure produced.
func callWith(t *testing.T, resp provider.ConfigureResponse) {
	t.Helper()
	c, ok := resp.ResourceData.(*client.Client)
	if !ok || resp.DataSourceData != resp.ResourceData {
		t.Fatalf("resource data %T, data source data %T", resp.ResourceData, resp.DataSourceData)
	}
	if _, err := c.System(context.Background()); err != nil {
		t.Fatal(err)
	}
}

func TestConfigureNeedsAnEndpointAndAToken(t *testing.T) {
	t.Setenv(EnvEndpoint, "")
	t.Setenv(EnvToken, "")
	wantDiags(t, configure(t, str(nil), str(nil)).Diagnostics,
		"error: Missing endpoint @endpoint", "error: Missing token @token")
}

// Values from a resource in the same run are unknown when the provider is configured.
func TestConfigureRejectsUnknownValues(t *testing.T) {
	wantDiags(t, configure(t, str(tftypes.UnknownValue), str(tftypes.UnknownValue)).Diagnostics,
		"error: Unknown endpoint @endpoint", "error: Unknown token @token")
}

func TestConfigureRejectsABadEndpoint(t *testing.T) {
	wantDiags(t, configure(t, str("ftp://node"), str("t")).Diagnostics,
		"error: Invalid provider configuration @endpoint")
}

func TestConfigureFallsBackToTheEnvironment(t *testing.T) {
	url, seen := seenBy(t)
	t.Setenv(EnvEndpoint, url)
	t.Setenv(EnvToken, "env-token")
	resp := configure(t, str(nil), str(nil))
	wantDiags(t, resp.Diagnostics)
	callWith(t, resp)
	auth, ua := seen()
	if auth != "Bearer env-token" || !strings.HasPrefix(ua, "terraform-provider-meshuptime/test ") || !strings.Contains(ua, "1.15.3") {
		t.Errorf("authorization %q, user agent %q", auth, ua)
	}
}

func TestConfigurationOverridesTheEnvironment(t *testing.T) {
	url, seen := seenBy(t)
	t.Setenv(EnvEndpoint, "http://env.invalid")
	t.Setenv(EnvToken, "env-token")
	resp := configure(t, str(url), str("config-token"))
	wantDiags(t, resp.Diagnostics)
	callWith(t, resp)
	if auth, _ := seen(); auth != "Bearer config-token" {
		t.Errorf("authorization %q", auth)
	}
}

// ---- data sources ---------------------------------------------------------------------------

// A failed read is an error naming what could not be read.
func TestDataSourceErrors(t *testing.T) {
	cases := map[string]struct {
		ds   func() datasource.DataSource
		want string
	}{
		"system": {NewSystemDataSource, "error: Could not read the system description"},
		"nodes":  {NewNodesDataSource, "error: Could not list nodes"},
		"mesh":   {NewMeshDataSource, "error: Could not read the mesh"},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			c, _ := newFakeAPI(t, problem(http.StatusForbidden, "forbidden", ""))
			ds := tc.ds()
			var conf datasource.ConfigureResponse
			ds.(datasource.DataSourceWithConfigure).Configure(context.Background(), datasource.ConfigureRequest{ProviderData: c}, &conf)
			wantDiags(t, conf.Diagnostics)

			var s datasource.SchemaResponse
			ds.Schema(context.Background(), datasource.SchemaRequest{}, &s)
			resp := datasource.ReadResponse{State: tfsdk.State{Schema: s.Schema,
				Raw: tftypes.NewValue(s.Schema.Type().TerraformType(context.Background()), nil)}}
			ds.Read(context.Background(), datasource.ReadRequest{}, &resp)
			wantDiags(t, resp.Diagnostics, tc.want)
			if !strings.Contains(detailOf(resp.Diagnostics), "403") {
				t.Errorf("detail should carry the server's answer: %s", detailOf(resp.Diagnostics))
			}
		})
	}
}

func TestDataSourceConfigureRejectsOtherProviderData(t *testing.T) {
	var resp datasource.ConfigureResponse
	ds := NewMeshDataSource().(datasource.DataSourceWithConfigure)
	ds.Configure(context.Background(), datasource.ConfigureRequest{}, &resp)
	wantDiags(t, resp.Diagnostics)
	ds.Configure(context.Background(), datasource.ConfigureRequest{ProviderData: 42}, &resp)
	wantDiags(t, resp.Diagnostics, "error: Unexpected provider data")
}
