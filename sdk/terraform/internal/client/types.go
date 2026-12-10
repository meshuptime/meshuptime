package client

import (
	"bytes"
	"encoding/json"
	"fmt"
)

// The JSON shapes of the meshuptime API (api/openapi.json). Write types must match their
// schemas exactly: the server rejects unknown fields, and PUT replaces the whole configuration,
// so a field this provider does not send would be reset on every update. internal/contract
// checks both directions against the vendored document.

// MonitorWrite is a monitor's configuration as POST and PUT take it.
type MonitorWrite struct {
	Name            string `json:"name"`
	Check           Check  `json:"check"`
	IntervalSeconds int64  `json:"interval_seconds"`
	TimeoutMS       int64  `json:"timeout_ms"`
	Enabled         bool   `json:"enabled"`
	// Policy nil leaves the choice to the server: `round_robin`, or `all_eligible` for a
	// heartbeat monitor (the server refuses the one-runner modes for heartbeats).
	Policy *Policy      `json:"policy,omitempty"`
	Health HealthPolicy `json:"health"`
}

// HealthPolicy is the `HealthPolicyDto`: how the nodes' verdicts combine into the monitor's health.
type HealthPolicy struct {
	Rule             string   `json:"rule"`
	Regions          []string `json:"regions,omitempty"`
	FailAfter        int64    `json:"fail_after"`
	RecoverAfter     int64    `json:"recover_after"`
	MinFresh         int64    `json:"min_fresh"`
	FreshnessSeconds *int64   `json:"freshness_seconds,omitempty"`
}

const (
	HealthAny      = "any"
	HealthMajority = "majority"
	HealthAll      = "all"
	HealthRegions  = "regions"
)

// HealthRules are the values of `HealthRuleDto`.
var HealthRules = []string{HealthAny, HealthMajority, HealthAll, HealthRegions}

// DefaultHealth is what the server applies to omitted health fields (and returns when none were set).
func DefaultHealth() HealthPolicy {
	return HealthPolicy{Rule: HealthMajority, FailAfter: 2, RecoverAfter: 2, MinFresh: 1}
}

// Check is the `CheckDto` union: exactly one variant is set. On the wire it is one object with
// a `type` tag beside the variant's fields.
type Check struct {
	HTTP      *HTTPCheck
	TCP       *TCPCheck
	DNS       *DNSCheck
	TLS       *TLSCheck
	Heartbeat *HeartbeatCheck
}

type HTTPCheck struct {
	URL             string            `json:"url"`
	Method          string            `json:"method"`
	ExpectedStatus  []int64           `json:"expected_status"`
	Headers         map[string]string `json:"headers"`
	ExpectHeaders   map[string]string `json:"expect_headers"`
	BodyContains    *string           `json:"body_contains,omitempty"`
	FollowRedirects bool              `json:"follow_redirects"`
}

type TCPCheck struct {
	Host string `json:"host"`
	Port int64  `json:"port"`
}

type DNSCheck struct {
	Name       string   `json:"name"`
	RecordType string   `json:"record_type"`
	Expected   []string `json:"expected"`
}

type TLSCheck struct {
	Host             string `json:"host"`
	Port             int64  `json:"port"`
	MinDaysRemaining int64  `json:"min_days_remaining"`
}

type HeartbeatCheck struct {
	GraceSeconds int64 `json:"grace_seconds"`
}

// Check type tags, in the order the provider schema lists them.
const (
	CheckHTTP      = "http"
	CheckTCP       = "tcp"
	CheckDNS       = "dns"
	CheckTLS       = "tls"
	CheckHeartbeat = "heartbeat"
)

// CheckTypes are the `type` tags of CheckDto.
var CheckTypes = []string{CheckHTTP, CheckTCP, CheckDNS, CheckTLS, CheckHeartbeat}

// Type is the tag of the variant that is set, or "" when none is.
func (c Check) Type() string {
	tag, _, _ := c.variant()
	return tag
}

func (c Check) variant() (string, any, error) {
	var tag string
	var v any
	set := 0
	pick := func(t string, isSet bool, val any) {
		if isSet {
			set++
			tag, v = t, val
		}
	}
	pick(CheckHTTP, c.HTTP != nil, c.HTTP)
	pick(CheckTCP, c.TCP != nil, c.TCP)
	pick(CheckDNS, c.DNS != nil, c.DNS)
	pick(CheckTLS, c.TLS != nil, c.TLS)
	pick(CheckHeartbeat, c.Heartbeat != nil, c.Heartbeat)
	if set != 1 {
		return "", nil, fmt.Errorf("a check needs exactly one variant, got %d", set)
	}
	return tag, v, nil
}

func (c Check) MarshalJSON() ([]byte, error) {
	tag, v, err := c.variant()
	if err != nil {
		return nil, err
	}
	// The server's Vec and map fields reject null: send empty collections instead.
	switch tag {
	case CheckHTTP:
		h := *c.HTTP
		if h.ExpectedStatus == nil {
			h.ExpectedStatus = []int64{}
		}
		if h.Headers == nil {
			h.Headers = map[string]string{}
		}
		if h.ExpectHeaders == nil {
			h.ExpectHeaders = map[string]string{}
		}
		v = h
	case CheckDNS:
		d := *c.DNS
		if d.Expected == nil {
			d.Expected = []string{}
		}
		v = d
	}
	return tagged("type", tag, v)
}

func (c *Check) UnmarshalJSON(data []byte) error {
	tag, err := readTag(data, "type")
	if err != nil {
		return fmt.Errorf("check: %w", err)
	}
	*c = Check{}
	switch tag {
	case CheckHTTP:
		c.HTTP = &HTTPCheck{}
		return untagged(data, "type", c.HTTP)
	case CheckTCP:
		c.TCP = &TCPCheck{}
		return untagged(data, "type", c.TCP)
	case CheckDNS:
		c.DNS = &DNSCheck{}
		return untagged(data, "type", c.DNS)
	case CheckTLS:
		c.TLS = &TLSCheck{}
		return untagged(data, "type", c.TLS)
	case CheckHeartbeat:
		c.Heartbeat = &HeartbeatCheck{}
		return untagged(data, "type", c.Heartbeat)
	default:
		return fmt.Errorf("check type %q is unknown to this provider (a newer meshuptime server?)", tag)
	}
}

// Policy is the `PolicyDto` union (tag `mode`): where a monitor runs.
type Policy struct {
	RoundRobin  *RoundRobinPolicy
	Single      *SinglePolicy
	AllEligible *AllEligiblePolicy
	Regions     *RegionsPolicy
	Replicated  *ReplicatedPolicy
}

// RoundRobinPolicy: one node per check window, rotating (the server's default, except for
// heartbeat monitors).
type RoundRobinPolicy struct{}

// SinglePolicy: one node, the same node every window.
type SinglePolicy struct{}

// AllEligiblePolicy: every eligible node runs the monitor.
type AllEligiblePolicy struct{}

// RegionsPolicy: `per_region` nodes in each listed region.
type RegionsPolicy struct {
	Regions   []string `json:"regions"`
	PerRegion int64    `json:"per_region"`
}

// ReplicatedPolicy: a fixed number of nodes anywhere.
type ReplicatedPolicy struct {
	Replicas int64 `json:"replicas"`
}

const (
	PolicyRoundRobin  = "round_robin"
	PolicySingle      = "single"
	PolicyAllEligible = "all_eligible"
	PolicyRegions     = "regions"
	PolicyReplicated  = "replicated"
)

// PolicyModes are the `mode` tags of PolicyDto.
var PolicyModes = []string{PolicyRoundRobin, PolicySingle, PolicyAllEligible, PolicyRegions, PolicyReplicated}

// Mode is the tag of the variant that is set, or "" when none is.
func (p Policy) Mode() string {
	mode, _, _ := p.variant()
	return mode
}

func (p Policy) variant() (string, any, error) {
	var mode string
	var v any
	set := 0
	pick := func(m string, isSet bool, val any) {
		if isSet {
			set++
			mode, v = m, val
		}
	}
	pick(PolicyRoundRobin, p.RoundRobin != nil, p.RoundRobin)
	pick(PolicySingle, p.Single != nil, p.Single)
	pick(PolicyAllEligible, p.AllEligible != nil, p.AllEligible)
	pick(PolicyRegions, p.Regions != nil, p.Regions)
	pick(PolicyReplicated, p.Replicated != nil, p.Replicated)
	if set != 1 {
		return "", nil, fmt.Errorf("a policy needs exactly one mode, got %d", set)
	}
	return mode, v, nil
}

func (p Policy) MarshalJSON() ([]byte, error) {
	mode, v, err := p.variant()
	if err != nil {
		return nil, err
	}
	if mode == PolicyRegions && p.Regions.Regions == nil {
		r := *p.Regions
		r.Regions = []string{}
		v = r
	}
	return tagged("mode", mode, v)
}

func (p *Policy) UnmarshalJSON(data []byte) error {
	mode, err := readTag(data, "mode")
	if err != nil {
		return fmt.Errorf("policy: %w", err)
	}
	*p = Policy{}
	switch mode {
	case PolicyRoundRobin:
		p.RoundRobin = &RoundRobinPolicy{}
		return untagged(data, "mode", p.RoundRobin)
	case PolicySingle:
		p.Single = &SinglePolicy{}
		return untagged(data, "mode", p.Single)
	case PolicyAllEligible:
		p.AllEligible = &AllEligiblePolicy{}
		return untagged(data, "mode", p.AllEligible)
	case PolicyRegions:
		p.Regions = &RegionsPolicy{}
		return untagged(data, "mode", p.Regions)
	case PolicyReplicated:
		p.Replicated = &ReplicatedPolicy{}
		return untagged(data, "mode", p.Replicated)
	default:
		return fmt.Errorf("policy mode %q is unknown to this provider (a newer meshuptime server?)", mode)
	}
}

// tagged encodes v as an object with key = tag added.
func tagged(key, tag string, v any) ([]byte, error) {
	raw, err := json.Marshal(v)
	if err != nil {
		return nil, err
	}
	fields := map[string]json.RawMessage{}
	if err := json.Unmarshal(raw, &fields); err != nil {
		return nil, err
	}
	quoted, _ := json.Marshal(tag)
	fields[key] = quoted
	return json.Marshal(fields)
}

func readTag(data []byte, key string) (string, error) {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(data, &fields); err != nil {
		return "", err
	}
	raw, ok := fields[key]
	if !ok {
		return "", fmt.Errorf("missing %q", key)
	}
	var tag string
	if err := json.Unmarshal(raw, &tag); err != nil {
		return "", fmt.Errorf("%q is not a string", key)
	}
	return tag, nil
}

// untagged decodes data (minus the tag) into v, rejecting fields v does not know: a response
// with fields this provider cannot represent must not be silently truncated, because the next
// PUT would drop them.
func untagged(data []byte, key string, v any) error {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(data, &fields); err != nil {
		return err
	}
	delete(fields, key)
	rest, err := json.Marshal(fields)
	if err != nil {
		return err
	}
	dec := json.NewDecoder(bytes.NewReader(rest))
	dec.DisallowUnknownFields()
	if err := dec.Decode(v); err != nil {
		return fmt.Errorf("%T: %w (a newer meshuptime server?)", v, err)
	}
	return nil
}

// Monitor statuses (`MonitorStatus`).
const (
	StatusActive      = "active"
	StatusDeleted     = "deleted"
	StatusUnsupported = "unsupported"
	StatusUnreadable  = "unreadable"
)

// MonitorStatuses are the values of MonitorStatus.
var MonitorStatuses = []string{StatusActive, StatusDeleted, StatusUnsupported, StatusUnreadable}

// MonitorResponse is a monitor as the serving node sees it. The configuration fields are
// absent when the current revision is unsupported or unreadable on that node.
type MonitorResponse struct {
	ID               string        `json:"id"`
	Name             *string       `json:"name,omitempty"`
	Check            *Check        `json:"check,omitempty"`
	IntervalSeconds  *int64        `json:"interval_seconds,omitempty"`
	TimeoutMS        *int64        `json:"timeout_ms,omitempty"`
	Enabled          *bool         `json:"enabled,omitempty"`
	Policy           *Policy       `json:"policy,omitempty"`
	Health           *HealthPolicy `json:"health,omitempty"`
	Status           string        `json:"status"`
	ReadOnly         bool          `json:"read_only"`
	Revision         RevisionRef   `json:"revision"`
	Conflicts        []RevisionRef `json:"conflicts"`
	CreatedAt        string        `json:"created_at"`
	UnreadableReason *string       `json:"unreadable_reason,omitempty"`
}

// RevisionRef names one immutable revision of a monitor.
type RevisionRef struct {
	ID           string  `json:"id"`
	ParentID     *string `json:"parent_id,omitempty"`
	Clock        int64   `json:"clock"`
	Kind         string  `json:"kind"`
	CreatedAt    string  `json:"created_at"`
	AuthorNodeID string  `json:"author_node_id"`
}

// SystemResponse describes the serving node's build and runtime.
type SystemResponse struct {
	NodeID           string `json:"node_id"`
	NodeName         string `json:"node_name"`
	Region           string `json:"region"`
	AppVersion       string `json:"app_version"`
	GitSHA           string `json:"git_sha"`
	SchemaVersion    int64  `json:"schema_version"`
	CorrosionVersion string `json:"corrosion_version"`
	MeshMode         string `json:"mesh_mode"`
	StartedAt        string `json:"started_at"`
	UptimeSeconds    int64  `json:"uptime_seconds"`
}

// NodeList is the body of GET /api/v1/nodes.
type NodeList struct {
	Items []NodeResponse `json:"items"`
}

// NodeResponse is one registered node.
type NodeResponse struct {
	ID            string            `json:"id"`
	Name          string            `json:"name"`
	Region        string            `json:"region"`
	DeploymentID  string            `json:"deployment_id"`
	AppVersion    string            `json:"app_version"`
	SchemaVersion int64             `json:"schema_version"`
	Roles         []string          `json:"roles"`
	Capabilities  []string          `json:"capabilities"`
	Capacity      int64             `json:"capacity"`
	Labels        map[string]string `json:"labels"`
	RegisteredAt  string            `json:"registered_at"`
	UpdatedAt     string            `json:"updated_at"`
	Local         bool              `json:"local"`
	Liveness      string            `json:"liveness"`
	Ready         *bool             `json:"ready,omitempty"`
	Geo           *Geo              `json:"geo,omitempty"`
}

// Geo is a node's location.
type Geo struct {
	Lat float64 `json:"lat"`
	Lon float64 `json:"lon"`
}

// MeshResponse is the serving node's view of its peers.
type MeshResponse struct {
	LocalNodeID   string         `json:"local_node_id"`
	LocalIsolated bool           `json:"local_isolated"`
	Peers         []PeerResponse `json:"peers"`
}

// PeerResponse is one peer as the serving node sees it.
type PeerResponse struct {
	ID            string `json:"id"`
	Name          string `json:"name"`
	Region        string `json:"region"`
	Liveness      string `json:"liveness"`
	AppVersion    string `json:"app_version"`
	SchemaVersion int64  `json:"schema_version"`
	Ready         *bool  `json:"ready,omitempty"`
}

// Liveness values (`LivenessDto`).
var LivenessValues = []string{"self", "unknown", "alive", "suspect", "down", "left"}

// HTTP methods (`HttpMethodDto`) and DNS record types (`DnsRecordTypeDto`), as the API spells them.
var (
	HTTPMethods    = []string{"get", "head", "post"}
	DNSRecordTypes = []string{"a", "aaaa", "cname", "mx", "txt", "ns"}
)

// Limits from the API schema; the provider validates them at plan time, and the contract test
// keeps them equal to the vendored document. (JSON Schema's maxLength counts characters; the
// server counts bytes for url and body_contains, characters elsewhere, and the provider's
// validators follow the server.)
const (
	NameMinLength          = 1
	NameMaxLength          = 200
	IntervalSecondsMin     = 10
	IntervalSecondsMax     = 86400
	TimeoutMSMin           = 100
	TimeoutMSMax           = 60000
	URLMaxLength           = 2048
	ExpectedStatusMaxItems = 20
	BodyContainsMaxLength  = 1024
	HostMaxLength          = 253
	PortMin                = 1
	PortMax                = 65535
	DNSExpectedMaxItems    = 20
	MinDaysRemainingMax    = 3650
	GraceSecondsMax        = 604800
	// HeadersMaxEntries is stated in prose only ("at most 20"), so the contract test cannot check it.
	HeadersMaxEntries = 20
	// The health limits are in the document as property bounds, but the contract test does not read them.
	HealthAttemptsMax = 10
	MinFreshMax       = 1000
)

// Rules from meshuptime's domain validation (crates/domain/src/monitor/spec.rs) that the API
// document does not state, so the contract test cannot check them. The provider enforces them
// at plan time for earlier errors; the server enforces them regardless.
const (
	StatusCodeMin            = 100
	StatusCodeMax            = 599
	HeaderNameMaxBytes       = 128
	HeaderValueMaxBytes      = 1024
	DNSExpectedValueMaxChars = 255
	RegionsMaxItems          = 20
	RegionMaxChars           = 64
	PerRegionMax             = 100
	ReplicasMax              = 1000
)
