// Package contract checks the hand-written client (internal/client) against a meshuptime API
// document. In the monorepo the tests read the server's OpenAPI document from the same checkout.
package contract

import (
	"encoding/json"
	"fmt"
	"reflect"
	"slices"
	"sort"
	"strings"

	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

type doc struct {
	Paths      map[string]map[string]operation `json:"paths"`
	Components struct {
		Schemas map[string]*schema `json:"schemas"`
	} `json:"components"`
}

type operation struct {
	Parameters []struct {
		Name string `json:"name"`
		In   string `json:"in"`
	} `json:"parameters"`
}

type schema struct {
	Ref        string             `json:"$ref"`
	Type       any                `json:"type"`
	Enum       []any              `json:"enum"`
	Properties map[string]*schema `json:"properties"`
	Required   []string           `json:"required"`
	OneOf      []*schema          `json:"oneOf"`
	Minimum    *float64           `json:"minimum"`
	Maximum    *float64           `json:"maximum"`
	MinLength  *float64           `json:"minLength"`
	MaxLength  *float64           `json:"maxLength"`
	MaxItems   *float64           `json:"maxItems"`
}

// Check compares the client (internal/client) with an API document and returns one line per
// disagreement; none means the provider can use that API as it is. It reports:
//   - a write schema (MonitorWrite, a check or policy variant) that gains, loses or renames a
//     field: PUT replaces the whole configuration, so an unsent field would be reset on every
//     apply;
//   - a response field the client reads that disappears or is renamed;
//   - a changed enum, limit, endpoint or concurrency header the provider relies on.
func Check(raw []byte) []string {
	var d doc
	if err := json.Unmarshal(raw, &d); err != nil {
		return []string{fmt.Sprintf("parsing the API document: %v", err)}
	}
	c := &contract{d: d}

	// Write shapes: exact.
	c.exact("MonitorWrite", c.named("MonitorWrite"), reflect.TypeFor[client.MonitorWrite](), "")
	checkVariants := map[string]reflect.Type{
		client.CheckHTTP:      reflect.TypeFor[client.HTTPCheck](),
		client.CheckTCP:       reflect.TypeFor[client.TCPCheck](),
		client.CheckDNS:       reflect.TypeFor[client.DNSCheck](),
		client.CheckTLS:       reflect.TypeFor[client.TLSCheck](),
		client.CheckHeartbeat: reflect.TypeFor[client.HeartbeatCheck](),
	}
	c.union("CheckDto", "type", client.CheckTypes, checkVariants)
	policyVariants := map[string]reflect.Type{
		client.PolicyRoundRobin:  reflect.TypeFor[client.RoundRobinPolicy](),
		client.PolicySingle:      reflect.TypeFor[client.SinglePolicy](),
		client.PolicyAllEligible: reflect.TypeFor[client.AllEligiblePolicy](),
		client.PolicyRegions:     reflect.TypeFor[client.RegionsPolicy](),
		client.PolicyReplicated:  reflect.TypeFor[client.ReplicatedPolicy](),
	}
	c.exact("HealthPolicyDto", c.named("HealthPolicyDto"), reflect.TypeFor[client.HealthPolicy](), "")
	c.union("PolicyDto", "mode", client.PolicyModes, policyVariants)

	// Read shapes: every field the client reads still exists.
	for name, typ := range map[string]reflect.Type{
		"MonitorResponse": reflect.TypeFor[client.MonitorResponse](),
		"RevisionRef":     reflect.TypeFor[client.RevisionRef](),
		"Problem":         reflect.TypeFor[client.Problem](),
		"FieldError":      reflect.TypeFor[client.FieldError](),
		"SystemResponse":  reflect.TypeFor[client.SystemResponse](),
		"NodeList":        reflect.TypeFor[client.NodeList](),
		"NodeResponse":    reflect.TypeFor[client.NodeResponse](),
		"GeoDto":          reflect.TypeFor[client.Geo](),
		"MeshResponse":    reflect.TypeFor[client.MeshResponse](),
		"PeerResponse":    reflect.TypeFor[client.PeerResponse](),
	} {
		c.subset(name, typ)
	}

	// Enums.
	c.enum("HealthRuleDto", client.HealthRules)
	c.enum("HttpMethodDto", client.HTTPMethods)
	c.enum("DnsRecordTypeDto", client.DNSRecordTypes)
	c.enum("MonitorStatus", client.MonitorStatuses)
	c.enum("LivenessDto", client.LivenessValues)

	// Limits.
	w := c.named("MonitorWrite")
	c.limit(w, "MonitorWrite", "name", "minLength", client.NameMinLength)
	c.limit(w, "MonitorWrite", "name", "maxLength", client.NameMaxLength)
	c.limit(w, "MonitorWrite", "interval_seconds", "minimum", client.IntervalSecondsMin)
	c.limit(w, "MonitorWrite", "interval_seconds", "maximum", client.IntervalSecondsMax)
	c.limit(w, "MonitorWrite", "timeout_ms", "minimum", client.TimeoutMSMin)
	c.limit(w, "MonitorWrite", "timeout_ms", "maximum", client.TimeoutMSMax)
	if v := c.variant("CheckDto", "type", client.CheckHTTP); v != nil {
		c.limit(v, "http", "url", "maxLength", client.URLMaxLength)
		c.limit(v, "http", "expected_status", "maxItems", client.ExpectedStatusMaxItems)
		c.limit(v, "http", "body_contains", "maxLength", client.BodyContainsMaxLength)
	}
	for _, tag := range []string{client.CheckTCP, client.CheckTLS} {
		if v := c.variant("CheckDto", "type", tag); v != nil {
			c.limit(v, tag, "host", "maxLength", client.HostMaxLength)
			c.limit(v, tag, "port", "minimum", client.PortMin)
		}
	}
	if v := c.variant("CheckDto", "type", client.CheckDNS); v != nil {
		c.limit(v, "dns", "name", "maxLength", client.HostMaxLength)
		c.limit(v, "dns", "expected", "maxItems", client.DNSExpectedMaxItems)
	}
	if v := c.variant("CheckDto", "type", client.CheckTLS); v != nil {
		c.limit(v, "tls", "min_days_remaining", "maximum", client.MinDaysRemainingMax)
	}
	if v := c.variant("CheckDto", "type", client.CheckHeartbeat); v != nil {
		c.limit(v, "heartbeat", "grace_seconds", "maximum", client.GraceSecondsMax)
	}

	// Endpoints, and the headers that make writes safe to retry and race-free.
	c.op("/api/v1/monitors", "post", "Idempotency-Key")
	c.op("/api/v1/monitors/{id}", "get")
	c.op("/api/v1/monitors/{id}", "put", "If-Match", "Idempotency-Key")
	c.op("/api/v1/monitors/{id}", "delete", "If-Match", "Idempotency-Key")
	c.op("/api/v1/system", "get")
	c.op("/api/v1/nodes", "get")
	c.op("/api/v1/mesh", "get")
	for _, k := range []client.Collection{client.StatusPages, client.Announcements, client.Channels} {
		p := "/api/v1/" + string(k)
		c.op(p, "post", "Idempotency-Key")
		c.op(p+"/{id}", "get")
		c.op(p+"/{id}", "put", "If-Match")
		c.op(p+"/{id}", "delete", "If-Match")
	}
	c.op("/api/v1/maintenance", "post", "Idempotency-Key")
	c.op("/api/v1/maintenance/{id}", "put", "Idempotency-Key")
	c.op("/api/v1/maintenance/{id}/cancel", "post", "Idempotency-Key")
	c.op("/api/v1/incidents/{id}", "get")
	// These resources project the framework schema to JSON rather than Go
	// structs. A new writable property could be reset by an old PUT.
	for name, fields := range map[string]string{
		"ChannelWrite":           "name enabled events monitors target",
		"MaintenanceWrite":       "title monitors starts_at ends_at message",
		"StatusPageWrite":        "slug title public description domains home_url uptime_days sections",
		"StatusPageSectionWrite": "name components", "StatusPageComponentWrite": "name monitor_id",
		"AnnouncementWrite": "title body severity pages published notify starts_at ends_at",
	} {
		if s := c.named(name); s != nil {
			want := strings.Fields(fields)
			have := keys(s.Properties)
			if delta := append(diff(want, have), diff(have, want)...); len(delta) > 0 {
				c.fail("%s: writable fields changed: %v", name, delta)
			}
		}
	}
	return c.problems
}

type contract struct {
	d        doc
	problems []string
}

func (c *contract) fail(format string, args ...any) {
	c.problems = append(c.problems, fmt.Sprintf(format, args...))
}

func (c *contract) named(name string) *schema {
	s := c.d.Components.Schemas[name]
	if s == nil {
		c.fail("%s: no such schema", name)
	}
	return s
}

func (c *contract) resolve(s *schema) *schema {
	for s != nil && s.Ref != "" {
		s = c.d.Components.Schemas[strings.TrimPrefix(s.Ref, "#/components/schemas/")]
	}
	return s
}

// jsonFields lists a struct's JSON names; required = those without omitempty.
func jsonFields(t reflect.Type) (all, required []string) {
	for f := range t.Fields() {
		tag := f.Tag.Get("json")
		if tag == "" || tag == "-" {
			continue
		}
		name, opts, _ := strings.Cut(tag, ",")
		all = append(all, name)
		if !strings.Contains(opts, "omitempty") {
			required = append(required, name)
		}
	}
	return all, required
}

func diff(a, b []string) []string {
	var out []string
	for _, x := range a {
		if !slices.Contains(b, x) {
			out = append(out, x)
		}
	}
	sort.Strings(out)
	return out
}

// exact: the struct's fields (plus the union tag, if any) are the schema's properties, and the
// struct always sends every required property.
func (c *contract) exact(name string, s *schema, t reflect.Type, tag string) {
	s = c.resolve(s)
	if s == nil {
		return
	}
	fields, sent := jsonFields(t)
	if tag != "" {
		fields = append(fields, tag)
		sent = append(sent, tag)
	}
	props := keys(s.Properties)
	if extra := diff(props, fields); len(extra) > 0 {
		c.fail("%s: the API has fields the client does not send: %v", name, extra)
	}
	if gone := diff(fields, props); len(gone) > 0 {
		c.fail("%s: the client sends fields the API does not accept: %v", name, gone)
	}
	if missing := diff(s.Required, sent); len(missing) > 0 {
		c.fail("%s: required fields the client may omit: %v", name, missing)
	}
}

func (c *contract) subset(name string, t reflect.Type) {
	s := c.resolve(c.named(name))
	if s == nil {
		return
	}
	fields, _ := jsonFields(t)
	if gone := diff(fields, keys(s.Properties)); len(gone) > 0 {
		c.fail("%s: the client reads fields the API no longer has: %v", name, gone)
	}
}

func (c *contract) variant(union, tagKey, tag string) *schema {
	u := c.resolve(c.named(union))
	if u == nil {
		return nil
	}
	for _, v := range u.OneOf {
		v = c.resolve(v)
		if p := v.Properties[tagKey]; p != nil && len(p.Enum) == 1 && p.Enum[0] == tag {
			return v
		}
	}
	return nil
}

func (c *contract) union(name, tagKey string, tags []string, variants map[string]reflect.Type) {
	u := c.resolve(c.named(name))
	if u == nil {
		return
	}
	var apiTags []string
	for _, v := range u.OneOf {
		v = c.resolve(v)
		p := v.Properties[tagKey]
		if p == nil || len(p.Enum) != 1 {
			c.fail("%s: a variant without a single %q tag", name, tagKey)
			continue
		}
		apiTags = append(apiTags, fmt.Sprint(p.Enum[0]))
	}
	if extra := diff(apiTags, tags); len(extra) > 0 {
		c.fail("%s: the API has variants the client does not know: %v", name, extra)
	}
	if gone := diff(tags, apiTags); len(gone) > 0 {
		c.fail("%s: the client has variants the API does not: %v", name, gone)
	}
	for _, tag := range tags {
		if v := c.variant(name, tagKey, tag); v != nil {
			c.exact(name+"."+tag, v, variants[tag], tagKey)
		}
	}
}

func (c *contract) enum(name string, values []string) {
	s := c.resolve(c.named(name))
	if s == nil {
		return
	}
	var api []string
	for _, v := range s.Enum {
		api = append(api, fmt.Sprint(v))
	}
	if !slices.Equal(api, values) {
		c.fail("%s: the API's values %v differ from the client's %v", name, api, values)
	}
}

func (c *contract) limit(s *schema, owner, field, keyword string, want int) {
	p := c.resolve(s.Properties[field])
	if p == nil {
		c.fail("%s.%s: no such field", owner, field)
		return
	}
	var got *float64
	switch keyword {
	case "minimum":
		got = p.Minimum
	case "maximum":
		got = p.Maximum
	case "minLength":
		got = p.MinLength
	case "maxLength":
		got = p.MaxLength
	case "maxItems":
		got = p.MaxItems
	}
	if got == nil || int(*got) != want {
		c.fail("%s.%s %s: the API says %v, the provider enforces %d", owner, field, keyword, deref(got), want)
	}
}

func (c *contract) op(path, method string, headers ...string) {
	o, ok := c.d.Paths[path][method]
	if !ok {
		c.fail("%s %s: no such operation", strings.ToUpper(method), path)
		return
	}
	for _, h := range headers {
		found := slices.ContainsFunc(o.Parameters, func(p struct {
			Name string `json:"name"`
			In   string `json:"in"`
		}) bool {
			return p.In == "header" && strings.EqualFold(p.Name, h)
		})
		if !found {
			c.fail("%s %s: no %s header", strings.ToUpper(method), path, h)
		}
	}
}

func keys[V any](m map[string]V) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func deref(f *float64) any {
	if f == nil {
		return "nothing"
	}
	return *f
}
