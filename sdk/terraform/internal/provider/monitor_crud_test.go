package provider

// The resource's Create, Read, Update and Delete against a scripted meshuptime API: the answers
// a real server rarely or never gives on demand (a newer build's revision, an unreadable
// configuration, a lost write outcome, 409/410 on update), which the acceptance tests cannot
// reach.

import (
	"context"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// ---- the scripted API -----------------------------------------------------------------------

// reply is one answer of the fake API. Status 400 and up is sent as problem+json.
type reply struct {
	status int
	body   string
}

func ok(t *testing.T, v any) reply { return reply{http.StatusOK, jsonOf(t, v)} }

// problem is a problem document; extra is more JSON members, e.g. `"resource_id":"m1"`.
func problem(status int, code, extra string) reply {
	body := `{"type":"urn:meshuptime:problem:` + code + `","title":"` + code + `","status":` + strconv.Itoa(status) +
		`,"code":"` + code + `"`
	if extra != "" {
		body += "," + extra
	}
	return reply{status, body + "}"}
}

type apiCall struct {
	method, path string
	header       http.Header
	body         string
}

// fakeAPI answers the replies in order, repeating the last one, and records every request.
type fakeAPI struct {
	mu    sync.Mutex
	calls []apiCall
}

func newFakeAPI(t *testing.T, replies ...reply) (*client.Client, *fakeAPI) {
	t.Helper()
	f := &fakeAPI{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		f.mu.Lock()
		f.calls = append(f.calls, apiCall{r.Method, r.URL.Path, r.Header.Clone(), string(body)})
		rep := replies[min(len(f.calls), len(replies))-1]
		f.mu.Unlock()
		if rep.status >= 400 {
			w.Header().Set("Content-Type", "application/problem+json")
		} else {
			w.Header().Set("Content-Type", "application/json")
		}
		w.WriteHeader(rep.status)
		_, _ = io.WriteString(w, rep.body)
	}))
	t.Cleanup(srv.Close)
	return newClient(t, srv.URL), f
}

func newClient(t *testing.T, endpoint string) *client.Client {
	t.Helper()
	c, err := client.New(client.Options{
		Endpoint: endpoint, Token: "t",
		Retry: &client.RetryPolicy{Attempts: 2, Initial: time.Millisecond, Max: time.Millisecond},
	})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func (f *fakeAPI) all() []apiCall {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.calls)
}

func jsonOf(t *testing.T, v any) string {
	t.Helper()
	raw, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

// ---- monitors, states and plans -------------------------------------------------------------

// tcpMonitor is monitor m1 as an up-to-date node returns it, at revision rev.
func tcpMonitor(rev string) client.MonitorResponse {
	return client.MonitorResponse{
		ID: "m1", Name: ptr("db"), Check: &client.Check{TCP: &client.TCPCheck{Host: "db.internal", Port: 5432}},
		IntervalSeconds: ptr[int64](30), TimeoutMS: ptr[int64](1000), Enabled: ptr(true),
		Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}}, Status: client.StatusActive,
		Revision: client.RevisionRef{ID: rev}, Conflicts: []client.RevisionRef{}, CreatedAt: "2026-12-06T00:00:00Z",
	}
}

// withoutConfig is m1 as a node that cannot show its configuration returns it.
func withoutConfig(rev, status string, reason *string) client.MonitorResponse {
	return client.MonitorResponse{
		ID: "m1", Status: status, ReadOnly: status == client.StatusUnsupported, Revision: client.RevisionRef{ID: rev},
		Conflicts: []client.RevisionRef{}, CreatedAt: "2026-12-06T00:00:00Z", UnreadableReason: reason,
	}
}

// policyMode is the model's policy mode, "" when the policy is null or unknown.
func policyMode(m monitorModel) string {
	mode, _ := m.Policy.Attributes()["mode"].(types.String)
	return mode.ValueString()
}

func modelOf(t *testing.T, mon client.MonitorResponse) monitorModel {
	t.Helper()
	var m monitorModel
	if d := m.setFromResponse(&mon); d.HasError() {
		t.Fatal(d)
	}
	return m
}

// planned is the plan for creating m: the server-owned attributes are unknown.
func planned(m monitorModel) monitorModel {
	m.ID, m.Revision, m.Status, m.CreatedAt = types.StringUnknown(), types.StringUnknown(), types.StringUnknown(), types.StringUnknown()
	return m
}

func monitorSchema(t *testing.T) schema.Schema {
	t.Helper()
	var resp resource.SchemaResponse
	NewMonitorResource().Schema(context.Background(), resource.SchemaRequest{}, &resp)
	if resp.Diagnostics.HasError() {
		t.Fatal(resp.Diagnostics)
	}
	return resp.Schema
}

func nullState(t *testing.T) tfsdk.State {
	s := monitorSchema(t)
	return tfsdk.State{Schema: s, Raw: tftypes.NewValue(s.Type().TerraformType(context.Background()), nil)}
}

func stateOf(t *testing.T, m monitorModel) tfsdk.State {
	t.Helper()
	st := nullState(t)
	if d := st.Set(context.Background(), &m); d.HasError() {
		t.Fatal(d)
	}
	return st
}

func planOf(t *testing.T, m monitorModel) tfsdk.Plan {
	t.Helper()
	st := stateOf(t, m)
	return tfsdk.Plan{Schema: st.Schema, Raw: st.Raw}
}

func modelIn(t *testing.T, st tfsdk.State) monitorModel {
	t.Helper()
	var m monitorModel
	if d := st.Get(context.Background(), &m); d.HasError() {
		t.Fatal(d)
	}
	return m
}

// ---- diagnostics ----------------------------------------------------------------------------

// summaries lists diagnostics as "error: <summary>" or "warning: <summary>", with " @<path>"
// for those attached to an attribute.
func summaries(diags diag.Diagnostics) []string {
	var out []string
	for _, d := range diags {
		s := strings.ToLower(d.Severity().String()) + ": " + d.Summary()
		if dp, ok := d.(diag.DiagnosticWithPath); ok {
			s += " @" + dp.Path().String()
		}
		out = append(out, s)
	}
	return out
}

func wantDiags(t *testing.T, diags diag.Diagnostics, want ...string) {
	t.Helper()
	got := summaries(diags)
	if !slices.Equal(got, want) {
		t.Fatalf("diagnostics:\n got %q\nwant %q\n%v", got, want, diags)
	}
}

func detailOf(diags diag.Diagnostics) string {
	var b strings.Builder
	for _, d := range diags {
		b.WriteString(d.Detail() + "\n")
	}
	return b.String()
}

// ---- Read -----------------------------------------------------------------------------------

func readWith(t *testing.T, c *client.Client, prior monitorModel) resource.ReadResponse {
	t.Helper()
	st := stateOf(t, prior)
	resp := resource.ReadResponse{State: st}
	(&monitorResource{client: c}).Read(context.Background(), resource.ReadRequest{State: st}, &resp)
	return resp
}

// A deleted monitor (410, or a 200 that says deleted) leaves the state, so the next plan
// creates it again.
func TestReadDropsADeletedMonitor(t *testing.T) {
	deleted := withoutConfig("r2", client.StatusDeleted, nil)
	for name, rep := range map[string]reply{"410": problem(http.StatusGone, "gone", ""), "status deleted": ok(t, deleted)} {
		t.Run(name, func(t *testing.T) {
			c, _ := newFakeAPI(t, rep)
			resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
			wantDiags(t, resp.Diagnostics)
			if !resp.State.Raw.IsNull() {
				t.Fatalf("state kept: %v", resp.State.Raw)
			}
		})
	}
}

// A lasting 404 is an error that keeps the state: dropping it would create a second monitor
// once the node catches up.
func TestReadStopsOnALasting404(t *testing.T) {
	shortWait(t, 30*time.Millisecond)
	c, api := newFakeAPI(t, problem(http.StatusNotFound, "not-found", ""))
	resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
	wantDiags(t, resp.Diagnostics, "error: Monitor unknown to this node")
	if !strings.Contains(detailOf(resp.Diagnostics), "state rm") {
		t.Errorf("detail should say how to drop it: %s", detailOf(resp.Diagnostics))
	}
	if got := modelIn(t, resp.State); got.ID.ValueString() != "m1" || got.Revision.ValueString() != "r1" {
		t.Errorf("state changed: %+v", got)
	}
	if len(api.all()) < 2 {
		t.Errorf("%d reads; it should ask again during the wait", len(api.all()))
	}
}

// A revision from a newer build has no visible configuration: the last known values stay, so
// the plan proposes no write the node would refuse, and a warning says why.
func TestReadUnsupportedKeepsTheLastKnownConfiguration(t *testing.T) {
	c, _ := newFakeAPI(t, ok(t, withoutConfig("r2", client.StatusUnsupported, nil)))
	resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
	wantDiags(t, resp.Diagnostics, "warning: Monitor is read-only on this node")
	got := modelIn(t, resp.State)
	if got.Name.ValueString() != "db" || got.TCP == nil || got.TCP.Host.ValueString() != "db.internal" ||
		policyMode(got) != client.PolicyAllEligible {
		t.Errorf("configuration not kept: %+v", got)
	}
	if got.Revision.ValueString() != "r2" || got.Status.ValueString() != client.StatusUnsupported {
		t.Errorf("revision %v status %v; want r2, unsupported", got.Revision, got.Status)
	}
}

// An unreadable configuration goes null in the state, so the next plan writes it again.
func TestReadUnreadableClearsTheConfiguration(t *testing.T) {
	c, _ := newFakeAPI(t, ok(t, withoutConfig("r2", client.StatusUnreadable, ptr("port out of range"))))
	resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
	wantDiags(t, resp.Diagnostics, "warning: Monitor configuration is unreadable on this node")
	if !strings.Contains(detailOf(resp.Diagnostics), "(port out of range)") {
		t.Errorf("detail should carry the reason: %s", detailOf(resp.Diagnostics))
	}
	got := modelIn(t, resp.State)
	if !got.Name.IsNull() || got.TCP != nil || !got.Policy.IsNull() {
		t.Errorf("configuration not cleared: %+v", got)
	}
	if got.Revision.ValueString() != "r2" || got.Status.ValueString() != client.StatusUnreadable {
		t.Errorf("revision %v status %v; want r2, unreadable", got.Revision, got.Status)
	}
}

// Losing edits from other nodes are reported, and the state takes the winning revision.
func TestReadWarnsAboutConflicts(t *testing.T) {
	mon := tcpMonitor("r3")
	mon.Name = ptr("db-renamed")
	mon.Conflicts = []client.RevisionRef{{ID: "r2a"}, {ID: "r2b"}}
	c, _ := newFakeAPI(t, ok(t, mon))
	resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
	wantDiags(t, resp.Diagnostics, "warning: Concurrent edits on other nodes")
	if d := detailOf(resp.Diagnostics); !strings.Contains(d, "r2a, r2b") || !strings.Contains(d, "revision r3") {
		t.Errorf("detail: %s", d)
	}
	if got := modelIn(t, resp.State); got.Name.ValueString() != "db-renamed" || got.Revision.ValueString() != "r3" {
		t.Errorf("state not refreshed: %+v", got)
	}
}

// Any other failure is an error that leaves the state alone.
func TestReadReportsOtherErrors(t *testing.T) {
	c, _ := newFakeAPI(t, problem(http.StatusInternalServerError, "internal", ""))
	resp := readWith(t, c, modelOf(t, tcpMonitor("r1")))
	wantDiags(t, resp.Diagnostics, "error: Could not read the monitor")
	if got := modelIn(t, resp.State); got.Revision.ValueString() != "r1" {
		t.Errorf("state changed: %+v", got)
	}
}

// ---- Create ---------------------------------------------------------------------------------

func createWith(t *testing.T, c *client.Client, plan monitorModel) resource.CreateResponse {
	t.Helper()
	resp := resource.CreateResponse{State: nullState(t)}
	(&monitorResource{client: c}).Create(context.Background(), resource.CreateRequest{Plan: planOf(t, plan)}, &resp)
	return resp
}

func TestCreateStoresTheMonitor(t *testing.T) {
	c, api := newFakeAPI(t, reply{http.StatusCreated, jsonOf(t, tcpMonitor("r1"))})
	plan := planned(modelOf(t, tcpMonitor("r1")))
	resp := createWith(t, c, plan)
	wantDiags(t, resp.Diagnostics)
	if got := modelIn(t, resp.State); got.ID.ValueString() != "m1" || got.Revision.ValueString() != "r1" ||
		got.Status.ValueString() != client.StatusActive {
		t.Errorf("state %+v", got)
	}
	calls := api.all()
	want, _ := plan.toWrite(context.Background())
	if len(calls) != 1 || calls[0].method != http.MethodPost || calls[0].path != "/api/v1/monitors" ||
		calls[0].body != jsonOf(t, want) || !strings.HasPrefix(calls[0].header.Get("Idempotency-Key"), "tf-") {
		t.Errorf("requests %+v", calls)
	}
}

// A policy the configuration leaves out is unknown in the plan: the create does not send one,
// and the state takes the server's choice (all_eligible for a heartbeat monitor).
func TestCreateLeavesAnUnsetPolicyToTheServer(t *testing.T) {
	hb := tcpMonitor("r1")
	hb.Check = &client.Check{Heartbeat: &client.HeartbeatCheck{GraceSeconds: 60}}
	c, api := newFakeAPI(t, reply{http.StatusCreated, jsonOf(t, hb)})
	plan := planned(modelOf(t, hb))
	plan.Policy = types.ObjectUnknown(policyAttrTypes)
	resp := createWith(t, c, plan)
	wantDiags(t, resp.Diagnostics)
	if got := modelIn(t, resp.State); policyMode(got) != client.PolicyAllEligible {
		t.Errorf("state policy %v", got.Policy)
	}
	if calls := api.all(); len(calls) != 1 || strings.Contains(calls[0].body, `"policy"`) {
		t.Errorf("requests %+v", calls)
	}
}

// When the server cannot confirm the write, but names the monitor it may have created, the id
// is kept: Terraform then marks the resource tainted and the next apply replaces it, rather
// than leaving an untracked duplicate behind. Every attempt carries the same key.
func TestCreateKeepsTheIDWhenTheOutcomeIsUnknown(t *testing.T) {
	c, api := newFakeAPI(t, problem(http.StatusServiceUnavailable, "write-outcome-unknown", `"resource_id":"m-lost"`))
	resp := createWith(t, c, planned(modelOf(t, tcpMonitor("r1"))))
	wantDiags(t, resp.Diagnostics, "error: Could not create the monitor")
	got := modelIn(t, resp.State)
	if got.ID.ValueString() != "m-lost" {
		t.Errorf("id %v; want m-lost", got.ID)
	}
	calls := api.all()
	if len(calls) != 2 || calls[0].header.Get("Idempotency-Key") != calls[1].header.Get("Idempotency-Key") {
		t.Errorf("want 2 attempts with one key; got %+v", calls)
	}
}

// A failure that names no monitor leaves no state behind.
func TestCreateFailureWithoutAResourceIDLeavesNoState(t *testing.T) {
	c, _ := newFakeAPI(t, problem(http.StatusServiceUnavailable, "unavailable", ""))
	resp := createWith(t, c, planned(modelOf(t, tcpMonitor("r1"))))
	wantDiags(t, resp.Diagnostics, "error: Could not create the monitor")
	if !resp.State.Raw.IsNull() {
		t.Errorf("state %v; want none", resp.State.Raw)
	}
}

// Field errors go to the attributes they name; one this provider has no attribute for is a
// plain error.
func TestCreateAttachesFieldErrors(t *testing.T) {
	c, _ := newFakeAPI(t, problem(http.StatusUnprocessableEntity, "validation",
		`"errors":[{"path":"check.port","message":"is reserved"},{"path":"labels","message":"unknown field"}]`))
	resp := createWith(t, c, planned(modelOf(t, tcpMonitor("r1"))))
	wantDiags(t, resp.Diagnostics,
		"error: Could not create the monitor @tcp.port",
		"error: Could not create the monitor")
	if d := detailOf(resp.Diagnostics); !strings.Contains(d, "check.port: is reserved") || !strings.Contains(d, "labels: unknown field") {
		t.Errorf("detail: %s", d)
	}
}

// ---- Update ---------------------------------------------------------------------------------

func TestUpdateErrors(t *testing.T) {
	cases := []struct {
		name  string
		reply reply
		want  string
	}{
		{"412", problem(http.StatusPreconditionFailed, "precondition-failed", ""), "error: Monitor changed outside this run"},
		{"409", problem(http.StatusConflict, "read-only", ""), "error: Monitor is read-only on this node"},
		{"410", problem(http.StatusGone, "gone", ""), "error: Monitor was deleted"},
		{"422", problem(http.StatusUnprocessableEntity, "validation", `"errors":[{"path":"timeout_ms","message":"too long"}]`),
			"error: Could not update the monitor @timeout_ms"},
		{"500", problem(http.StatusInternalServerError, "internal", ""), "error: Could not update the monitor"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, api := newFakeAPI(t, tc.reply)
			prior := modelOf(t, tcpMonitor("r1"))
			plan := prior
			plan.Name = types.StringValue("db-2")
			resp := resource.UpdateResponse{State: stateOf(t, plan)}
			(&monitorResource{client: c}).Update(context.Background(),
				resource.UpdateRequest{Plan: planOf(t, plan), State: stateOf(t, prior)}, &resp)
			wantDiags(t, resp.Diagnostics, tc.want)
			calls := api.all()
			if len(calls) != 1 || calls[0].method != http.MethodPut || calls[0].path != "/api/v1/monitors/m1" ||
				calls[0].header.Get("If-Match") != `"r1"` || !strings.Contains(calls[0].body, `"name":"db-2"`) {
				t.Errorf("requests %+v", calls)
			}
		})
	}
}

// ---- Delete ---------------------------------------------------------------------------------

func TestDelete(t *testing.T) {
	cases := []struct {
		name  string
		reply reply
		want  []string
	}{
		{"204", reply{http.StatusNoContent, ""}, nil},
		{"404 is already gone", problem(http.StatusNotFound, "not-found", ""), nil},
		{"410 is already gone", problem(http.StatusGone, "gone", ""), nil},
		{"412", problem(http.StatusPreconditionFailed, "precondition-failed", ""), []string{"error: Monitor changed outside this run"}},
		{"500", problem(http.StatusInternalServerError, "internal", ""), []string{"error: Could not delete the monitor"}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, api := newFakeAPI(t, tc.reply)
			resp := resource.DeleteResponse{State: stateOf(t, modelOf(t, tcpMonitor("r1")))}
			(&monitorResource{client: c}).Delete(context.Background(),
				resource.DeleteRequest{State: stateOf(t, modelOf(t, tcpMonitor("r1")))}, &resp)
			wantDiags(t, resp.Diagnostics, tc.want...)
			calls := api.all()
			if len(calls) != 1 || calls[0].method != http.MethodDelete || calls[0].path != "/api/v1/monitors/m1" ||
				calls[0].header.Get("If-Match") != `"r1"` {
				t.Errorf("requests %+v", calls)
			}
		})
	}
}

// A node that cannot be reached is an error, not a successful delete.
func TestDeleteUnreachableNode(t *testing.T) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	addr := l.Addr().String()
	l.Close()
	c := newClient(t, "http://"+addr)
	resp := resource.DeleteResponse{State: stateOf(t, modelOf(t, tcpMonitor("r1")))}
	(&monitorResource{client: c}).Delete(context.Background(),
		resource.DeleteRequest{State: stateOf(t, modelOf(t, tcpMonitor("r1")))}, &resp)
	wantDiags(t, resp.Diagnostics, "error: Could not delete the monitor")
}

// ---- Configure ------------------------------------------------------------------------------

func TestResourceConfigure(t *testing.T) {
	c := newClient(t, "http://127.0.0.1:1")
	r := &monitorResource{}
	var resp resource.ConfigureResponse
	r.Configure(context.Background(), resource.ConfigureRequest{}, &resp) // before the provider is configured
	r.Configure(context.Background(), resource.ConfigureRequest{ProviderData: c}, &resp)
	wantDiags(t, resp.Diagnostics)
	if r.client != c {
		t.Error("client not kept")
	}
	r.Configure(context.Background(), resource.ConfigureRequest{ProviderData: "not a client"}, &resp)
	wantDiags(t, resp.Diagnostics, "error: Unexpected provider data")
}
