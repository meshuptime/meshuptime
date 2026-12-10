package client

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

func fastRetry() *RetryPolicy {
	return &RetryPolicy{Attempts: 4, Initial: time.Millisecond, Max: 5 * time.Millisecond}
}

func newTestClient(t *testing.T, h http.Handler) *Client {
	t.Helper()
	srv := httptest.NewServer(h)
	t.Cleanup(srv.Close)
	c, err := New(Options{Endpoint: srv.URL + "/", Token: "secret", Retry: fastRetry()})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

const monitorJSON = `{
  "id": "0193b2c4-0000-7000-8000-000000000001",
  "name": "web",
  "check": {"type": "http", "url": "https://example.com", "method": "get", "expected_status": [],
            "headers": {}, "follow_redirects": true},
  "interval_seconds": 60, "timeout_ms": 5000, "enabled": true,
  "policy": {"mode": "all_eligible"},
  "status": "active", "read_only": false,
  "revision": {"id": "0193b2c4-0000-7000-8000-0000000000aa", "clock": 1, "kind": "create",
               "created_at": "2026-12-06T00:00:00Z", "author_node_id": "0193b2c4-0000-7000-8000-0000000000bb"},
  "conflicts": [], "created_at": "2026-12-06T00:00:00Z"
}`

func TestCreateRetriesWithTheSameIdempotencyKey(t *testing.T) {
	var mu sync.Mutex
	var keys, bodies []string
	c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		if r.Header.Get("Authorization") != "Bearer secret" {
			t.Errorf("authorization %q", r.Header.Get("Authorization"))
		}
		b, _ := io.ReadAll(r.Body)
		keys = append(keys, r.Header.Get("Idempotency-Key"))
		bodies = append(bodies, string(b))
		if len(keys) < 3 {
			w.Header().Set("Content-Type", "application/problem+json")
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = io.WriteString(w, `{"type":"urn:meshuptime:problem:write-outcome-unknown","title":"Unknown","status":503,"code":"write-outcome-unknown","resource_id":"x"}`)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, monitorJSON)
	}))
	key := NewIdempotencyKey()
	m, err := c.CreateMonitor(context.Background(), key, MonitorWrite{
		Name: "web", Check: Check{HTTP: &HTTPCheck{URL: "https://example.com", Method: "get", FollowRedirects: true}},
		IntervalSeconds: 60, TimeoutMS: 5000, Enabled: true, Policy: &Policy{AllEligible: &AllEligiblePolicy{}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if m.Check.HTTP == nil || m.Revision.ID != "0193b2c4-0000-7000-8000-0000000000aa" {
		t.Fatalf("decoded %+v", m)
	}
	if len(keys) != 3 {
		t.Fatalf("%d attempts, want 3", len(keys))
	}
	for i := range keys {
		if keys[i] != key || bodies[i] != bodies[0] {
			t.Errorf("attempt %d sent key %q body %s; want %q and the first body", i, keys[i], bodies[i], key)
		}
	}
	// Collections are sent empty, never null (the server's Vec/map fields reject null).
	if !strings.Contains(bodies[0], `"expected_status":[]`) || !strings.Contains(bodies[0], `"headers":{}`) {
		t.Errorf("body %s", bodies[0])
	}
}

func TestUpdateSendsQuotedIfMatchAndDecodesProblems(t *testing.T) {
	c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPut || r.URL.Path != "/api/v1/monitors/abc" {
			t.Errorf("%s %s", r.Method, r.URL.Path)
		}
		if got := r.Header.Get("If-Match"); got != `"rev-1"` {
			t.Errorf("If-Match %q", got)
		}
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(http.StatusPreconditionFailed)
		_, _ = io.WriteString(w, `{"type":"urn:meshuptime:problem:precondition-failed","title":"Precondition failed","status":412,"code":"precondition-failed","request_id":"req-9"}`)
	}))
	_, err := c.UpdateMonitor(context.Background(), "abc", "rev-1", NewIdempotencyKey(), MonitorWrite{
		Name: "x", Check: Check{TCP: &TCPCheck{Host: "h", Port: 1}}, IntervalSeconds: 10, TimeoutMS: 100,
		Policy: &Policy{Replicated: &ReplicatedPolicy{Replicas: 2}},
	})
	if StatusOf(err) != http.StatusPreconditionFailed {
		t.Fatalf("err %v", err)
	}
	if p := ProblemOf(err); p == nil || p.Code != "precondition-failed" {
		t.Fatalf("problem %+v", p)
	}
	if !strings.Contains(err.Error(), "request id req-9") {
		t.Errorf("message %q", err.Error())
	}
}

func TestClientErrorsAreNotRetried(t *testing.T) {
	calls := 0
	c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls++
		w.WriteHeader(http.StatusGone)
	}))
	_, err := c.GetMonitor(context.Background(), "abc")
	if StatusOf(err) != http.StatusGone || calls != 1 {
		t.Fatalf("err %v after %d calls", err, calls)
	}
}

func TestUnionsRoundTrip(t *testing.T) {
	body := "body"
	cases := []MonitorWrite{
		{Name: "a", Check: Check{HTTP: &HTTPCheck{URL: "https://x", Method: "post", ExpectedStatus: []int64{200, 204},
			Headers: map[string]string{"X-A": "1"}, BodyContains: &body}}, Policy: &Policy{AllEligible: &AllEligiblePolicy{}}},
		{Name: "b", Check: Check{TCP: &TCPCheck{Host: "db", Port: 5432}}, Policy: &Policy{Replicated: &ReplicatedPolicy{Replicas: 3}}},
		{Name: "c", Check: Check{DNS: &DNSCheck{Name: "example.com", RecordType: "aaaa", Expected: []string{"::1"}}},
			Policy: &Policy{Regions: &RegionsPolicy{Regions: []string{"eu", "us"}, PerRegion: 2}}},
		{Name: "d", Check: Check{TLS: &TLSCheck{Host: "example.com", Port: 443, MinDaysRemaining: 14}}, Policy: &Policy{AllEligible: &AllEligiblePolicy{}}},
		{Name: "e", Check: Check{Heartbeat: &HeartbeatCheck{GraceSeconds: 300}}, Policy: &Policy{AllEligible: &AllEligiblePolicy{}}},
		// No policy: the server picks one for the check type.
		{Name: "f", Check: Check{Heartbeat: &HeartbeatCheck{GraceSeconds: 300}}},
	}
	for _, w := range cases {
		raw, err := json.Marshal(w)
		if err != nil {
			t.Fatalf("%s: %v", w.Name, err)
		}
		var back MonitorWrite
		if err := json.Unmarshal(raw, &back); err != nil {
			t.Fatalf("%s: %v (%s)", w.Name, err, raw)
		}
		again, _ := json.Marshal(back)
		if string(again) != string(raw) {
			t.Errorf("%s: %s != %s", w.Name, again, raw)
		}
	}
}

func TestUnknownVariantFieldsAreRejected(t *testing.T) {
	var c Check
	err := json.Unmarshal([]byte(`{"type":"tcp","host":"h","port":1,"source_ip":"10.0.0.1"}`), &c)
	if err == nil || !strings.Contains(err.Error(), "newer meshuptime server") {
		t.Fatalf("err %v", err)
	}
	err = json.Unmarshal([]byte(`{"type":"icmp","host":"h"}`), &c)
	if err == nil || !strings.Contains(err.Error(), `"icmp"`) {
		t.Fatalf("err %v", err)
	}
}

func TestNewValidatesTheEndpoint(t *testing.T) {
	for _, bad := range []string{"", "ftp://x", "http://", "https://x/?a=1", "https://u:p@x"} {
		if _, err := New(Options{Endpoint: bad, Token: "t"}); err == nil {
			t.Errorf("%q accepted", bad)
		}
	}
	if _, err := New(Options{Endpoint: "https://x", Token: ""}); err == nil {
		t.Error("empty token accepted")
	}
}

// A write without a policy leaves the key out, so the server chooses (it refuses a one-runner
// mode for a heartbeat monitor).
func TestWriteWithoutPolicyOmitsIt(t *testing.T) {
	raw, err := json.Marshal(MonitorWrite{Name: "hb", Check: Check{Heartbeat: &HeartbeatCheck{GraceSeconds: 60}}})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(raw), `"policy"`) {
		t.Errorf("policy sent: %s", raw)
	}
}
