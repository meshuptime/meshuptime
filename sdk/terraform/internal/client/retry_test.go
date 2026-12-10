package client

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

var errReset = errors.New("connection reset by peer")

// flaky fails the first n round trips with errReset, then passes requests on.
type flaky struct {
	mu   sync.Mutex
	n    int
	keys []string
}

func (f *flaky) RoundTrip(r *http.Request) (*http.Response, error) {
	f.mu.Lock()
	f.keys = append(f.keys, r.Header.Get("Idempotency-Key"))
	fail := len(f.keys) <= f.n
	f.mu.Unlock()
	if fail {
		return nil, errReset
	}
	return http.DefaultTransport.RoundTrip(r)
}

func tcpWrite() MonitorWrite {
	return MonitorWrite{Name: "x", Check: Check{TCP: &TCPCheck{Host: "h", Port: 1}}, IntervalSeconds: 10, TimeoutMS: 100,
		Policy: &Policy{AllEligible: &AllEligiblePolicy{}}}
}

// A connection error is retried with the same key; one that persists is returned, unwrapping
// to the cause, without an HTTP status.
func TestTransportErrorsAreRetried(t *testing.T) {
	endpoint := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, monitorJSON)
	})).base.String()
	f := &flaky{n: 2}
	c, err := New(Options{Endpoint: endpoint, Token: "t", Retry: fastRetry(), HTTPClient: &http.Client{Transport: f}})
	if err != nil {
		t.Fatal(err)
	}
	key := NewIdempotencyKey()
	if _, err := c.CreateMonitor(context.Background(), key, tcpWrite()); err != nil {
		t.Fatal(err)
	}
	if len(f.keys) != 3 || f.keys[0] != key || f.keys[2] != key {
		t.Fatalf("attempts sent keys %q; want 3 x %q", f.keys, key)
	}

	f = &flaky{n: 100}
	c, _ = New(Options{Endpoint: endpoint, Token: "t", Retry: fastRetry(), HTTPClient: &http.Client{Transport: f}})
	_, err = c.GetMonitor(context.Background(), "m1")
	if !errors.Is(err, errReset) || StatusOf(err) != 0 || len(f.keys) != fastRetry().Attempts {
		t.Fatalf("err %v (status %d) after %d attempts", err, StatusOf(err), len(f.keys))
	}
}

// Only the gateway and unavailable statuses are retried.
func TestWhichStatusesAreRetried(t *testing.T) {
	for status, retried := range map[int]bool{
		http.StatusBadGateway: true, http.StatusServiceUnavailable: true, http.StatusGatewayTimeout: true,
		http.StatusInternalServerError: false, http.StatusTooManyRequests: false, http.StatusConflict: false,
	} {
		t.Run(strconv.Itoa(status), func(t *testing.T) {
			var calls atomic.Int32
			c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls.Add(1)
				w.WriteHeader(status)
			}))
			_, err := c.GetMonitor(context.Background(), "m1")
			want := int32(1)
			if retried {
				want = int32(fastRetry().Attempts)
			}
			if StatusOf(err) != status || calls.Load() != want {
				t.Fatalf("err %v after %d calls; want status %d after %d", err, calls.Load(), status, want)
			}
		})
	}
}

// Retry-After stretches the wait, up to the policy's maximum.
func TestRetryAfterIsHonouredAndCapped(t *testing.T) {
	answer := func(retryAfter string) http.Handler {
		var calls atomic.Int32
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if calls.Add(1) == 1 {
				w.Header().Set("Retry-After", retryAfter)
				w.WriteHeader(http.StatusServiceUnavailable)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = io.WriteString(w, monitorJSON)
		})
	}

	c := newTestClient(t, answer("1"))
	c.retry = RetryPolicy{Attempts: 2, Initial: time.Millisecond, Max: 10 * time.Second}
	start := time.Now()
	if _, err := c.GetMonitor(context.Background(), "m1"); err != nil {
		t.Fatal(err)
	}
	if waited := time.Since(start); waited < 900*time.Millisecond {
		t.Errorf("waited %s; Retry-After asked for 1s", waited)
	}

	c = newTestClient(t, answer("3600"))
	c.retry = RetryPolicy{Attempts: 2, Initial: time.Millisecond, Max: 20 * time.Millisecond}
	start = time.Now()
	if _, err := c.GetMonitor(context.Background(), "m1"); err != nil {
		t.Fatal(err)
	}
	if waited := time.Since(start); waited > 2*time.Second {
		t.Errorf("waited %s; the policy caps a wait at 20ms", waited)
	}
}

// Cancelling stops the retries at once, and the error keeps both the cancellation and the last
// answer.
func TestCancellationStopsRetrying(t *testing.T) {
	var calls atomic.Int32
	c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		w.WriteHeader(http.StatusServiceUnavailable)
	}))
	c.retry = RetryPolicy{Attempts: 5, Initial: time.Hour, Max: time.Hour}
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	start := time.Now()
	_, err := c.GetMonitor(ctx, "m1")
	if !errors.Is(err, context.DeadlineExceeded) || StatusOf(err) != http.StatusServiceUnavailable || calls.Load() != 1 {
		t.Fatalf("err %v after %d calls", err, calls.Load())
	}
	if waited := time.Since(start); waited > 5*time.Second {
		t.Errorf("returned after %s", waited)
	}
}

// A body that is not a problem document is kept in the error, so the message says what the
// server (or a proxy in front of it) answered.
func TestOtherErrorBodiesAreKept(t *testing.T) {
	for name, tc := range map[string]struct{ contentType, body string }{
		"text":             {"text/plain", "upstream exploded"},
		"json, no problem": {"application/json", `{"message":"upstream exploded"}`},
	} {
		t.Run(name, func(t *testing.T) {
			c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", tc.contentType)
				w.WriteHeader(http.StatusInternalServerError)
				_, _ = io.WriteString(w, tc.body)
			}))
			_, err := c.GetMonitor(context.Background(), "m1")
			if ProblemOf(err) != nil || !strings.Contains(err.Error(), "upstream exploded") || !strings.Contains(err.Error(), "500") {
				t.Fatalf("err %v (problem %+v)", err, ProblemOf(err))
			}
		})
	}
}

// A success the client cannot decode is an error, not an empty monitor.
func TestUndecodableSuccessIsAnError(t *testing.T) {
	c := newTestClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"id":"m1","check":{"type":"icmp"}}`)
	}))
	if _, err := c.GetMonitor(context.Background(), "m1"); err == nil || !strings.Contains(err.Error(), "decoding") {
		t.Fatalf("err %v", err)
	}
}

func TestParseRetryAfter(t *testing.T) {
	for in, want := range map[string]time.Duration{
		"": 0, "2": 2 * time.Second, " 5 ": 5 * time.Second, "0": 0, "-1": 0, "Wed, 21 Oct 2026 07:28:00 GMT": 0,
	} {
		if got := parseRetryAfter(in); got != want {
			t.Errorf("parseRetryAfter(%q) = %s; want %s", in, got, want)
		}
	}
}

// ---- unions ---------------------------------------------------------------------------------

// A check or policy with no variant, or with two, cannot be sent.
func TestUnionsNeedExactlyOneVariant(t *testing.T) {
	bad := map[string]any{
		"no check":    Check{},
		"two checks":  Check{TCP: &TCPCheck{}, DNS: &DNSCheck{}},
		"no policy":   Policy{},
		"two modes":   Policy{AllEligible: &AllEligiblePolicy{}, Replicated: &ReplicatedPolicy{Replicas: 1}},
		"whole write": MonitorWrite{Name: "x", Check: Check{TCP: &TCPCheck{}}, Policy: &Policy{}},
	}
	for name, v := range bad {
		if raw, err := json.Marshal(v); err == nil || !strings.Contains(err.Error(), "exactly one") {
			t.Errorf("%s: encoded %s, err %v", name, raw, err)
		}
	}
	if (Check{}).Type() != "" || (Policy{}).Mode() != "" || (Policy{AllEligible: &AllEligiblePolicy{}, Regions: &RegionsPolicy{}}).Mode() != "" {
		t.Error("an invalid union should have no tag")
	}
	if (Policy{Replicated: &ReplicatedPolicy{Replicas: 2}}).Mode() != PolicyReplicated || (Check{DNS: &DNSCheck{}}).Type() != CheckDNS {
		t.Error("tag of a valid union")
	}
}

// Nil collections are sent empty (the server rejects null for them).
func TestNilCollectionsAreSentEmpty(t *testing.T) {
	for _, tc := range []struct {
		v    any
		want string
	}{
		{Check{HTTP: &HTTPCheck{URL: "https://x", Method: "get"}}, `"expected_status":[]`},
		{Check{HTTP: &HTTPCheck{URL: "https://x", Method: "get"}}, `"headers":{}`},
		{Check{DNS: &DNSCheck{Name: "x", RecordType: "a"}}, `"expected":[]`},
		{Policy{Regions: &RegionsPolicy{PerRegion: 1}}, `"regions":[]`},
	} {
		raw, err := json.Marshal(tc.v)
		if err != nil || !strings.Contains(string(raw), tc.want) {
			t.Errorf("%+v encoded %s (err %v); want %s", tc.v, raw, err, tc.want)
		}
	}
}

// Malformed tags are errors that say what is wrong.
func TestMalformedTags(t *testing.T) {
	for in, want := range map[string]string{
		`{"host":"h","port":1}`: `missing "type"`,
		`{"type":5}`:            `"type" is not a string`,
		`[1]`:                   "cannot unmarshal",
	} {
		var c Check
		err := json.Unmarshal([]byte(in), &c)
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("%s: err %v; want %q", in, err, want)
		}
	}
	var p Policy
	if err := json.Unmarshal([]byte(`{"mode":"nearest"}`), &p); err == nil || !strings.Contains(err.Error(), `"nearest"`) {
		t.Errorf("unknown mode: %v", err)
	}
	if err := json.Unmarshal([]byte(`{"replicas":2}`), &p); err == nil || !strings.Contains(err.Error(), `missing "mode"`) {
		t.Errorf("missing mode: %v", err)
	}
	if err := json.Unmarshal([]byte(`{"mode":"replicated","replicas":2,"spread":true}`), &p); err == nil ||
		!strings.Contains(err.Error(), "newer meshuptime server") {
		t.Errorf("unknown policy field: %v", err)
	}
}
