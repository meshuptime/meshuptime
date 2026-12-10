package provider

import (
	"context"
	"fmt"
	"net/http"
	"regexp"
	"strings"
	"time"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/listvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/mapvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/resourcevalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/mapdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/objectdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

var (
	noControlChars = regexp.MustCompile(`^\P{Cc}*$`)
	// RFC 9110 token characters, as the server checks header names.
	headerName  = regexp.MustCompile("^[!#$%&'*+\\-.^_`|~0-9A-Za-z]+$")
	headerValue = regexp.MustCompile(`^[\t\x20-\x7e]*$`)
)

// keepActiveStatus plans the prior status when it is "active": updating an active monitor
// leaves it active. Any other status ("unsupported", "unreadable") may change on the write, so
// it stays unknown until the apply.
type keepActiveStatus struct{}

func (keepActiveStatus) Description(context.Context) string {
	return "Keeps an active status across updates."
}

func (m keepActiveStatus) MarkdownDescription(ctx context.Context) string { return m.Description(ctx) }

func (keepActiveStatus) PlanModifyString(_ context.Context, req planmodifier.StringRequest, resp *planmodifier.StringResponse) {
	if req.StateValue.IsNull() || !req.PlanValue.IsUnknown() || req.ConfigValue.IsUnknown() {
		return
	}
	if req.StateValue.ValueString() == client.StatusActive {
		resp.PlanValue = req.StateValue
	}
}

// policyStateForUnknown is UseStateForUnknown for `policy`, which the server picks when the
// configuration leaves it out: `round_robin`, or `all_eligible` for a heartbeat monitor. A
// monitor that keeps its kind of check keeps the policy it has. One that becomes a heartbeat
// monitor, or stops being one, gets the server's choice again: the prior policy may be one the
// server refuses for the new check (round_robin for a heartbeat), or a default that no longer
// applies.
type policyStateForUnknown struct{}

func (policyStateForUnknown) Description(context.Context) string {
	return "Keeps the policy the server chose, unless the check becomes or stops being a heartbeat."
}

func (m policyStateForUnknown) MarkdownDescription(ctx context.Context) string {
	return m.Description(ctx)
}

func (policyStateForUnknown) PlanModifyObject(ctx context.Context, req planmodifier.ObjectRequest, resp *planmodifier.ObjectResponse) {
	if req.StateValue.IsNull() || !req.PlanValue.IsUnknown() || req.ConfigValue.IsUnknown() {
		return
	}
	var was, is types.Object
	resp.Diagnostics.Append(req.State.GetAttribute(ctx, path.Root("heartbeat"), &was)...)
	resp.Diagnostics.Append(req.Plan.GetAttribute(ctx, path.Root("heartbeat"), &is)...)
	if resp.Diagnostics.HasError() || was.IsNull() != is.IsNull() {
		return
	}
	resp.PlanValue = req.StateValue
}

// notFoundWait is how long Read keeps asking about a monitor this node answers 404 for:
// writes replicate asynchronously, so a node can briefly not know a monitor created elsewhere.
// A deleted monitor answers 410 and is dropped at once.
var notFoundWait = 30 * time.Second

// notFoundPoll is the pause between those reads.
var notFoundPoll = time.Second

var (
	_ resource.Resource                     = (*monitorResource)(nil)
	_ resource.ResourceWithConfigure        = (*monitorResource)(nil)
	_ resource.ResourceWithImportState      = (*monitorResource)(nil)
	_ resource.ResourceWithConfigValidators = (*monitorResource)(nil)
	_ resource.ResourceWithValidateConfig   = (*monitorResource)(nil)
	_ resource.ResourceWithModifyPlan       = (*monitorResource)(nil)
)

// NewMonitorResource is the meshuptime_monitor resource.
func NewMonitorResource() resource.Resource { return &monitorResource{} }

type monitorResource struct {
	client *client.Client
}

func (r *monitorResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_monitor"
}

// checkAttrs are the nested attribute names of each check type, for mapping API field errors.
var checkAttrs = map[string][]string{
	client.CheckHTTP:      {"url", "method", "expected_status", "headers", "expect_headers", "body_contains", "follow_redirects"},
	client.CheckTCP:       {"host", "port"},
	client.CheckDNS:       {"name", "record_type", "expected"},
	client.CheckTLS:       {"host", "port", "min_days_remaining"},
	client.CheckHeartbeat: {"grace_seconds"},
}

func (r *monitorResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	emptyInts, _ := types.ListValue(types.Int64Type, []attr.Value{})
	emptyStrings, _ := types.ListValue(types.StringType, []attr.Value{})
	emptyMap, _ := types.MapValue(types.StringType, map[string]attr.Value{})
	defaultHealth, _ := types.ObjectValue(healthAttrTypes, map[string]attr.Value{
		"rule":              types.StringValue(client.HealthMajority),
		"regions":           types.ListNull(types.StringType),
		"fail_after":        types.Int64Value(2),
		"recover_after":     types.Int64Value(2),
		"min_fresh":         types.Int64Value(1),
		"freshness_seconds": types.Int64Null(),
	})
	host := func(desc string) schema.StringAttribute {
		return schema.StringAttribute{
			MarkdownDescription: desc,
			Required:            true,
			Validators:          []validator.String{stringvalidator.UTF8LengthBetween(1, client.HostMaxLength)},
		}
	}
	port := schema.Int64Attribute{
		MarkdownDescription: "TCP port.",
		Required:            true,
		Validators:          []validator.Int64{int64validator.Between(client.PortMin, client.PortMax)},
	}

	resp.Schema = schema.Schema{
		MarkdownDescription: "A monitor: one check (`http`, `tcp`, `dns`, `tls` or `heartbeat`), how often it runs, and " +
			"where. Every change is an in-place update (`PUT` replaces the whole configuration with a new revision), " +
			"guarded by `If-Match` so an edit made outside Terraform since the last refresh fails the apply instead of " +
			"being overwritten.",
		Attributes: map[string]schema.Attribute{
			"id": schema.StringAttribute{
				MarkdownDescription: "Monitor id (a UUID).",
				Computed:            true,
				PlanModifiers:       []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
			},
			"name": schema.StringAttribute{
				MarkdownDescription: "1–200 characters, no control characters.",
				Required:            true,
				Validators: []validator.String{
					stringvalidator.UTF8LengthBetween(client.NameMinLength, client.NameMaxLength),
					stringvalidator.RegexMatches(noControlChars, "must not contain control characters"),
				},
			},
			"enabled": schema.BoolAttribute{
				MarkdownDescription: "Whether the monitor runs. Defaults to `true`.",
				Optional:            true,
				Computed:            true,
				Default:             booldefault.StaticBool(true),
			},
			"interval_seconds": schema.Int64Attribute{
				MarkdownDescription: "How often the check runs, 10–86400 seconds.",
				Required:            true,
				Validators:          []validator.Int64{int64validator.Between(client.IntervalSecondsMin, client.IntervalSecondsMax)},
			},
			"timeout_ms": schema.Int64Attribute{
				MarkdownDescription: "Per-attempt timeout, 100–60000 ms and at most `interval_seconds * 1000`.",
				Required:            true,
				Validators:          []validator.Int64{int64validator.Between(client.TimeoutMSMin, client.TimeoutMSMax)},
			},

			client.CheckHTTP: schema.SingleNestedAttribute{
				MarkdownDescription: "An HTTP(S) request.",
				Optional:            true,
				Attributes: map[string]schema.Attribute{
					"url": schema.StringAttribute{
						MarkdownDescription: "`http` or `https` URL without credentials.",
						Required:            true,
						Validators:          []validator.String{stringvalidator.LengthBetween(1, client.URLMaxLength)},
					},
					"method": schema.StringAttribute{
						MarkdownDescription: "`get` (default), `head` or `post`, lower case as the API spells them.",
						Optional:            true,
						Computed:            true,
						Default:             stringdefault.StaticString("get"),
						Validators:          []validator.String{stringvalidator.OneOf(client.HTTPMethods...)},
					},
					"expected_status": schema.ListAttribute{
						MarkdownDescription: "Accepted status codes (at most 20). Empty (the default) accepts 200–399.",
						ElementType:         types.Int64Type,
						Optional:            true,
						Computed:            true,
						Default:             listdefault.StaticValue(emptyInts),
						Validators: []validator.List{
							listvalidator.SizeAtMost(client.ExpectedStatusMaxItems),
							listvalidator.ValueInt64sAre(int64validator.Between(client.StatusCodeMin, client.StatusCodeMax)),
						},
					},
					"headers": schema.MapAttribute{
						MarkdownDescription: "Extra request headers (at most 20). Sensitive, because they often carry credentials.",
						ElementType:         types.StringType,
						Optional:            true,
						Computed:            true,
						Sensitive:           true,
						Default:             mapdefault.StaticValue(emptyMap),
						Validators: []validator.Map{
							mapvalidator.SizeAtMost(client.HeadersMaxEntries),
							mapvalidator.KeysAre(
								stringvalidator.LengthBetween(1, client.HeaderNameMaxBytes),
								stringvalidator.RegexMatches(headerName, "must be an HTTP header name (letters, digits and !#$%&'*+-.^_`|~)"),
							),
							mapvalidator.ValueStringsAre(
								stringvalidator.LengthAtMost(client.HeaderValueMaxBytes),
								stringvalidator.RegexMatches(headerValue, "must be printable ASCII (tab allowed)"),
							),
						},
					},
					"expect_headers": schema.MapAttribute{
						MarkdownDescription: "Response headers that must be present, each containing the given text (header names are " +
							"case-insensitive; an empty value only requires presence; at most 20).",
						ElementType: types.StringType,
						Optional:    true,
						Computed:    true,
						Default:     mapdefault.StaticValue(emptyMap),
						Validators: []validator.Map{
							mapvalidator.SizeAtMost(client.HeadersMaxEntries),
							mapvalidator.KeysAre(
								stringvalidator.LengthBetween(1, client.HeaderNameMaxBytes),
								stringvalidator.RegexMatches(headerName, "must be an HTTP header name (letters, digits and !#$%&'*+-.^_`|~)"),
							),
						},
					},
					"body_contains": schema.StringAttribute{
						MarkdownDescription: "The response body must contain this text (at most 1024 bytes).",
						Optional:            true,
						Validators:          []validator.String{stringvalidator.LengthBetween(1, client.BodyContainsMaxLength)},
					},
					"follow_redirects": schema.BoolAttribute{
						MarkdownDescription: "Defaults to `true`.",
						Optional:            true,
						Computed:            true,
						Default:             booldefault.StaticBool(true),
					},
				},
			},
			client.CheckTCP: schema.SingleNestedAttribute{
				MarkdownDescription: "A TCP connection.",
				Optional:            true,
				Attributes: map[string]schema.Attribute{
					"host": host("Host name or IP address."),
					"port": port,
				},
			},
			client.CheckDNS: schema.SingleNestedAttribute{
				MarkdownDescription: "A DNS lookup.",
				Optional:            true,
				Attributes: map[string]schema.Attribute{
					"name": host("The name to resolve."),
					"record_type": schema.StringAttribute{
						MarkdownDescription: "One of `a`, `aaaa`, `cname`, `mx`, `txt`, `ns` (lower case, as the API spells them).",
						Required:            true,
						Validators:          []validator.String{stringvalidator.OneOf(client.DNSRecordTypes...)},
					},
					"expected": schema.ListAttribute{
						MarkdownDescription: "Values that must be present in the answer (at most 20). Empty by default.",
						ElementType:         types.StringType,
						Optional:            true,
						Computed:            true,
						Default:             listdefault.StaticValue(emptyStrings),
						Validators: []validator.List{
							listvalidator.SizeAtMost(client.DNSExpectedMaxItems),
							listvalidator.ValueStringsAre(stringvalidator.UTF8LengthBetween(1, client.DNSExpectedValueMaxChars)),
						},
					},
				},
			},
			client.CheckTLS: schema.SingleNestedAttribute{
				MarkdownDescription: "A TLS handshake and certificate expiry check.",
				Optional:            true,
				Attributes: map[string]schema.Attribute{
					"host": host("Host name to connect to and verify."),
					"port": port,
					"min_days_remaining": schema.Int64Attribute{
						MarkdownDescription: "Fail when the certificate expires in fewer days (0–3650).",
						Required:            true,
						Validators:          []validator.Int64{int64validator.Between(0, client.MinDaysRemainingMax)},
					},
				},
			},
			client.CheckHeartbeat: schema.SingleNestedAttribute{
				MarkdownDescription: "A push check: the monitored job reports in, and the monitor fails when it is late.",
				Optional:            true,
				Attributes: map[string]schema.Attribute{
					"grace_seconds": schema.Int64Attribute{
						MarkdownDescription: "How late a heartbeat may be before the monitor fails (0–604800).",
						Required:            true,
						Validators:          []validator.Int64{int64validator.Between(0, client.GraceSecondsMax)},
					},
				},
			},

			"policy": schema.SingleNestedAttribute{
				MarkdownDescription: "Where the monitor runs. Leave it out to let the server choose: `{ mode = \"round_robin\" }` " +
					"(one node runs each check, and the node rotates from one check window to the next), or " +
					"`{ mode = \"all_eligible\" }` for a `heartbeat` monitor. Heartbeat monitors are pinged, not checked, so " +
					"`round_robin` and `single` are refused for them. The chosen policy is kept in the state: removing `policy` " +
					"from the configuration later keeps the current one (set it to change it), unless the check becomes or stops " +
					"being a heartbeat, when the server chooses again.",
				Optional:      true,
				Computed:      true,
				PlanModifiers: []planmodifier.Object{policyStateForUnknown{}},
				Attributes: map[string]schema.Attribute{
					"mode": schema.StringAttribute{
						MarkdownDescription: "`round_robin` (one node per check window, rotating; the server's default), `single` (one " +
							"node, the same node every window), `all_eligible` (every eligible node; the server's default for " +
							"heartbeat monitors), `regions` (`per_region` nodes in each of `regions`) or `replicated` (`replicas` " +
							"nodes anywhere).",
						Required:   true,
						Validators: []validator.String{stringvalidator.OneOf(client.PolicyModes...)},
					},
					"regions": schema.ListAttribute{
						MarkdownDescription: "Regions (1–20, each 1–64 characters), for mode `regions`.",
						ElementType:         types.StringType,
						Optional:            true,
						Validators: []validator.List{
							listvalidator.SizeBetween(1, client.RegionsMaxItems),
							listvalidator.ValueStringsAre(stringvalidator.UTF8LengthBetween(1, client.RegionMaxChars)),
						},
					},
					"per_region": schema.Int64Attribute{
						MarkdownDescription: "Nodes per region (1–100), for mode `regions`.",
						Optional:            true,
						Validators:          []validator.Int64{int64validator.Between(1, client.PerRegionMax)},
					},
					"replicas": schema.Int64Attribute{
						MarkdownDescription: "Number of nodes (1–1000), for mode `replicated`.",
						Optional:            true,
						Validators:          []validator.Int64{int64validator.Between(1, client.ReplicasMax)},
					},
				},
			},

			"health": schema.SingleNestedAttribute{
				MarkdownDescription: "How the nodes' verdicts combine into the monitor's health. Defaults to " +
					"`{ rule = \"majority\", fail_after = 2, recover_after = 2, min_fresh = 1 }`. The `regions` rule and a " +
					"`min_fresh` above 1 are rejected by the server for the `round_robin` and `single` policies, which have one runner.",
				Optional: true,
				Computed: true,
				Default:  objectdefault.StaticValue(defaultHealth),
				Attributes: map[string]schema.Attribute{
					"rule": schema.StringAttribute{
						MarkdownDescription: "`any` node down, a `majority` (default), `all`, or every node in one of `regions`.",
						Optional:            true,
						Computed:            true,
						Default:             stringdefault.StaticString(client.HealthMajority),
						Validators:          []validator.String{stringvalidator.OneOf(client.HealthRules...)},
					},
					"regions": schema.ListAttribute{
						MarkdownDescription: "Regions (1–20, each 1–64 characters) the `regions` rule watches; only with that rule.",
						ElementType:         types.StringType,
						Optional:            true,
						Validators: []validator.List{
							listvalidator.SizeBetween(1, client.RegionsMaxItems),
							listvalidator.ValueStringsAre(stringvalidator.UTF8LengthBetween(1, client.RegionMaxChars)),
						},
					},
					"fail_after": schema.Int64Attribute{
						MarkdownDescription: "Consecutive failures before a node calls the target down (1–10). Defaults to 2.",
						Optional:            true,
						Computed:            true,
						Default:             int64default.StaticInt64(2),
						Validators:          []validator.Int64{int64validator.Between(1, client.HealthAttemptsMax)},
					},
					"recover_after": schema.Int64Attribute{
						MarkdownDescription: "Consecutive successes before a node calls it up again (1–10). Defaults to 2.",
						Optional:            true,
						Computed:            true,
						Default:             int64default.StaticInt64(2),
						Validators:          []validator.Int64{int64validator.Between(1, client.HealthAttemptsMax)},
					},
					"min_fresh": schema.Int64Attribute{
						MarkdownDescription: "Fresh verdicts needed to decide at all (1–1000). Defaults to 1.",
						Optional:            true,
						Computed:            true,
						Default:             int64default.StaticInt64(1),
						Validators:          []validator.Int64{int64validator.Between(1, client.MinFreshMax)},
					},
					"freshness_seconds": schema.Int64Attribute{
						MarkdownDescription: "How old a verdict may be and still count. Unset: three times the larger of the interval and 60 s.",
						Optional:            true,
						Validators:          []validator.Int64{int64validator.AtLeast(0)},
					},
				},
			},

			"revision": schema.StringAttribute{
				MarkdownDescription: "The current revision id. Updates and deletes send it as `If-Match`.",
				Computed:            true,
			},
			"status": schema.StringAttribute{
				MarkdownDescription: "`active`; or `unsupported` (written by a newer meshuptime build, read-only on this " +
					"node) or `unreadable` (this build cannot use the stored configuration; the next apply rewrites it).",
				Computed:      true,
				PlanModifiers: []planmodifier.String{keepActiveStatus{}},
			},
			"created_at": schema.StringAttribute{
				MarkdownDescription: "When the monitor was created (RFC 3339).",
				Computed:            true,
				PlanModifiers:       []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
			},
		},
	}
}

func (r *monitorResource) ConfigValidators(context.Context) []resource.ConfigValidator {
	return []resource.ConfigValidator{
		resourcevalidator.ExactlyOneOf(
			path.MatchRoot(client.CheckHTTP),
			path.MatchRoot(client.CheckTCP),
			path.MatchRoot(client.CheckDNS),
			path.MatchRoot(client.CheckTLS),
			path.MatchRoot(client.CheckHeartbeat),
		),
	}
}

func (r *monitorResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var interval, timeout types.Int64
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("interval_seconds"), &interval)...)
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("timeout_ms"), &timeout)...)
	if known(interval) && known(timeout) && timeout.ValueInt64() > interval.ValueInt64()*1000 {
		resp.Diagnostics.AddAttributeError(path.Root("timeout_ms"), "Timeout longer than the interval",
			fmt.Sprintf("timeout_ms (%d) must be at most interval_seconds * 1000 (%d).", timeout.ValueInt64(), interval.ValueInt64()*1000))
	}

	validateHealth(ctx, req, resp)

	var policy, heartbeat types.Object
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("policy"), &policy)...)
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("heartbeat"), &heartbeat)...)
	if policy.IsNull() || policy.IsUnknown() {
		return
	}
	attrs := policy.Attributes()
	mode, _ := attrs["mode"].(types.String)
	if !known(mode) {
		return
	}
	if !heartbeat.IsNull() && (mode.ValueString() == client.PolicyRoundRobin || mode.ValueString() == client.PolicySingle) {
		resp.Diagnostics.AddAttributeError(path.Root("policy").AtName("mode"), "Policy mode does not apply",
			fmt.Sprintf("Heartbeat monitors are pinged, not checked: mode %s does not apply to them. Leave policy out, "+
				"or use all_eligible.", mode.ValueString()))
	}
	isSet := func(name string) bool { v := attrs[name]; return v != nil && !v.IsNull() }
	want := map[string][]string{
		client.PolicyRoundRobin:  {},
		client.PolicySingle:      {},
		client.PolicyAllEligible: {},
		client.PolicyRegions:     {"regions", "per_region"},
		client.PolicyReplicated:  {"replicas"},
	}[mode.ValueString()]
	for _, name := range []string{"regions", "per_region", "replicas"} {
		needed := false
		for _, w := range want {
			needed = needed || w == name
		}
		p := path.Root("policy").AtName(name)
		switch {
		case needed && !isSet(name):
			resp.Diagnostics.AddAttributeError(p, "Missing policy setting",
				fmt.Sprintf("Mode %q needs %s.", mode.ValueString(), name))
		case !needed && isSet(name):
			resp.Diagnostics.AddAttributeError(p, "Policy setting does not apply",
				fmt.Sprintf("%s applies only to mode %s.", name, map[string]string{
					"regions": client.PolicyRegions, "per_region": client.PolicyRegions, "replicas": client.PolicyReplicated,
				}[name]))
		}
	}
}

// validateHealth checks that `regions` goes with the `regions` rule and only with it.
func validateHealth(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var health types.Object
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("health"), &health)...)
	if health.IsNull() || health.IsUnknown() {
		return
	}
	attrs := health.Attributes()
	rule, _ := attrs["rule"].(types.String)
	regions, _ := attrs["regions"].(types.List)
	if regions.IsUnknown() || rule.IsUnknown() {
		return
	}
	p := path.Root("health").AtName("regions")
	switch {
	case rule.ValueString() == client.HealthRegions && regions.IsNull():
		resp.Diagnostics.AddAttributeError(p, "Missing health setting", `Rule "regions" needs regions.`)
	case rule.ValueString() != client.HealthRegions && !rule.IsNull() && !regions.IsNull():
		resp.Diagnostics.AddAttributeError(p, "Health setting does not apply", "regions applies only to rule regions.")
	case rule.IsNull() && !regions.IsNull():
		resp.Diagnostics.AddAttributeError(p, "Health setting does not apply", "regions applies only to rule regions.")
	}
}

type knowable interface {
	IsNull() bool
	IsUnknown() bool
}

func known(v knowable) bool { return !v.IsNull() && !v.IsUnknown() }

func (r *monitorResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	if req.ProviderData == nil {
		return
	}
	c, ok := req.ProviderData.(*client.Client)
	if !ok {
		resp.Diagnostics.AddError("Unexpected provider data", fmt.Sprintf("Got %T, want *client.Client.", req.ProviderData))
		return
	}
	r.client = c
}

func (r *monitorResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var plan monitorModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	write, diags := plan.toWrite(ctx)
	resp.Diagnostics.Append(diags...)
	if resp.Diagnostics.HasError() {
		return
	}
	// One key for this create: the client's retries reuse it, so an attempt whose outcome was
	// lost cannot create a second monitor.
	mon, err := r.client.CreateMonitor(ctx, client.NewIdempotencyKey(), write)
	if err != nil {
		if p := client.ProblemOf(err); p != nil && p.ResourceID != nil && *p.ResourceID != "" {
			// The server could not confirm the write. Keep the id: Terraform marks the
			// resource tainted, and the next apply checks it and replaces it, instead of
			// possibly leaving an untracked duplicate behind.
			resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), *p.ResourceID)...)
		}
		addAPIError(&resp.Diagnostics, "Could not create the monitor", err, write.Check.Type())
		return
	}
	resp.Diagnostics.Append(plan.setFromResponse(mon)...)
	resp.Diagnostics.Append(resp.State.Set(ctx, &plan)...)
}

// ModifyPlan drops an update whose only difference from the state is `revision` becoming
// unknown. With `policy` left to the server, the framework sees the proposed policy differ from
// the state before policyStateForUnknown restores it, and marks the computed `revision` unknown;
// that is not a change. Any real difference (in the configuration, or made outside Terraform
// and read back) still plans an update.
func (r *monitorResource) ModifyPlan(ctx context.Context, req resource.ModifyPlanRequest, resp *resource.ModifyPlanResponse) {
	if req.State.Raw.IsNull() || req.Plan.Raw.IsNull() {
		return
	}
	var planned types.String
	resp.Diagnostics.Append(resp.Plan.GetAttribute(ctx, path.Root("revision"), &planned)...)
	if resp.Diagnostics.HasError() || !planned.IsUnknown() {
		return
	}
	var prior types.String
	resp.Diagnostics.Append(req.State.GetAttribute(ctx, path.Root("revision"), &prior)...)
	if resp.Diagnostics.HasError() {
		return
	}
	unchanged := resp.Plan
	resp.Diagnostics.Append(unchanged.SetAttribute(ctx, path.Root("revision"), prior)...)
	if !resp.Diagnostics.HasError() && unchanged.Raw.Equal(req.State.Raw) {
		resp.Plan = unchanged
	}
}

func (r *monitorResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state monitorModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	id := state.ID.ValueString()
	mon, err := r.get(ctx, id)
	switch client.StatusOf(err) {
	case 0:
	case http.StatusGone:
		resp.State.RemoveResource(ctx)
		return
	case http.StatusNotFound:
		// Deleted monitors answer 410 for good (compaction keeps the tombstone), so a lasting
		// 404 means this node lost the monitor or is not the node it was created on. Dropping
		// it from state would make the next apply create a second monitor once the node
		// catches up, so stop and let the user decide.
		resp.Diagnostics.AddError("Monitor unknown to this node",
			fmt.Sprintf("The node at the provider's endpoint answered 404 for monitor %s for %s.\n\n"+
				"- If the provider now points at a different node, the monitor may not have replicated there yet: "+
				"point it back at the node that created it, or wait and retry.\n"+
				"- If the monitor is really gone (for example, the node's data was reset), remove it from the state "+
				"with `terraform state rm` (or `tofu state rm`) and apply again to recreate it.", id, notFoundWait))
		return
	}
	if err != nil {
		addAPIError(&resp.Diagnostics, "Could not read the monitor", err, "")
		return
	}

	switch mon.Status {
	case client.StatusDeleted:
		resp.State.RemoveResource(ctx)
		return
	case client.StatusUnsupported:
		// The configuration is not visible here. Keep the last known values, so the plan
		// stays quiet instead of proposing a write the node would refuse.
		state.setMeta(mon)
		resp.Diagnostics.AddWarning("Monitor is read-only on this node",
			fmt.Sprintf("Monitor %s's current revision was written by a newer meshuptime build than the node at the "+
				"provider's endpoint. Its configuration cannot be read or changed there; upgrade the node, or point "+
				"the provider at an upgraded one.", id))
	case client.StatusUnreadable:
		resp.Diagnostics.Append(state.setFromResponse(mon)...)
		reason := ""
		if mon.UnreadableReason != nil {
			reason = " (" + *mon.UnreadableReason + ")"
		}
		resp.Diagnostics.AddWarning("Monitor configuration is unreadable on this node",
			fmt.Sprintf("This meshuptime build cannot use monitor %s's stored configuration%s. The next apply writes "+
				"the configured values again.", id, reason))
	default:
		resp.Diagnostics.Append(state.setFromResponse(mon)...)
	}
	if len(mon.Conflicts) > 0 {
		ids := make([]string, 0, len(mon.Conflicts))
		for _, c := range mon.Conflicts {
			ids = append(ids, c.ID)
		}
		resp.Diagnostics.AddWarning("Concurrent edits on other nodes",
			fmt.Sprintf("Monitor %s has edits from other nodes that lost to revision %s: %s. They are not applied; "+
				"changing the monitor (or applying any change to it) resolves them.", id, mon.Revision.ID, strings.Join(ids, ", ")))
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, &state)...)
}

// get reads a monitor, asking again for a while if the node answers 404 (it may not have
// received the monitor yet).
func (r *monitorResource) get(ctx context.Context, id string) (*client.MonitorResponse, error) {
	deadline := time.Now().Add(notFoundWait)
	for {
		mon, err := r.client.GetMonitor(ctx, id)
		if client.StatusOf(err) != http.StatusNotFound || time.Now().After(deadline) {
			return mon, err
		}
		select {
		case <-ctx.Done():
			// Not wrapped: the caller must not mistake an interrupted wait for a 404.
			return nil, fmt.Errorf("%w while waiting for monitor %s to replicate (last answer: %v)", ctx.Err(), id, err)
		case <-time.After(notFoundPoll):
		}
	}
}

func (r *monitorResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state monitorModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	write, diags := plan.toWrite(ctx)
	resp.Diagnostics.Append(diags...)
	if resp.Diagnostics.HasError() {
		return
	}
	id := state.ID.ValueString()
	mon, err := r.client.UpdateMonitor(ctx, id, state.Revision.ValueString(), client.NewIdempotencyKey(), write)
	if err != nil {
		switch client.StatusOf(err) {
		case http.StatusPreconditionFailed:
			resp.Diagnostics.AddError("Monitor changed outside this run",
				fmt.Sprintf("Monitor %s is no longer at revision %s on the server: someone changed it after Terraform "+
					"last read it. Nothing was written. Run plan again to see the current configuration, then apply.\n\n%s",
					id, state.Revision.ValueString(), err))
		case http.StatusConflict:
			resp.Diagnostics.AddError("Monitor is read-only on this node",
				fmt.Sprintf("Monitor %s's current revision was written by a newer meshuptime build. Upgrade the node at "+
					"the provider's endpoint, or point the provider at an upgraded node.\n\n%s", id, err))
		case http.StatusGone:
			resp.Diagnostics.AddError("Monitor was deleted",
				fmt.Sprintf("Monitor %s was deleted outside Terraform. Run plan again: Terraform will propose to create "+
					"it.\n\n%s", id, err))
		default:
			addAPIError(&resp.Diagnostics, "Could not update the monitor", err, write.Check.Type())
		}
		return
	}
	resp.Diagnostics.Append(plan.setFromResponse(mon)...)
	resp.Diagnostics.Append(resp.State.Set(ctx, &plan)...)
}

func (r *monitorResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state monitorModel
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	id := state.ID.ValueString()
	err := r.client.DeleteMonitor(ctx, id, state.Revision.ValueString(), client.NewIdempotencyKey())
	switch client.StatusOf(err) {
	case 0:
		if err != nil {
			addAPIError(&resp.Diagnostics, "Could not delete the monitor", err, "")
		}
	case http.StatusNotFound, http.StatusGone:
		// Already gone (or never reached this node): nothing to delete here.
	case http.StatusPreconditionFailed:
		resp.Diagnostics.AddError("Monitor changed outside this run",
			fmt.Sprintf("Monitor %s is no longer at revision %s: someone changed it after Terraform last read it. "+
				"Nothing was deleted. Run plan again, then apply.\n\n%s", id, state.Revision.ValueString(), err))
	default:
		addAPIError(&resp.Diagnostics, "Could not delete the monitor", err, "")
	}
}

func (r *monitorResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resource.ImportStatePassthroughID(ctx, path.Root("id"), req, resp)
}

// addAPIError reports err, attaching each validation failure to the attribute it names.
func addAPIError(diags *diag.Diagnostics, summary string, err error, checkType string) {
	p := client.ProblemOf(err)
	if p == nil || len(p.Errors) == 0 {
		diags.AddError(summary, err.Error())
		return
	}
	for _, fe := range p.Errors {
		detail := fmt.Sprintf("%s: %s", fe.Path, fe.Message)
		if at, ok := attrPath(fe.Path, checkType); ok {
			diags.AddAttributeError(at, summary, detail)
		} else {
			diags.AddError(summary, detail)
		}
	}
}

// attrPath maps an API field path (`check.url`, `policy.regions`, `timeout_ms`) to the
// provider attribute that sets it.
func attrPath(apiPath, checkType string) (path.Path, bool) {
	first, rest, _ := strings.Cut(apiPath, ".")
	next, _, _ := strings.Cut(rest, ".")
	switch first {
	case "name", "enabled", "interval_seconds", "timeout_ms":
		return path.Root(first), true
	case "check":
		names, ok := checkAttrs[checkType]
		if !ok {
			return path.Path{}, false
		}
		p := path.Root(checkType)
		for _, n := range names {
			if n == next {
				return p.AtName(n), true
			}
		}
		return p, true
	case "policy":
		p := path.Root("policy")
		switch next {
		case "mode", "regions", "per_region", "replicas":
			return p.AtName(next), true
		}
		return p, true
	case "health":
		p := path.Root("health")
		switch next {
		case "rule", "regions", "fail_after", "recover_after", "min_fresh", "freshness_seconds":
			return p.AtName(next), true
		}
		return p, true
	}
	return path.Path{}, false
}
