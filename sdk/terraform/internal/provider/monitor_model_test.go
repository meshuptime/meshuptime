package provider

import (
	"context"
	"encoding/json"
	"strings"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

func ptr[T any](v T) *T { return &v }

// A server response mapped into the model and back is the write that produced it: nothing is
// lost or defaulted along the way (PUT replaces everything, so a lossy mapping would rewrite
// fields on the next apply).
func TestModelRoundTrip(t *testing.T) {
	writes := []client.MonitorWrite{
		{Name: "http", IntervalSeconds: 60, TimeoutMS: 5000, Enabled: true,
			Check: client.Check{HTTP: &client.HTTPCheck{URL: "https://example.com", Method: "post",
				ExpectedStatus: []int64{200, 204}, Headers: map[string]string{"Authorization": "Bearer x"},
				BodyContains: ptr("ok"), FollowRedirects: false}},
			Policy: &client.Policy{Regions: &client.RegionsPolicy{Regions: []string{"eu", "us"}, PerRegion: 2}}},
		{Name: "http-defaults", IntervalSeconds: 10, TimeoutMS: 100, Enabled: false,
			Check:  client.Check{HTTP: &client.HTTPCheck{URL: "http://x", Method: "get", ExpectedStatus: []int64{}, Headers: map[string]string{}, FollowRedirects: true}},
			Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}}},
		{Name: "tcp", IntervalSeconds: 30, TimeoutMS: 1000, Enabled: true,
			Check:  client.Check{TCP: &client.TCPCheck{Host: "db.internal", Port: 5432}},
			Policy: &client.Policy{Replicated: &client.ReplicatedPolicy{Replicas: 3}}},
		{Name: "dns", IntervalSeconds: 300, TimeoutMS: 2000, Enabled: true,
			Check:  client.Check{DNS: &client.DNSCheck{Name: "example.com", RecordType: "mx", Expected: []string{"mx1.example.com"}}},
			Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}}},
		{Name: "tls", IntervalSeconds: 3600, TimeoutMS: 10000, Enabled: true,
			Check:  client.Check{TLS: &client.TLSCheck{Host: "example.com", Port: 443, MinDaysRemaining: 21}},
			Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}}},
		{Name: "heartbeat", IntervalSeconds: 60, TimeoutMS: 100, Enabled: true,
			Check:  client.Check{Heartbeat: &client.HeartbeatCheck{GraceSeconds: 120}},
			Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}}},
	}
	for _, w := range writes {
		t.Run(w.Name, func(t *testing.T) {
			w.Health = client.DefaultHealth()
			health := w.Health
			check, policy := w.Check, w.Policy
			resp := &client.MonitorResponse{
				ID: "id-1", Name: &w.Name, Check: &check, IntervalSeconds: &w.IntervalSeconds,
				TimeoutMS: &w.TimeoutMS, Enabled: &w.Enabled, Policy: policy, Health: &health, Status: client.StatusActive,
				Revision: client.RevisionRef{ID: "rev-1"}, CreatedAt: "2026-12-06T00:00:00Z",
			}
			var m monitorModel
			if diags := m.setFromResponse(resp); diags.HasError() {
				t.Fatal(diags)
			}
			back, diags := m.toWrite(context.Background())
			if diags.HasError() {
				t.Fatal(diags)
			}
			want, _ := json.Marshal(w)
			got, _ := json.Marshal(back)
			if string(got) != string(want) {
				t.Errorf("round trip changed the write:\n got %s\nwant %s", got, want)
			}
			if m.Revision.ValueString() != "rev-1" || m.ID.ValueString() != "id-1" {
				t.Errorf("meta %v %v", m.ID, m.Revision)
			}
		})
	}
}

func TestHealthRoundTrips(t *testing.T) {
	custom := client.HealthPolicy{Rule: "regions", Regions: []string{"eu", "us"}, FailAfter: 3, RecoverAfter: 4,
		MinFresh: 2, FreshnessSeconds: ptr(int64(300))}
	for name, h := range map[string]client.HealthPolicy{
		"defaults": client.DefaultHealth(),
		"custom":   custom,
		"any":      {Rule: "any", FailAfter: 1, RecoverAfter: 10, MinFresh: 1},
	} {
		t.Run(name, func(t *testing.T) {
			w := healthWrite()
			w.Health = h
			assertRoundTrip(t, w, &h)
		})
	}
}

// A response with no health (null) maps to no model value, and writes back as the defaults.
func TestHealthUnsetRoundTrips(t *testing.T) {
	w := healthWrite()
	w.Health = client.DefaultHealth()
	assertRoundTrip(t, w, nil)
}

func TestExpectHeadersRoundTrip(t *testing.T) {
	for name, hdr := range map[string]map[string]string{
		"unset": {}, "set": {"Content-Type": "json", "X-Present": ""},
	} {
		t.Run(name, func(t *testing.T) {
			w := healthWrite()
			w.Check = client.Check{HTTP: &client.HTTPCheck{URL: "http://x", Method: "get", ExpectedStatus: []int64{},
				Headers: map[string]string{}, ExpectHeaders: hdr, FollowRedirects: true}}
			h := w.Health
			assertRoundTrip(t, w, &h)
		})
	}
}

func healthWrite() client.MonitorWrite {
	return client.MonitorWrite{Name: "m", IntervalSeconds: 60, TimeoutMS: 100, Enabled: true,
		Check:  client.Check{TCP: &client.TCPCheck{Host: "h", Port: 1}},
		Policy: &client.Policy{RoundRobin: &client.RoundRobinPolicy{}}, Health: client.DefaultHealth()}
}

// assertRoundTrip maps a response carrying w (and health, nil for null) into the model and back.
func assertRoundTrip(t *testing.T, w client.MonitorWrite, health *client.HealthPolicy) {
	t.Helper()
	check, policy := w.Check, w.Policy
	var m monitorModel
	if diags := m.setFromResponse(&client.MonitorResponse{
		ID: "id-1", Name: &w.Name, Check: &check, IntervalSeconds: &w.IntervalSeconds, TimeoutMS: &w.TimeoutMS,
		Enabled: &w.Enabled, Policy: policy, Health: health, Status: client.StatusActive, Revision: client.RevisionRef{ID: "r"},
	}); diags.HasError() {
		t.Fatal(diags)
	}
	back, diags := m.toWrite(context.Background())
	if diags.HasError() {
		t.Fatal(diags)
	}
	want, _ := json.Marshal(w)
	got, _ := json.Marshal(back)
	if string(got) != string(want) {
		t.Errorf("round trip changed the write:\n got %s\nwant %s", got, want)
	}
}

func TestPolicyRoundRobinRoundTrips(t *testing.T) {
	roundTripPolicy(t, client.Policy{RoundRobin: &client.RoundRobinPolicy{}}, client.PolicyRoundRobin)
}

func TestPolicySingleRoundTrips(t *testing.T) {
	roundTripPolicy(t, client.Policy{Single: &client.SinglePolicy{}}, client.PolicySingle)
}

func roundTripPolicy(t *testing.T, policy client.Policy, mode string) {
	t.Helper()
	w := client.MonitorWrite{Name: "m", IntervalSeconds: 60, TimeoutMS: 100, Enabled: true,
		Check: client.Check{TCP: &client.TCPCheck{Host: "h", Port: 1}}, Policy: &policy, Health: client.DefaultHealth()}
	check := w.Check
	var m monitorModel
	if diags := m.setFromResponse(&client.MonitorResponse{
		ID: "id-1", Name: &w.Name, Check: &check, IntervalSeconds: &w.IntervalSeconds, TimeoutMS: &w.TimeoutMS,
		Enabled: &w.Enabled, Policy: &policy, Status: client.StatusActive, Revision: client.RevisionRef{ID: "r"},
	}); diags.HasError() {
		t.Fatal(diags)
	}
	if got, _ := m.Policy.Attributes()["mode"].(types.String); got.ValueString() != mode {
		t.Fatalf("policy %v, want mode %s", m.Policy, mode)
	}
	back, diags := m.toWrite(context.Background())
	if diags.HasError() {
		t.Fatal(diags)
	}
	want, _ := json.Marshal(w)
	got, _ := json.Marshal(back)
	if string(got) != string(want) {
		t.Errorf("round trip changed the write:\n got %s\nwant %s", got, want)
	}
}

// A policy the plan leaves to the server (unknown, or null) is not sent: the server picks
// round_robin, or all_eligible for a heartbeat monitor.
func TestPolicyLeftToTheServerIsNotSent(t *testing.T) {
	for name, policy := range map[string]types.Object{
		"unknown": types.ObjectUnknown(policyAttrTypes),
		"null":    types.ObjectNull(policyAttrTypes),
	} {
		t.Run(name, func(t *testing.T) {
			m := monitorModel{Heartbeat: &heartbeatCheckModel{GraceSeconds: types.Int64Value(60)}, Policy: policy}
			w, diags := m.toWrite(context.Background())
			if diags.HasError() {
				t.Fatal(diags)
			}
			raw, _ := json.Marshal(w)
			if w.Policy != nil || strings.Contains(string(raw), `"policy"`) {
				t.Errorf("write %s", raw)
			}
		})
	}
}

// An unreadable revision has no configuration: the model's configuration goes null, so the
// next plan proposes writing it again.
func TestUnreadableResponseClearsTheConfiguration(t *testing.T) {
	m := monitorModel{TCP: &tcpCheckModel{}}
	diags := m.setFromResponse(&client.MonitorResponse{
		ID: "id-1", Status: client.StatusUnreadable, Revision: client.RevisionRef{ID: "rev-2"},
		UnreadableReason: ptr("port out of range"),
	})
	if diags.HasError() {
		t.Fatal(diags)
	}
	if !m.Name.IsNull() || m.TCP != nil || !m.Policy.IsNull() || m.Status.ValueString() != client.StatusUnreadable {
		t.Errorf("model %+v", m)
	}
}

func TestAttrPath(t *testing.T) {
	cases := []struct {
		api, check string
		want       path.Path
		ok         bool
	}{
		{"name", "http", path.Root("name"), true},
		{"interval_seconds", "tcp", path.Root("interval_seconds"), true},
		{"check.url", "http", path.Root("http").AtName("url"), true},
		{"check.headers.X-Token", "http", path.Root("http").AtName("headers"), true},
		{"check.port", "tls", path.Root("tls").AtName("port"), true},
		{"check", "dns", path.Root("dns"), true},
		{"policy.regions.0", "http", path.Root("policy").AtName("regions"), true},
		{"policy", "http", path.Root("policy"), true},
		{"check.url", "", path.Path{}, false},
		{"labels", "http", path.Path{}, false},
	}
	for _, c := range cases {
		got, ok := attrPath(c.api, c.check)
		if ok != c.ok || (ok && !got.Equal(c.want)) {
			t.Errorf("attrPath(%q, %q) = %v, %v; want %v, %v", c.api, c.check, got, ok, c.want, c.ok)
		}
	}
}
