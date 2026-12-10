package provider

import (
	"context"
	"fmt"
	"net/http"
	"testing"
	"time"

	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/plancheck"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// A single real deployment exercises the references among these resources,
// replacement of all writable fields and Terraform's refresh/import round trips.
func TestAccConfigurationLifecycle(t *testing.T) {
	start := time.Now().UTC().Add(time.Hour).Truncate(time.Second)
	stamp := fmt.Sprintf("%x", start.UnixNano())
	config := func(updated bool) string {
		title, selector, recipients, scope := "first", "", `url_ref = "acc-slack"`, ""
		target, severity := "slack", "info"
		if updated {
			title, target, severity = "revised", "email", "warning"
			selector, recipients = `pages = [meshuptime_status_page.test.id]`, `to = ["ops@example.org"]`
			scope = `monitors = [meshuptime_monitor.test.id]`
		}
		return fmt.Sprintf(`
resource "meshuptime_monitor" "test" {
  name = "acc-config-%[1]s"
  interval_seconds = 60
  timeout_ms = 3000
  enabled = false
  tcp = { host = "example.org", port = 443 }
}
resource "meshuptime_status_page" "test" {
  slug = "acc-%[1]s"
  title = %[2]q
  public = %[3]t
  sections = [{name = "Services", components = [{name = "API", monitor_id = meshuptime_monitor.test.id}]}]
}
resource "meshuptime_notification_channel" "test" {
  name = %[2]q
  enabled = false
  %[9]s
  target = {
    type = %[4]q
    %[5]s
  }
}
resource "meshuptime_announcement" "test" {
  title = %[2]q
  body = "Maintenance notice."
  severity = %[6]q
  published = %[3]t
  %[7]s
}
resource "meshuptime_maintenance_window" "test" {
  title = %[2]q
  monitors = [meshuptime_monitor.test.id]
  starts_at = %[8]q
  ends_at = %[10]q
  message = "Database upgrade"
}`, stamp, title, updated, target, recipients, severity, selector, start.Format("2006-01-02T15:04:05.000Z"), scope, start.Add(time.Hour).Format("2006-01-02T15:04:05.000Z"))
	}
	resources := []struct {
		name       string
		collection client.Collection
	}{
		{"status_page", client.StatusPages}, {"notification_channel", client.Channels}, {"announcement", client.Announcements}, {"maintenance_window", client.Maintenance},
	}
	steps := []resource.TestStep{{Config: config(false)}}
	changed := resource.TestStep{Config: config(true)}
	for _, r := range resources {
		addr := "meshuptime_" + r.name + ".test"
		changed.ConfigPlanChecks.PreApply = append(changed.ConfigPlanChecks.PreApply, plancheck.ExpectResourceAction(addr, plancheck.ResourceActionUpdate))
	}
	steps = append(steps, changed)
	// Change each object directly through the API, then reapply precisely the
	// same HCL. A provider that ignores drift, or uses a stale ETag, fails here.
	ids := make(map[client.Collection]string)
	var monitor string
	steps[len(steps)-1].Check = func(s *terraform.State) error {
		monitor = s.RootModule().Resources["meshuptime_monitor.test"].Primary.ID
		for _, r := range resources {
			ids[r.collection] = s.RootModule().Resources["meshuptime_"+r.name+".test"].Primary.ID
		}
		return nil
	}
	drift := resource.TestStep{Config: config(true), ConfigPlanChecks: changed.ConfigPlanChecks}
	drift.PreConfig = func() {
		ctx, c := context.Background(), testClient(t)
		bodies := map[client.Collection]client.Document{
			client.StatusPages:   {"slug": "acc-" + stamp, "title": "Outside edit", "public": false, "sections": []any{map[string]any{"name": "Services", "components": []any{map[string]any{"name": "External label", "monitor_id": monitor}}}}},
			client.Channels:      {"name": "Outside edit", "enabled": false, "events": []string{"opened"}, "monitors": "all", "target": map[string]string{"type": "slack", "url_ref": "acc-slack"}},
			client.Announcements: {"title": "Outside edit", "body": "Revised manually", "severity": "info", "pages": "all", "published": false},
			client.Maintenance:   {"title": "Outside edit", "monitors": []string{monitor}, "starts_at": start.Add(time.Minute).Format(time.RFC3339), "ends_at": start.Add(time.Hour).Format(time.RFC3339)},
		}
		for _, r := range resources {
			id := ids[r.collection]
			doc, err := c.GetConfig(ctx, r.collection, id)
			if err != nil {
				t.Fatal(err)
			}
			etag, _ := doc["etag"].(string)
			if _, err := c.WriteConfig(ctx, r.collection, id, etag, bodies[r.collection]); err != nil {
				t.Fatalf("external %s edit: %v", r.name, err)
			}
			if r.collection != client.Maintenance {
				if _, err := c.WriteConfig(ctx, r.collection, id, etag, bodies[r.collection]); client.StatusOf(err) != http.StatusPreconditionFailed {
					t.Fatalf("%s accepted a stale revision: %v", r.name, err)
				}
			}
		}
	}
	drift.Check = func(s *terraform.State) error {
		for _, r := range resources {
			item := s.RootModule().Resources["meshuptime_"+r.name+".test"].Primary
			key := "title"
			if r.collection == client.Channels {
				key = "name"
			}
			if item.ID != ids[r.collection] || item.Attributes[key] != "revised" {
				return fmt.Errorf("%s was not restored in place", r.name)
			}
		}
		return nil
	}
	steps = append(steps, drift)
	for _, r := range resources {
		steps = append(steps, resource.TestStep{ResourceName: "meshuptime_" + r.name + ".test", ImportState: true, ImportStateVerify: true})
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories, Steps: steps,
		CheckDestroy: func(s *terraform.State) error {
			c := testClient(t)
			for _, r := range resources {
				row := s.RootModule().Resources["meshuptime_"+r.name+".test"]
				if row == nil {
					return fmt.Errorf("missing destroy check for %s", r.name)
				}
				got, err := c.GetConfig(context.Background(), r.collection, row.Primary.ID)
				if r.collection == client.Maintenance {
					if err != nil || got["phase"] != "cancelled" {
						return fmt.Errorf("maintenance did not cancel: %v (%v)", got["phase"], err)
					}
				} else if status := client.StatusOf(err); status != http.StatusNotFound && status != http.StatusGone {
					return fmt.Errorf("deleted %s: %v", r.name, err)
				}
			}
			return checkDestroyed(s)
		},
	})
}
