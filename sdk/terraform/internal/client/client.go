// Package client is a small, hand-written client for the parts of the meshuptime API the
// provider uses. The API document is OpenAPI 3.1 with nullable unions and tagged oneOfs, which Go
// generators handle unevenly; the surface here is small, and internal/contract keeps it in step
// with the vendored api/openapi.json.
package client

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// RetryPolicy bounds retries of transport errors and 502/503/504 responses. Every write carries
// an Idempotency-Key that stays the same across its retries, so retrying an ambiguous write is safe.
type RetryPolicy struct {
	Attempts int
	Initial  time.Duration
	Max      time.Duration
}

// DefaultRetry is used when Options.Retry is nil.
var DefaultRetry = RetryPolicy{Attempts: 5, Initial: 250 * time.Millisecond, Max: 4 * time.Second}

// Options configure a Client.
type Options struct {
	// Endpoint is one node's base URL, e.g. https://node-1.example.net. Pin one node: writes
	// replicate asynchronously, so another node may not know a monitor that was just created.
	Endpoint string
	// Token is a bearer token: an API token, or the bootstrap token.
	Token      string
	UserAgent  string
	HTTPClient *http.Client
	Retry      *RetryPolicy
}

// Client talks to one meshuptime node.
type Client struct {
	base      *url.URL
	token     string
	userAgent string
	http      *http.Client
	retry     RetryPolicy
}

// New validates the options and returns a client.
func New(o Options) (*Client, error) {
	if o.Endpoint == "" {
		return nil, errors.New("endpoint is empty")
	}
	u, err := url.Parse(o.Endpoint)
	if err != nil {
		return nil, fmt.Errorf("endpoint: %w", err)
	}
	if u.Scheme != "http" && u.Scheme != "https" {
		return nil, fmt.Errorf("endpoint %q: the scheme must be http or https", o.Endpoint)
	}
	if u.Host == "" {
		return nil, fmt.Errorf("endpoint %q has no host", o.Endpoint)
	}
	if u.RawQuery != "" || u.Fragment != "" || u.User != nil {
		return nil, fmt.Errorf("endpoint %q: give only scheme, host, port and an optional path prefix", o.Endpoint)
	}
	u.Path = strings.TrimRight(u.Path, "/")
	if o.Token == "" {
		return nil, errors.New("token is empty")
	}
	hc := o.HTTPClient
	if hc == nil {
		hc = &http.Client{Timeout: 30 * time.Second}
	}
	retry := DefaultRetry
	if o.Retry != nil {
		retry = *o.Retry
	}
	if retry.Attempts < 1 {
		retry.Attempts = 1
	}
	ua := o.UserAgent
	if ua == "" {
		ua = "terraform-provider-meshuptime"
	}
	return &Client{base: u, token: o.Token, userAgent: ua, http: hc, retry: retry}, nil
}

// NewIdempotencyKey returns a fresh key (visible ASCII, 1–255 characters).
func NewIdempotencyKey() string {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		panic(fmt.Sprintf("crypto/rand: %v", err))
	}
	return "tf-" + hex.EncodeToString(b[:])
}

// IfMatch quotes a revision id as the If-Match header expects it.
func IfMatch(revisionID string) string {
	return strconv.Quote(revisionID)
}

type request struct {
	method string
	path   string
	header http.Header
	body   any
	out    any
}

// do sends the request, retrying transport errors and 502/503/504 with backoff. The body is
// encoded once, so every attempt sends the same bytes with the same headers.
func (c *Client) do(ctx context.Context, r request) error {
	var payload []byte
	if r.body != nil {
		var err error
		if payload, err = json.Marshal(r.body); err != nil {
			return fmt.Errorf("encoding %s %s: %w", r.method, r.path, err)
		}
	}
	target := *c.base
	target.Path = c.base.Path + r.path

	delay := c.retry.Initial
	var lastErr error
	for attempt := 1; attempt <= c.retry.Attempts; attempt++ {
		retryAfter, err := c.once(ctx, r, target.String(), payload)
		if err == nil {
			return nil
		}
		lastErr = err
		if ctx.Err() != nil || !retryable(err) || attempt == c.retry.Attempts {
			break
		}
		wait := delay
		if retryAfter > wait {
			wait = retryAfter
		}
		if c.retry.Max > 0 && wait > c.retry.Max {
			wait = c.retry.Max
		}
		select {
		case <-ctx.Done():
			return errors.Join(lastErr, ctx.Err())
		case <-time.After(wait):
		}
		delay *= 2
	}
	return lastErr
}

func (c *Client) once(ctx context.Context, r request, target string, payload []byte) (time.Duration, error) {
	var body io.Reader
	if payload != nil {
		body = bytes.NewReader(payload)
	}
	req, err := http.NewRequestWithContext(ctx, r.method, target, body)
	if err != nil {
		return 0, err
	}
	for k, vs := range r.header {
		for _, v := range vs {
			req.Header.Add(k, v)
		}
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	req.Header.Set("Accept", "application/json, application/problem+json")
	req.Header.Set("User-Agent", c.userAgent)
	if payload != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return 0, &transportError{err: err}
	}
	defer resp.Body.Close()
	raw, err := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
	if err != nil {
		return 0, &transportError{err: err}
	}
	if resp.StatusCode >= 200 && resp.StatusCode < 300 {
		if r.out != nil && resp.StatusCode != http.StatusNoContent {
			if err := json.Unmarshal(raw, r.out); err != nil {
				return 0, fmt.Errorf("decoding the response to %s %s: %w", r.method, r.path, err)
			}
		}
		return 0, nil
	}
	apiErr := &Error{Method: r.method, Path: r.path, StatusCode: resp.StatusCode}
	var p Problem
	if strings.Contains(resp.Header.Get("Content-Type"), "json") && json.Unmarshal(raw, &p) == nil && p.Status != 0 {
		apiErr.Problem = &p
	} else {
		apiErr.Body = strings.TrimSpace(string(raw[:min(len(raw), 512)]))
	}
	return parseRetryAfter(resp.Header.Get("Retry-After")), apiErr
}

type transportError struct{ err error }

func (e *transportError) Error() string { return e.err.Error() }
func (e *transportError) Unwrap() error { return e.err }

// retryable: transport errors (including a per-attempt client timeout; the caller stops once its
// own context is done) and the gateway/unavailable statuses.
func retryable(err error) bool {
	var te *transportError
	if errors.As(err, &te) {
		return true
	}
	switch StatusOf(err) {
	case http.StatusBadGateway, http.StatusServiceUnavailable, http.StatusGatewayTimeout:
		return true
	}
	return false
}

func parseRetryAfter(v string) time.Duration {
	if s, err := strconv.Atoi(strings.TrimSpace(v)); err == nil && s > 0 {
		return time.Duration(s) * time.Second
	}
	return 0
}

const monitorsPath = "/api/v1/monitors"

func monitorPath(id string) string { return monitorsPath + "/" + url.PathEscape(id) }

// CreateMonitor creates a monitor. Pass the same idempotency key when retrying an attempt
// whose outcome is unknown: the server then returns the original monitor instead of a second one.
func (c *Client) CreateMonitor(ctx context.Context, idempotencyKey string, w MonitorWrite) (*MonitorResponse, error) {
	var out MonitorResponse
	h := http.Header{}
	h.Set("Idempotency-Key", idempotencyKey)
	if err := c.do(ctx, request{method: http.MethodPost, path: monitorsPath, header: h, body: w, out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}

// GetMonitor reads a monitor from the node's replica. 404 means this node does not know it
// (yet); 410 means it was deleted.
func (c *Client) GetMonitor(ctx context.Context, id string) (*MonitorResponse, error) {
	var out MonitorResponse
	if err := c.do(ctx, request{method: http.MethodGet, path: monitorPath(id), out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}

// UpdateMonitor replaces a monitor's configuration if its current revision is revisionID
// (412 otherwise). An empty revisionID skips the check.
func (c *Client) UpdateMonitor(ctx context.Context, id, revisionID, idempotencyKey string, w MonitorWrite) (*MonitorResponse, error) {
	var out MonitorResponse
	h := http.Header{}
	h.Set("Idempotency-Key", idempotencyKey)
	if revisionID != "" {
		h.Set("If-Match", IfMatch(revisionID))
	}
	if err := c.do(ctx, request{method: http.MethodPut, path: monitorPath(id), header: h, body: w, out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}

// DeleteMonitor deletes a monitor if its current revision is revisionID (412 otherwise).
// Deleting a deleted monitor succeeds. An empty revisionID skips the check.
func (c *Client) DeleteMonitor(ctx context.Context, id, revisionID, idempotencyKey string) error {
	h := http.Header{}
	h.Set("Idempotency-Key", idempotencyKey)
	if revisionID != "" {
		h.Set("If-Match", IfMatch(revisionID))
	}
	return c.do(ctx, request{method: http.MethodDelete, path: monitorPath(id), header: h})
}

// System describes the serving node.
func (c *Client) System(ctx context.Context) (*SystemResponse, error) {
	var out SystemResponse
	if err := c.do(ctx, request{method: http.MethodGet, path: "/api/v1/system", out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}

// Nodes lists the registered nodes.
func (c *Client) Nodes(ctx context.Context) (*NodeList, error) {
	var out NodeList
	if err := c.do(ctx, request{method: http.MethodGet, path: "/api/v1/nodes", out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}

// Mesh is the serving node's view of its peers.
func (c *Client) Mesh(ctx context.Context) (*MeshResponse, error) {
	var out MeshResponse
	if err := c.do(ctx, request{method: http.MethodGet, path: "/api/v1/mesh", out: &out}); err != nil {
		return nil, err
	}
	return &out, nil
}
