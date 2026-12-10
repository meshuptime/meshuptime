package provider

import (
	"regexp"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/listvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/setvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/setdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

type configDefinition struct {
	name       string
	collection client.Collection
	schema     schema.Schema
}

func textField(desc string, required bool, min, max int) schema.StringAttribute {
	return schema.StringAttribute{MarkdownDescription: desc, Required: required, Optional: !required,
		Validators: []validator.String{stringvalidator.UTF8LengthBetween(min, max)}}
}

func stringChoice(desc string, choices ...string) schema.StringAttribute {
	return schema.StringAttribute{Required: true, MarkdownDescription: desc, Validators: []validator.String{stringvalidator.OneOf(choices...)}}
}

func boolWithDefault(desc string, def bool) schema.BoolAttribute {
	return schema.BoolAttribute{MarkdownDescription: desc, Optional: true, Computed: true, Default: booldefault.StaticBool(def)}
}

func stringSet(desc string, required bool, min, max int, each ...validator.String) schema.SetAttribute {
	validators := []validator.Set{setvalidator.SizeBetween(min, max)}
	if len(each) > 0 {
		validators = append(validators, setvalidator.ValueStringsAre(each...))
	}
	return schema.SetAttribute{MarkdownDescription: desc, Required: required, Optional: !required, ElementType: types.StringType, Validators: validators}
}

var uuidValue = stringvalidator.RegexMatches(regexp.MustCompile(`^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$`), "use a lowercase UUID")
var secretRef = stringvalidator.RegexMatches(regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,63}$`), "use the name of a node-local secret")

func baseConfig(name string, k client.Collection, description string, fields map[string]schema.Attribute) configDefinition {
	fields["id"] = schema.StringAttribute{Computed: true, MarkdownDescription: "Resource UUID. Import with this id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}}
	if k != client.Maintenance {
		fields["etag"] = schema.StringAttribute{Computed: true, MarkdownDescription: "Version used for conditional updates and deletion."}
	}
	return configDefinition{name, k, schema.Schema{MarkdownDescription: description, Attributes: fields}}
}

func statusPageResource() resource.Resource {
	domains := stringSet("Public domains, lowercase without a trailing dot.", false, 0, 5, stringvalidator.RegexMatches(regexp.MustCompile(`^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`), "use a canonical DNS name"))
	domains.Computed = true
	empty, _ := types.SetValue(types.StringType, nil)
	domains.Default = setdefault.StaticValue(empty)
	slug := textField("Page path below the default host (without a slash).", true, 2, 63)
	slug.Validators = append(slug.Validators, stringvalidator.RegexMatches(regexp.MustCompile(`^[a-z0-9][a-z0-9-]{1,62}$`), "use lowercase letters, digits and hyphens"))
	return &configResource{def: baseConfig("status_page", client.StatusPages, "A public status page or private draft. Sections and components retain their order.", map[string]schema.Attribute{
		"slug": slug, "title": textField("Public page title.", true, 1, 100), "public": schema.BoolAttribute{Required: true, MarkdownDescription: "Publish the page. False keeps it as a draft."},
		"description": schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString(""), MarkdownDescription: "Public description (up to 500 characters)."},
		"home_url":    textField("Optional HTTP(S) link back to the service.", false, 1, 300), "domains": domains,
		"uptime_days": schema.Int64Attribute{Optional: true, Computed: true, Default: int64default.StaticInt64(90), Validators: []validator.Int64{int64validator.Between(0, 90)}, MarkdownDescription: "Days of uptime. Zero hides the bars."},
		"sections": schema.ListNestedAttribute{Required: true, Validators: []validator.List{listvalidator.SizeBetween(1, 20)}, MarkdownDescription: "Ordered groups of components.", NestedObject: schema.NestedAttributeObject{Attributes: map[string]schema.Attribute{
			"name": textField("Section heading.", true, 1, 60), "components": schema.ListNestedAttribute{Required: true, Validators: []validator.List{listvalidator.SizeBetween(1, 50)}, MarkdownDescription: "Ordered public labels for the monitors in this section.", NestedObject: schema.NestedAttributeObject{Attributes: map[string]schema.Attribute{
				"name": textField("Public component name.", true, 1, 60), "monitor_id": schema.StringAttribute{Required: true, Validators: []validator.String{uuidValue}, MarkdownDescription: "Monitor UUID."},
			}}},
		}}},
	})}
}

func announcementResource() resource.Resource {
	return &configResource{def: baseConfig("announcement", client.Announcements, "An announcement on all published pages, or a selected set. Turning on notification affects its first publication.", map[string]schema.Attribute{
		"title": textField("Public title.", true, 1, 120), "body": textField("Plain-text announcement body.", true, 1, 2000),
		"severity":  stringChoice("One of `info`, `warning`, `critical`.", "info", "warning", "critical"),
		"pages":     stringSet("Status page UUIDs. Omit to select all pages, including future pages.", false, 1, 20, uuidValue),
		"published": schema.BoolAttribute{Required: true, MarkdownDescription: "False keeps the announcement in draft."},
		"notify":    boolWithDefault("Notify matching channels on first publication.", false),
		"starts_at": timeField("Optional start time.", false), "ends_at": timeField("Optional end time.", false),
	})}
}

func channelResource() resource.Resource {
	ref := schema.StringAttribute{Optional: true, Validators: []validator.String{secretRef}, MarkdownDescription: "Name of a node-local secret (never its value)."}
	events := stringSet("Notification events to deliver.", false, 1, 7, stringvalidator.OneOf("opened", "resolved", "reopened", "acknowledged", "updated", "maintenance", "announcement"))
	events.Computed = true
	v, _ := types.SetValue(types.StringType, []attr.Value{types.StringValue("opened"), types.StringValue("resolved"), types.StringValue("reopened"), types.StringValue("maintenance")})
	events.Default = setdefault.StaticValue(v)
	return &configResource{def: baseConfig("notification_channel", client.Channels, "A notification destination. Configure secret values on the nodes that deliver, and refer to them by name here.", map[string]schema.Attribute{
		"name": textField("Channel name.", true, 1, 100), "enabled": boolWithDefault("Deliver notifications.", true),
		"events": events, "monitors": stringSet("Monitor UUIDs. Omit to select all monitors.", false, 1, 100, uuidValue),
		"target": schema.SingleNestedAttribute{Required: true, MarkdownDescription: "A webhook (`url`, optional `secret_ref`), Slack or Discord (`url_ref`), or email (`to`).", Attributes: map[string]schema.Attribute{
			"type": stringChoice("Delivery protocol.", "webhook", "slack", "discord", "email"), "url": textField("Public webhook destination.", false, 1, 2000),
			"secret_ref": ref, "url_ref": ref, "to": stringSet("Email recipients.", false, 1, 10),
		}},
	})}
}

func timeField(desc string, required bool) schema.StringAttribute {
	return schema.StringAttribute{MarkdownDescription: desc + " RFC 3339, to millisecond precision.", Required: required, Optional: !required,
		Validators: []validator.String{stringvalidator.RegexMatches(regexp.MustCompile(`^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,3})?(Z|[+-]\d{2}:\d{2})$`), "use RFC 3339 with at most three fractional digits")}}
}

func maintenanceResource() resource.Resource {
	return &configResource{def: baseConfig("maintenance_window", client.Maintenance, "A scheduled maintenance window. Destroy cancels an outstanding window; completed and cancelled windows keep their history. Editing an ended window requires replacement.", map[string]schema.Attribute{
		"title": textField("Window title.", true, 1, 200), "monitors": stringSet("Monitor UUIDs under maintenance.", true, 1, 20, uuidValue),
		"starts_at": timeField("Start of maintenance.", true), "ends_at": timeField("End, at most 30 days after the start.", true), "message": textField("Optional maintenance message.", false, 1, 1500),
		"phase": schema.StringAttribute{Computed: true, MarkdownDescription: "Current phase from the incident API: scheduled, in progress, completed or cancelled."},
	})}
}
