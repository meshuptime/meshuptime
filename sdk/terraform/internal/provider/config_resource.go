package provider

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"sort"
	"time"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

type configResource struct {
	def    configDefinition
	client *client.Client
}

func (r *configResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_" + r.def.name
}
func (r *configResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = r.def.schema
}
func (r *configResource) Configure(_ context.Context, req resource.ConfigureRequest, resp *resource.ConfigureResponse) {
	if req.ProviderData == nil {
		return
	}
	var ok bool
	r.client, ok = req.ProviderData.(*client.Client)
	if !ok {
		resp.Diagnostics.AddError("Unexpected provider data", fmt.Sprintf("Got %T; expected *client.Client.", req.ProviderData))
	}
}
func (r *configResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resource.ImportStatePassthroughID(ctx, path.Root("id"), req, resp)
}

// Only configured fields go on the wire. In particular the expanded page
// components in GET include labels and health fields a PUT must never send.
func wireValue(v attr.Value) (any, error) {
	if v.IsNull() {
		return nil, nil
	}
	if v.IsUnknown() {
		return nil, fmt.Errorf("value is still unknown at apply")
	}
	switch x := v.(type) {
	case types.String:
		return x.ValueString(), nil
	case types.Int64:
		return x.ValueInt64(), nil
	case types.Bool:
		return x.ValueBool(), nil
	case types.Set:
		return wireElements(x.Elements())
	case types.List:
		return wireElements(x.Elements())
	case types.Object:
		out := map[string]any{}
		for k, a := range x.Attributes() {
			value, e := wireValue(a)
			if e != nil {
				return nil, fmt.Errorf("%s: %w", k, e)
			}
			if value != nil {
				out[k] = value
			}
		}
		return out, nil
	default:
		return nil, fmt.Errorf("unsupported configuration type %T", v)
	}
}
func wireElements(elems []attr.Value) ([]any, error) {
	out := make([]any, 0, len(elems))
	for i, e := range elems {
		val, err := wireValue(e)
		if err != nil {
			return nil, fmt.Errorf("[%d]: %w", i, err)
		}
		out = append(out, val)
	}
	return out, nil
}

func (r *configResource) writeBody(ctx context.Context, p tfsdk.Plan, d *diag.Diagnostics) client.Document {
	var obj types.Object
	d.Append(p.Get(ctx, &obj)...)
	if d.HasError() {
		return nil
	}
	out := client.Document{}
	for k, a := range r.def.schema.Attributes {
		if !a.IsOptional() && !a.IsRequired() {
			continue
		}
		v, err := wireValue(obj.Attributes()[k])
		if err != nil {
			d.AddAttributeError(path.Root(k), "Invalid configuration", err.Error())
			continue
		}
		if v != nil {
			out[k] = v
		}
	}
	switch r.def.collection {
	case client.Channels:
		if out["monitors"] == nil {
			out["monitors"] = "all"
		}
	case client.Announcements:
		if out["pages"] == nil {
			out["pages"] = "all"
		}
	}
	return out
}

func (r *configResource) setState(ctx context.Context, s *tfsdk.State, doc client.Document, prior types.Object, d *diag.Diagnostics) {
	if id, ok := doc["id"].(string); !ok || id == "" {
		d.AddError("Invalid API response", "The response contained no resource UUID.")
		return
	}
	switch r.def.collection {
	case client.Maintenance:
		win, ok := doc["window"].(map[string]any)
		if !ok {
			d.AddError("Invalid maintenance response", "Missing incident window.")
			return
		}
		doc["starts_at"], doc["ends_at"] = win["starts_at"], win["ends_at"]
	default:
		if etag, ok := doc["etag"].(string); !ok || etag == "" {
			d.AddError("Invalid API response", "The response contained no ETag.")
			return
		}
	}
	for _, k := range []string{"pages", "monitors"} {
		if str, ok := doc[k].(string); ok && str == "all" {
			doc[k] = nil
		}
	}
	// The server pretty-prints instants in UTC with milliseconds. Preserve a
	// configured offset/precision if it names the same instant, but surface real drift.
	for _, k := range []string{"starts_at", "ends_at"} {
		old, ok := prior.Attributes()[k].(types.String)
		remote, _ := doc[k].(string)
		if ok && known(old) {
			a, e1 := time.Parse(time.RFC3339Nano, old.ValueString())
			b, e2 := time.Parse(time.RFC3339Nano, remote)
			if e1 == nil && e2 == nil && a.Equal(b) {
				doc[k] = old.ValueString()
			}
		}
	}
	raw, err := json.Marshal(doc)
	if err == nil {
		// Strip server-owned fields (also inside sections/components and targets).
		var val tftypes.Value
		val, err = tftypes.ValueFromJSONWithOpts(raw, r.def.schema.Type().TerraformType(ctx), tftypes.ValueFromJSONOpts{IgnoreUndefinedAttributes: true})
		if err == nil {
			s.Raw = val
			return
		}
	}
	d.AddError("Could not decode "+r.def.name, err.Error())
}

func (r *configResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	body := r.writeBody(ctx, req.Plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	var plan types.Object
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	doc, err := r.client.WriteConfig(ctx, r.def.collection, "", "", body)
	if err != nil {
		if p := client.ProblemOf(err); p != nil && p.ResourceID != nil {
			resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), *p.ResourceID)...)
		}
		resp.Diagnostics.AddError("Could not create "+r.def.name, err.Error())
		return
	}
	r.setState(ctx, &resp.State, doc, plan, &resp.Diagnostics)
}

func field(s types.Object, k string) string {
	v, _ := s.Attributes()[k].(types.String)
	return v.ValueString()
}
func (r *configResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var state types.Object
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	doc, err := r.client.GetConfig(ctx, r.def.collection, field(state, "id"))
	if status := client.StatusOf(err); status == http.StatusNotFound || status == http.StatusGone {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		resp.Diagnostics.AddError("Could not read "+r.def.name, err.Error())
		return
	}
	r.setState(ctx, &resp.State, doc, state, &resp.Diagnostics)
}
func (r *configResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var state, plan types.Object
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	body := r.writeBody(ctx, req.Plan, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	doc, err := r.client.WriteConfig(ctx, r.def.collection, field(state, "id"), field(state, "etag"), body)
	if err != nil {
		configError("update "+r.def.name, err, &resp.Diagnostics)
		return
	}
	r.setState(ctx, &resp.State, doc, plan, &resp.Diagnostics)
}
func (r *configResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var state types.Object
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.client.RemoveConfig(ctx, r.def.collection, field(state, "id"), field(state, "etag")); err != nil {
		configError("delete "+r.def.name, err, &resp.Diagnostics)
	}
}
func configError(op string, err error, d *diag.Diagnostics) {
	if client.StatusOf(err) == http.StatusPreconditionFailed {
		d.AddError("Resource changed outside this run", "Refresh and plan again before retrying: "+err.Error())
		return
	}
	d.AddError("Could not "+op, err.Error())
}

func (r *configResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	if r.def.collection == client.Channels {
		var target types.Object
		root := path.Root("target")
		resp.Diagnostics.Append(req.Config.GetAttribute(ctx, root, &target)...)
		if resp.Diagnostics.HasError() || target.IsUnknown() || target.IsNull() {
			return
		}
		fields := target.Attributes()
		kind := fields["type"].(types.String)
		if !known(kind) {
			return
		}
		required := map[string]string{"slack": "url_ref", "discord": "url_ref", "webhook": "url", "email": "to"}[kind.ValueString()]
		if required == "" {
			return
		}
		if fields[required].IsNull() {
			resp.Diagnostics.AddAttributeError(root.AtName(required), "Missing notification destination", fmt.Sprintf("A %s channel requires %s.", kind.ValueString(), required))
		}
		for name, value := range fields {
			if name != "type" && name != required && !(kind.ValueString() == "webhook" && name == "secret_ref") && !value.IsNull() && !value.IsUnknown() {
				resp.Diagnostics.AddAttributeError(root.AtName(name), "Unexpected target field", fmt.Sprintf("A %s channel does not accept %s.", kind.ValueString(), name))
			}
		}
	}
	if r.def.collection != client.Maintenance && r.def.collection != client.Announcements {
		return
	}
	var start, end types.String
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("starts_at"), &start)...)
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("ends_at"), &end)...)
	var first, last time.Time
	for _, item := range []struct {
		key     string
		value   types.String
		instant *time.Time
	}{{"starts_at", start, &first}, {"ends_at", end, &last}} {
		if known(item.value) {
			parsed, err := time.Parse(time.RFC3339Nano, item.value.ValueString())
			if err != nil {
				resp.Diagnostics.AddAttributeError(path.Root(item.key), "Invalid RFC 3339 timestamp", err.Error())
			} else {
				*item.instant = parsed
			}
		}
	}
	if first.IsZero() || last.IsZero() {
		return
	}
	limit := 30 * 24 * time.Hour
	if r.def.collection == client.Announcements {
		limit = 366 * 24 * time.Hour
	}
	if !last.After(first) || last.Sub(first) > limit {
		resp.Diagnostics.AddAttributeError(path.Root("ends_at"), "Invalid window", fmt.Sprintf("The end must be after the start and within %d days.", int(limit.Hours()/24)))
	}
}
func (r *configResource) ModifyPlan(ctx context.Context, req resource.ModifyPlanRequest, resp *resource.ModifyPlanResponse) {
	if r.def.collection != client.Maintenance || req.State.Raw.IsNull() || req.Plan.Raw.IsNull() {
		return
	}
	var state, plan types.Object
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	if resp.Diagnostics.HasError() {
		return
	}
	phase := field(state, "phase")
	if phase != "completed" && phase != "cancelled" {
		return
	}
	var changed []string
	for k, a := range r.def.schema.Attributes {
		if (a.IsOptional() || a.IsRequired()) && !plan.Attributes()[k].Equal(state.Attributes()[k]) {
			changed = append(changed, k)
		}
	}
	sort.Strings(changed)
	for _, k := range changed {
		resp.RequiresReplace = append(resp.RequiresReplace, path.Root(k))
	}
}
