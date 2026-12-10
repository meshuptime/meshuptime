package provider

import (
	"context"
	"errors"
	"io"
	"net/http"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

func TestPatterns(t *testing.T) {
	for _, c := range []struct {
		name string
		re   interface{ MatchString(string) bool }
		in   string
		ok   bool
	}{
		{"name", noControlChars, "API — production ✓", true},
		{"name", noControlChars, "tab\there", false},
		{"name", noControlChars, "nul\x00", false},
		{"name", noControlChars, "c1\u0085", false},
		{"header name", headerName, "X-Probe_1", true},
		{"header name", headerName, "Authorization", true},
		{"header name", headerName, "bad header", false},
		{"header name", headerName, "colon:", false},
		{"header value", headerValue, "Bearer abc.def", true},
		{"header value", headerValue, "a\tb", true},
		{"header value", headerValue, "line\nbreak", false},
		{"header value", headerValue, "ünicode", false},
	} {
		if got := c.re.MatchString(c.in); got != c.ok {
			t.Errorf("%s %q: match %v, want %v", c.name, c.in, got, c.ok)
		}
	}
}

func TestKeepActiveStatus(t *testing.T) {
	for _, c := range []struct {
		state string
		keep  bool
	}{
		{client.StatusActive, true},
		{client.StatusUnreadable, false},
		{client.StatusUnsupported, false},
	} {
		req := planmodifier.StringRequest{
			StateValue:  types.StringValue(c.state),
			PlanValue:   types.StringUnknown(),
			ConfigValue: types.StringNull(),
		}
		resp := &planmodifier.StringResponse{PlanValue: req.PlanValue}
		keepActiveStatus{}.PlanModifyString(context.Background(), req, resp)
		if kept := !resp.PlanValue.IsUnknown(); kept != c.keep {
			t.Errorf("state %q: kept %v, want %v", c.state, kept, c.keep)
		}
	}
}

type missingMonitorTransport struct{}

func (missingMonitorTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	return &http.Response{
		Request: req, StatusCode: http.StatusNotFound,
		Header: http.Header{"Content-Type": []string{"application/problem+json"}},
		Body:   io.NopCloser(strings.NewReader(`{"title":"Not found","status":404}`)),
	}, nil
}

func TestGetCancelledWhileWaitingIsNotA404(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		shortWait(t, time.Minute)
		c, err := client.New(client.Options{Endpoint: "https://node.example", Token: "t", HTTPClient: &http.Client{Transport: missingMonitorTransport{}}})
		if err != nil {
			t.Fatal(err)
		}
		ctx, cancel := context.WithTimeout(t.Context(), 55*time.Millisecond)
		defer cancel()
		_, err = (&monitorResource{client: c}).get(ctx, "m1")
		if client.StatusOf(err) == http.StatusNotFound || !errors.Is(err, context.DeadlineExceeded) {
			t.Fatalf("err %v", err)
		}
		if !strings.Contains(err.Error(), "404") {
			t.Errorf("the message should still mention the last answer: %v", err)
		}
	})
}

// hbMonitor is m1 as a heartbeat monitor: the server picked all_eligible for it.
func hbMonitor(rev string) client.MonitorResponse {
	m := tcpMonitor(rev)
	m.Check = &client.Check{Heartbeat: &client.HeartbeatCheck{GraceSeconds: 60}}
	return m
}

func TestPolicyStateForUnknown(t *testing.T) {
	tcp := modelOf(t, tcpMonitor("r1"))
	hb := modelOf(t, hbMonitor("r1"))
	rr, _ := types.ObjectValue(policyAttrTypes, map[string]attr.Value{
		"mode": types.StringValue(client.PolicyRoundRobin), "regions": types.ListNull(types.StringType),
		"per_region": types.Int64Null(), "replicas": types.Int64Null(),
	})
	unknown := types.ObjectUnknown(policyAttrTypes)
	for _, c := range []struct {
		name         string
		prior, next  *monitorModel // nil prior: a create
		config, want types.Object
	}{
		{"create: the server chooses", nil, &tcp, types.ObjectNull(policyAttrTypes), unknown},
		{"same check kind: keep the server's choice", &tcp, &tcp, types.ObjectNull(policyAttrTypes), tcp.Policy},
		{"becomes a heartbeat: the server chooses again", &tcp, &hb, types.ObjectNull(policyAttrTypes), unknown},
		{"stops being a heartbeat: the server chooses again", &hb, &tcp, types.ObjectNull(policyAttrTypes), unknown},
		{"configured: untouched", &tcp, &tcp, rr, rr},
	} {
		t.Run(c.name, func(t *testing.T) {
			planValue := unknown
			if !c.config.IsNull() {
				planValue = c.config
			}
			next := *c.next
			next.Policy = planValue
			req := planmodifier.ObjectRequest{
				Plan: planOf(t, next), PlanValue: planValue, ConfigValue: c.config,
				State: nullState(t), StateValue: types.ObjectNull(policyAttrTypes),
			}
			if c.prior != nil {
				req.State, req.StateValue = stateOf(t, *c.prior), c.prior.Policy
			}
			resp := &planmodifier.ObjectResponse{PlanValue: req.PlanValue}
			policyStateForUnknown{}.PlanModifyObject(context.Background(), req, resp)
			if resp.Diagnostics.HasError() {
				t.Fatal(resp.Diagnostics)
			}
			if !resp.PlanValue.Equal(c.want) {
				t.Errorf("planned %v; want %v", resp.PlanValue, c.want)
			}
		})
	}
}

// Heartbeat monitors are pinged, not checked: the one-runner modes are refused at plan time.
func TestValidateConfigRefusesOneRunnerHeartbeats(t *testing.T) {
	policy := func(mode string) types.Object {
		o, _ := types.ObjectValue(policyAttrTypes, map[string]attr.Value{
			"mode": types.StringValue(mode), "regions": types.ListNull(types.StringType),
			"per_region": types.Int64Null(), "replicas": types.Int64Null(),
		})
		return o
	}
	for _, c := range []struct {
		monitor client.MonitorResponse
		mode    string
		want    []string
	}{
		{hbMonitor("r1"), client.PolicyRoundRobin, []string{"error: Policy mode does not apply @policy.mode"}},
		{hbMonitor("r1"), client.PolicySingle, []string{"error: Policy mode does not apply @policy.mode"}},
		{hbMonitor("r1"), client.PolicyAllEligible, nil},
		{tcpMonitor("r1"), client.PolicyRoundRobin, nil},
	} {
		t.Run(c.monitor.Check.Type()+" "+c.mode, func(t *testing.T) {
			m := modelOf(t, c.monitor)
			m.Policy = policy(c.mode)
			st := stateOf(t, m)
			resp := &resource.ValidateConfigResponse{}
			(&monitorResource{}).ValidateConfig(context.Background(),
				resource.ValidateConfigRequest{Config: tfsdk.Config{Schema: st.Schema, Raw: st.Raw}}, resp)
			wantDiags(t, resp.Diagnostics, c.want...)
		})
	}
}
