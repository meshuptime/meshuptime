package client

import (
	"context"
	"fmt"
	"net/http"
	"net/url"
)

// Collections whose spec is replaced as a whole. Maintenance uses the incident
// projection to read and a cancellation event to destroy.
type Collection string

const (
	StatusPages   Collection = "status-pages"
	Announcements Collection = "announcements"
	Channels      Collection = "notification-channels"
	Maintenance   Collection = "maintenance"
)

type Document map[string]any

func (k Collection) path(id string) string {
	p := "/api/v1/" + string(k)
	if id != "" {
		p += "/" + url.PathEscape(id)
	}
	return p
}

func (c *Client) GetConfig(ctx context.Context, k Collection, id string) (Document, error) {
	p := k.path(id)
	if k == Maintenance {
		p = "/api/v1/incidents/" + url.PathEscape(id)
	}
	var out Document
	err := c.do(ctx, request{method: http.MethodGet, path: p, out: &out})
	if err == nil && k == Maintenance && out["kind"] != "maintenance" {
		return nil, fmt.Errorf("incident %s is not a maintenance window", id)
	}
	return out, err
}

func (c *Client) WriteConfig(ctx context.Context, k Collection, id, etag string, body Document) (Document, error) {
	h := http.Header{}
	h.Set("Idempotency-Key", NewIdempotencyKey())
	method := http.MethodPost
	if id != "" {
		method = http.MethodPut
		if k != Maintenance {
			if etag == "" {
				return nil, fmt.Errorf("missing ETag for %s/%s; refresh state before replacing", k, id)
			}
			h.Set("If-Match", IfMatch(etag))
		}
	}
	var out Document
	err := c.do(ctx, request{method: method, path: k.path(id), header: h, body: body, out: &out})
	return out, err
}

func (c *Client) RemoveConfig(ctx context.Context, k Collection, id, etag string) error {
	p := k.path(id)
	h := http.Header{}
	h.Set("Idempotency-Key", NewIdempotencyKey())
	method := http.MethodDelete
	if k == Maintenance {
		method, p = http.MethodPost, p+"/cancel"
	} else {
		if etag == "" {
			return fmt.Errorf("missing ETag for %s/%s; refresh state before deleting", k, id)
		}
		h.Set("If-Match", IfMatch(etag))
	}
	err := c.do(ctx, request{method: method, path: p, header: h})
	if StatusOf(err) == http.StatusNotFound || StatusOf(err) == http.StatusGone {
		return nil
	}
	if detail := ProblemOf(err); k == Maintenance && StatusOf(err) == http.StatusConflict && detail != nil && detail.Code == "maintenance-ended" {
		return nil
	}
	return err
}
