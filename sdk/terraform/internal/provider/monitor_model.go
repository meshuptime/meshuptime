package provider

import (
	"context"
	"fmt"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/hashicorp/terraform-plugin-framework/types/basetypes"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

type monitorModel struct {
	ID              types.String `tfsdk:"id"`
	Name            types.String `tfsdk:"name"`
	Enabled         types.Bool   `tfsdk:"enabled"`
	IntervalSeconds types.Int64  `tfsdk:"interval_seconds"`
	TimeoutMS       types.Int64  `tfsdk:"timeout_ms"`

	HTTP      *httpCheckModel      `tfsdk:"http"`
	TCP       *tcpCheckModel       `tfsdk:"tcp"`
	DNS       *dnsCheckModel       `tfsdk:"dns"`
	TLS       *tlsCheckModel       `tfsdk:"tls"`
	Heartbeat *heartbeatCheckModel `tfsdk:"heartbeat"`

	// Policy is an object (not a struct pointer) because it can be unknown in a plan: the
	// server picks it when the configuration leaves it out (see policyStateForUnknown).
	Policy types.Object `tfsdk:"policy"`
	Health *healthModel `tfsdk:"health"`

	Revision  types.String `tfsdk:"revision"`
	Status    types.String `tfsdk:"status"`
	CreatedAt types.String `tfsdk:"created_at"`
}

type httpCheckModel struct {
	URL             types.String `tfsdk:"url"`
	Method          types.String `tfsdk:"method"`
	ExpectedStatus  types.List   `tfsdk:"expected_status"`
	Headers         types.Map    `tfsdk:"headers"`
	ExpectHeaders   types.Map    `tfsdk:"expect_headers"`
	BodyContains    types.String `tfsdk:"body_contains"`
	FollowRedirects types.Bool   `tfsdk:"follow_redirects"`
}

type tcpCheckModel struct {
	Host types.String `tfsdk:"host"`
	Port types.Int64  `tfsdk:"port"`
}

type dnsCheckModel struct {
	Name       types.String `tfsdk:"name"`
	RecordType types.String `tfsdk:"record_type"`
	Expected   types.List   `tfsdk:"expected"`
}

type tlsCheckModel struct {
	Host             types.String `tfsdk:"host"`
	Port             types.Int64  `tfsdk:"port"`
	MinDaysRemaining types.Int64  `tfsdk:"min_days_remaining"`
}

type heartbeatCheckModel struct {
	GraceSeconds types.Int64 `tfsdk:"grace_seconds"`
}

type healthModel struct {
	Rule             types.String `tfsdk:"rule"`
	Regions          types.List   `tfsdk:"regions"`
	FailAfter        types.Int64  `tfsdk:"fail_after"`
	RecoverAfter     types.Int64  `tfsdk:"recover_after"`
	MinFresh         types.Int64  `tfsdk:"min_fresh"`
	FreshnessSeconds types.Int64  `tfsdk:"freshness_seconds"`
}

var healthAttrTypes = map[string]attr.Type{
	"rule":              types.StringType,
	"regions":           types.ListType{ElemType: types.StringType},
	"fail_after":        types.Int64Type,
	"recover_after":     types.Int64Type,
	"min_fresh":         types.Int64Type,
	"freshness_seconds": types.Int64Type,
}

type policyModel struct {
	Mode      types.String `tfsdk:"mode"`
	Regions   types.List   `tfsdk:"regions"`
	PerRegion types.Int64  `tfsdk:"per_region"`
	Replicas  types.Int64  `tfsdk:"replicas"`
}

var policyAttrTypes = map[string]attr.Type{
	"mode":       types.StringType,
	"regions":    types.ListType{ElemType: types.StringType},
	"per_region": types.Int64Type,
	"replicas":   types.Int64Type,
}

// toWrite builds the request body from a plan. Every value is known at apply time, except a
// policy left for the server to choose, which is not sent.
func (m *monitorModel) toWrite(ctx context.Context) (client.MonitorWrite, diag.Diagnostics) {
	var diags diag.Diagnostics
	w := client.MonitorWrite{
		Name:            m.Name.ValueString(),
		IntervalSeconds: m.IntervalSeconds.ValueInt64(),
		TimeoutMS:       m.TimeoutMS.ValueInt64(),
		Enabled:         m.Enabled.IsNull() || m.Enabled.ValueBool(),
	}

	switch {
	case m.HTTP != nil:
		h := &client.HTTPCheck{
			URL:             m.HTTP.URL.ValueString(),
			Method:          m.HTTP.Method.ValueString(),
			ExpectedStatus:  []int64{},
			Headers:         map[string]string{},
			ExpectHeaders:   map[string]string{},
			FollowRedirects: m.HTTP.FollowRedirects.IsNull() || m.HTTP.FollowRedirects.ValueBool(),
		}
		if h.Method == "" {
			h.Method = "get"
		}
		if !m.HTTP.ExpectedStatus.IsNull() {
			diags.Append(m.HTTP.ExpectedStatus.ElementsAs(ctx, &h.ExpectedStatus, false)...)
		}
		if !m.HTTP.Headers.IsNull() {
			diags.Append(m.HTTP.Headers.ElementsAs(ctx, &h.Headers, false)...)
		}
		if !m.HTTP.ExpectHeaders.IsNull() {
			diags.Append(m.HTTP.ExpectHeaders.ElementsAs(ctx, &h.ExpectHeaders, false)...)
		}
		if !m.HTTP.BodyContains.IsNull() {
			s := m.HTTP.BodyContains.ValueString()
			h.BodyContains = &s
		}
		w.Check.HTTP = h
	case m.TCP != nil:
		w.Check.TCP = &client.TCPCheck{Host: m.TCP.Host.ValueString(), Port: m.TCP.Port.ValueInt64()}
	case m.DNS != nil:
		d := &client.DNSCheck{Name: m.DNS.Name.ValueString(), RecordType: m.DNS.RecordType.ValueString(), Expected: []string{}}
		if !m.DNS.Expected.IsNull() {
			diags.Append(m.DNS.Expected.ElementsAs(ctx, &d.Expected, false)...)
		}
		w.Check.DNS = d
	case m.TLS != nil:
		w.Check.TLS = &client.TLSCheck{
			Host: m.TLS.Host.ValueString(), Port: m.TLS.Port.ValueInt64(), MinDaysRemaining: m.TLS.MinDaysRemaining.ValueInt64(),
		}
	case m.Heartbeat != nil:
		w.Check.Heartbeat = &client.HeartbeatCheck{GraceSeconds: m.Heartbeat.GraceSeconds.ValueInt64()}
	default:
		diags.AddError("No check", "Set exactly one of http, tcp, dns, tls or heartbeat.")
	}

	w.Health = client.DefaultHealth()
	if h := m.Health; h != nil {
		w.Health.Rule = h.Rule.ValueString()
		if !h.Regions.IsNull() {
			diags.Append(h.Regions.ElementsAs(ctx, &w.Health.Regions, false)...)
		}
		w.Health.FailAfter = h.FailAfter.ValueInt64()
		w.Health.RecoverAfter = h.RecoverAfter.ValueInt64()
		w.Health.MinFresh = h.MinFresh.ValueInt64()
		if !h.FreshnessSeconds.IsNull() {
			fresh := h.FreshnessSeconds.ValueInt64()
			w.Health.FreshnessSeconds = &fresh
		}
	}

	if !known(m.Policy) {
		// The server's default for the check: round_robin, or all_eligible for a heartbeat.
		return w, diags
	}
	var pm policyModel
	diags.Append(m.Policy.As(ctx, &pm, basetypes.ObjectAsOptions{})...)
	if diags.HasError() {
		return w, diags
	}
	w.Policy = &client.Policy{}
	switch mode := pm.Mode.ValueString(); mode {
	case client.PolicyRoundRobin:
		w.Policy.RoundRobin = &client.RoundRobinPolicy{}
	case client.PolicySingle:
		w.Policy.Single = &client.SinglePolicy{}
	case client.PolicyAllEligible:
		w.Policy.AllEligible = &client.AllEligiblePolicy{}
	case client.PolicyRegions:
		r := &client.RegionsPolicy{Regions: []string{}, PerRegion: pm.PerRegion.ValueInt64()}
		if !pm.Regions.IsNull() {
			diags.Append(pm.Regions.ElementsAs(ctx, &r.Regions, false)...)
		}
		w.Policy.Regions = r
	case client.PolicyReplicated:
		w.Policy.Replicated = &client.ReplicatedPolicy{Replicas: pm.Replicas.ValueInt64()}
	default:
		diags.AddError("Unknown policy mode", fmt.Sprintf("Policy mode %q is not one of %v.", mode, client.PolicyModes))
	}
	return w, diags
}

// setMeta copies the server-owned fields.
func (m *monitorModel) setMeta(r *client.MonitorResponse) {
	m.ID = types.StringValue(r.ID)
	m.Revision = types.StringValue(r.Revision.ID)
	m.Status = types.StringValue(r.Status)
	m.CreatedAt = types.StringValue(r.CreatedAt)
}

// setFromResponse replaces the whole model with the server's view. When the response has no
// configuration (an unreadable revision), the configuration attributes become null, so the next
// plan proposes writing the configuration again.
func (m *monitorModel) setFromResponse(r *client.MonitorResponse) diag.Diagnostics {
	var diags diag.Diagnostics
	m.setMeta(r)
	m.Name = types.StringPointerValue(r.Name)
	m.Enabled = types.BoolPointerValue(r.Enabled)
	m.IntervalSeconds = types.Int64PointerValue(r.IntervalSeconds)
	m.TimeoutMS = types.Int64PointerValue(r.TimeoutMS)
	m.HTTP, m.TCP, m.DNS, m.TLS, m.Heartbeat = nil, nil, nil, nil, nil
	m.Policy = types.ObjectNull(policyAttrTypes)

	if c := r.Check; c != nil {
		switch {
		case c.HTTP != nil:
			h := c.HTTP
			statuses := make([]attr.Value, 0, len(h.ExpectedStatus))
			for _, s := range h.ExpectedStatus {
				statuses = append(statuses, types.Int64Value(s))
			}
			headers := make(map[string]attr.Value, len(h.Headers))
			for k, v := range h.Headers {
				headers[k] = types.StringValue(v)
			}
			list, d := types.ListValue(types.Int64Type, statuses)
			diags.Append(d...)
			hmap, d := types.MapValue(types.StringType, headers)
			diags.Append(d...)
			expect := make(map[string]attr.Value, len(h.ExpectHeaders))
			for k, v := range h.ExpectHeaders {
				expect[k] = types.StringValue(v)
			}
			emap, d := types.MapValue(types.StringType, expect)
			diags.Append(d...)
			m.HTTP = &httpCheckModel{
				URL:             types.StringValue(h.URL),
				Method:          types.StringValue(h.Method),
				ExpectedStatus:  list,
				Headers:         hmap,
				ExpectHeaders:   emap,
				BodyContains:    types.StringPointerValue(h.BodyContains),
				FollowRedirects: types.BoolValue(h.FollowRedirects),
			}
		case c.TCP != nil:
			m.TCP = &tcpCheckModel{Host: types.StringValue(c.TCP.Host), Port: types.Int64Value(c.TCP.Port)}
		case c.DNS != nil:
			list, d := stringList(c.DNS.Expected)
			diags.Append(d...)
			m.DNS = &dnsCheckModel{
				Name: types.StringValue(c.DNS.Name), RecordType: types.StringValue(c.DNS.RecordType), Expected: list,
			}
		case c.TLS != nil:
			m.TLS = &tlsCheckModel{
				Host: types.StringValue(c.TLS.Host), Port: types.Int64Value(c.TLS.Port),
				MinDaysRemaining: types.Int64Value(c.TLS.MinDaysRemaining),
			}
		case c.Heartbeat != nil:
			m.Heartbeat = &heartbeatCheckModel{GraceSeconds: types.Int64Value(c.Heartbeat.GraceSeconds)}
		}
	}

	m.Health = nil
	if h := r.Health; h != nil {
		hm := &healthModel{
			Rule: types.StringValue(h.Rule), Regions: types.ListNull(types.StringType),
			FailAfter: types.Int64Value(h.FailAfter), RecoverAfter: types.Int64Value(h.RecoverAfter),
			MinFresh: types.Int64Value(h.MinFresh), FreshnessSeconds: types.Int64Null(),
		}
		if len(h.Regions) > 0 {
			list, d := stringList(h.Regions)
			diags.Append(d...)
			hm.Regions = list
		}
		if h.FreshnessSeconds != nil {
			hm.FreshnessSeconds = types.Int64Value(*h.FreshnessSeconds)
		}
		m.Health = hm
	}

	if p := r.Policy; p != nil {
		attrs := map[string]attr.Value{
			"mode":       types.StringValue(p.Mode()),
			"regions":    types.ListNull(types.StringType),
			"per_region": types.Int64Null(),
			"replicas":   types.Int64Null(),
		}
		switch {
		case p.Regions != nil:
			list, d := stringList(p.Regions.Regions)
			diags.Append(d...)
			attrs["regions"] = list
			attrs["per_region"] = types.Int64Value(p.Regions.PerRegion)
		case p.Replicated != nil:
			attrs["replicas"] = types.Int64Value(p.Replicated.Replicas)
		}
		obj, d := types.ObjectValue(policyAttrTypes, attrs)
		diags.Append(d...)
		m.Policy = obj
	}
	return diags
}

func stringList(values []string) (types.List, diag.Diagnostics) {
	elems := make([]attr.Value, 0, len(values))
	for _, v := range values {
		elems = append(elems, types.StringValue(v))
	}
	return types.ListValue(types.StringType, elems)
}
