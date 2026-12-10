package provider

import (
	"context"
	"fmt"
	"regexp"
	"strings"
	"testing"

	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/knownvalue"
	"github.com/hashicorp/terraform-plugin-testing/plancheck"
	"github.com/hashicorp/terraform-plugin-testing/statecheck"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
	"github.com/hashicorp/terraform-plugin-testing/tfjsonpath"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

const addr = "meshuptime_monitor.test"

func expect(path tfjsonpath.Path, v knownvalue.Check) statecheck.StateCheck {
	return statecheck.ExpectKnownValue(addr, path, v)
}

func at(name string) tfjsonpath.Path { return tfjsonpath.New(name) }

func update() resource.ConfigPlanChecks {
	return resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{
		plancheck.ExpectResourceAction(addr, plancheck.ResourceActionUpdate),
	}}
}

// HTTP monitor: create with defaults, update every kind of field in place, import, then switch
// the check type (still an in-place update: PUT replaces the whole configuration).
func TestAccMonitor_http(t *testing.T) {
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		CheckDestroy:             checkDestroyed,
		Steps: []resource.TestStep{
			{
				Config: `
resource "meshuptime_monitor" "test" {
  name             = "acc-http"
  interval_seconds = 60
  timeout_ms       = 5000
  http = {
    url             = "https://example.com/health"
    expected_status = [200, 204]
    headers         = { "X-Probe" = "terraform" }
  }
}`,
				ConfigStateChecks: []statecheck.StateCheck{
					expect(at("id"), knownvalue.NotNull()),
					expect(at("revision"), knownvalue.NotNull()),
					expect(at("status"), knownvalue.StringExact("active")),
					expect(at("enabled"), knownvalue.Bool(true)),
					expect(at("http").AtMapKey("method"), knownvalue.StringExact("get")),
					expect(at("http").AtMapKey("follow_redirects"), knownvalue.Bool(true)),
					expect(at("http").AtMapKey("body_contains"), knownvalue.Null()),
					expect(at("http").AtMapKey("expected_status"), knownvalue.ListExact([]knownvalue.Check{
						knownvalue.Int64Exact(200), knownvalue.Int64Exact(204),
					})),
					expect(at("policy").AtMapKey("mode"), knownvalue.StringExact("round_robin")),
					expect(at("tcp"), knownvalue.Null()),
				},
			},
			{
				Config: `
resource "meshuptime_monitor" "test" {
  name             = "acc-http-renamed"
  enabled          = false
  interval_seconds = 120
  timeout_ms       = 10000
  http = {
    url              = "https://example.com/ready"
    method           = "post"
    body_contains    = "ok"
    follow_redirects = false
  }
  policy = {
    mode     = "replicated"
    replicas = 2
  }
}`,
				ConfigPlanChecks: update(),
				ConfigStateChecks: []statecheck.StateCheck{
					expect(at("name"), knownvalue.StringExact("acc-http-renamed")),
					expect(at("enabled"), knownvalue.Bool(false)),
					expect(at("http").AtMapKey("method"), knownvalue.StringExact("post")),
					expect(at("http").AtMapKey("body_contains"), knownvalue.StringExact("ok")),
					expect(at("http").AtMapKey("expected_status"), knownvalue.ListSizeExact(0)),
					expect(at("http").AtMapKey("headers"), knownvalue.MapSizeExact(0)),
					expect(at("policy").AtMapKey("replicas"), knownvalue.Int64Exact(2)),
				},
			},
			{
				ResourceName:      addr,
				ImportState:       true,
				ImportStateVerify: true,
			},
			{
				Config: `
resource "meshuptime_monitor" "test" {
  name             = "acc-http-renamed"
  interval_seconds = 120
  timeout_ms       = 10000
  tcp = {
    host = "example.com"
    port = 443
  }
}`,
				ConfigPlanChecks: update(),
				ConfigStateChecks: []statecheck.StateCheck{
					expect(at("http"), knownvalue.Null()),
					expect(at("tcp").AtMapKey("port"), knownvalue.Int64Exact(443)),
					// Left out of the configuration, the policy keeps its last value: it is only chosen
					// by the server again when the check becomes or stops being a heartbeat.
					expect(at("policy").AtMapKey("mode"), knownvalue.StringExact("replicated")),
					expect(at("enabled"), knownvalue.Bool(true)),
				},
			},
		},
	})
}

// The other check types and policies: create, import, and the regions policy.
func TestAccMonitor_checkTypes(t *testing.T) {
	cases := map[string]string{
		"dns": `
  dns = {
    name        = "example.com"
    record_type = "aaaa"
    expected    = ["2606:2800:220:1:248:1893:25c8:1946"]
  }`,
		"tls": `
  tls = {
    host               = "example.com"
    port               = 443
    min_days_remaining = 14
  }
  policy = {
    mode       = "regions"
    regions    = ["eu-west", "us-east"]
    per_region = 1
  }`,
		"heartbeat": `
  heartbeat = {
    grace_seconds = 300
  }`,
	}
	for name, body := range cases {
		t.Run(name, func(t *testing.T) {
			resource.Test(t, resource.TestCase{
				ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
				CheckDestroy:             checkDestroyed,
				Steps: []resource.TestStep{
					{
						Config: fmt.Sprintf(`
resource "meshuptime_monitor" "test" {
  name             = "acc-%s"
  interval_seconds = 300
  timeout_ms       = 3000
%s
}`, name, body),
						ConfigStateChecks: []statecheck.StateCheck{
							expect(at(name), knownvalue.NotNull()),
							expect(at("status"), knownvalue.StringExact("active")),
							// The server's choice where none is configured: heartbeat monitors are pinged,
							// not checked, so they get all_eligible; the others round_robin.
							expect(at("policy").AtMapKey("mode"), knownvalue.StringExact(map[string]string{
								"dns": "round_robin", "tls": "regions", "heartbeat": "all_eligible",
							}[name])),
						},
					},
					{ResourceName: addr, ImportState: true, ImportStateVerify: true},
				},
			})
		})
	}
}

// Edits made outside Terraform show up as drift, and the next apply puts the configuration back
// (the update carries the refreshed revision in If-Match).
func TestAccMonitor_changedOutsideTerraform(t *testing.T) {
	var id string
	config := `
resource "meshuptime_monitor" "test" {
  name             = "acc-drift"
  interval_seconds = 60
  timeout_ms       = 1000
  tcp = {
    host = "example.com"
    port = 80
  }
}`
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		CheckDestroy:             checkDestroyed,
		Steps: []resource.TestStep{
			{Config: config, Check: captureID(&id)},
			{
				PreConfig: func() {
					c := testClient(t)
					_, err := c.UpdateMonitor(context.Background(), id, "", client.NewIdempotencyKey(), client.MonitorWrite{
						Name: "changed-by-hand", IntervalSeconds: 60, TimeoutMS: 1000, Enabled: true,
						Check:  client.Check{TCP: &client.TCPCheck{Host: "example.com", Port: 8080}},
						Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}},
						Health: client.DefaultHealth(), // what the provider sends when health is left out
					})
					if err != nil {
						t.Fatal(err)
					}
				},
				Config:           config,
				ConfigPlanChecks: update(),
				ConfigStateChecks: []statecheck.StateCheck{
					expect(at("name"), knownvalue.StringExact("acc-drift")),
					expect(at("tcp").AtMapKey("port"), knownvalue.Int64Exact(80)),
				},
			},
		},
	})
}

// A monitor deleted outside Terraform answers 410: it leaves the state and is created again.
func TestAccMonitor_deletedOutsideTerraform(t *testing.T) {
	var id string
	config := `
resource "meshuptime_monitor" "test" {
  name             = "acc-deleted"
  interval_seconds = 60
  timeout_ms       = 1000
  heartbeat = {
    grace_seconds = 60
  }
}`
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		CheckDestroy:             checkDestroyed,
		Steps: []resource.TestStep{
			{Config: config, Check: captureID(&id)},
			{
				PreConfig: func() {
					if err := testClient(t).DeleteMonitor(context.Background(), id, "", client.NewIdempotencyKey()); err != nil {
						t.Fatal(err)
					}
				},
				Config: config,
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{
					plancheck.ExpectResourceAction(addr, plancheck.ResourceActionCreate),
				}},
			},
		},
	})
}

// Plan-time validation, and a server-side validation failure attached to its attribute.
func TestAccMonitor_validation(t *testing.T) {
	base := func(body string) string {
		return fmt.Sprintf(`
resource "meshuptime_monitor" "test" {
  name             = "acc-invalid"
  interval_seconds = 10
  timeout_ms       = 1000
%s
}`, body)
	}
	tcp := `  tcp = { host = "example.com", port = 80 }`
	steps := []resource.TestStep{
		{Config: base(""), ExpectError: regexp.MustCompile(`(?s)Missing Attribute Configuration.*Exactly one of these attributes must be configured`)},
		{Config: base(tcp + "\n  heartbeat = { grace_seconds = 1 }"), ExpectError: regexp.MustCompile(`(?s)Invalid Attribute Combination.*Exactly one of these attributes must be configured`)},
		{Config: base(`  tcp = { host = "example.com", port = 0 }`), ExpectError: regexp.MustCompile(`(?s)port.*between 1 and 65535`)},
		{Config: base(`  http = { url = "https://example.com", method = "GET" }`), ExpectError: regexp.MustCompile(`(?s)method.*value must be one of`)},
		{Config: base(tcp + "\n  policy = { mode = \"replicated\" }"), ExpectError: regexp.MustCompile(`Mode "replicated" needs replicas`)},
		{Config: base(tcp + "\n  policy = { mode = \"all_eligible\", replicas = 2 }"), ExpectError: regexp.MustCompile(`replicas applies only to mode replicated`)},
		{Config: base("  heartbeat = { grace_seconds = 60 }\n  policy = { mode = \"round_robin\" }"), ExpectError: regexp.MustCompile(`Heartbeat monitors are pinged, not checked`)},
		{Config: base(tcp + "\n  health = { rule = \"regions\" }"), ExpectError: regexp.MustCompile(`Rule "regions" needs regions`)},
		{Config: base(tcp + "\n  health = { rule = \"all\", regions = [\"eu\"] }"), ExpectError: regexp.MustCompile(`regions applies only to rule regions`)},
		{Config: base(tcp + "\n  policy = { mode = \"replicated\", replicas = 0 }"), ExpectError: regexp.MustCompile(`(?s)replicas.*between 1 and 1000`)},
		{Config: base(tcp + "\n  policy = { mode = \"regions\", regions = [], per_region = 1 }"), ExpectError: regexp.MustCompile(`(?s)regions.*at least 1`)},
		{Config: base(`  http = { url = "https://example.com", body_contains = "" }`), ExpectError: regexp.MustCompile(`(?s)body_contains.*between 1 and 1024`)},
		{Config: base(`  http = { url = "https://example.com", expected_status = [99] }`), ExpectError: regexp.MustCompile(`(?s)expected_status.*between 100 and 599`)},
		{Config: base(`  http = { url = "https://example.com", headers = { "bad header" = "x" } }`), ExpectError: regexp.MustCompile(`must be an HTTP header name`)},
		{Config: base(`  http = { url = "https://example.com", headers = { "X-A" = "line\nbreak" } }`), ExpectError: regexp.MustCompile(`must be printable ASCII`)},
		{
			Config: `
resource "meshuptime_monitor" "test" {
  name             = "acc-invalid"
  interval_seconds = 10
  timeout_ms       = 20000
  tcp = { host = "example.com", port = 80 }
}`,
			ExpectError: regexp.MustCompile(`timeout_ms \(20000\) must be at most interval_seconds \* 1000 \(10000\)`),
		},
	}
	for i := range steps {
		steps[i].PlanOnly = true
	}
	// The server's own rules: an ftp URL passes plan-time checks and is refused on apply, with
	// the API field path in the message.
	steps = append(steps, resource.TestStep{
		Config:      base(`  http = { url = "ftp://example.com/file" }`),
		ExpectError: regexp.MustCompile(`(?s)Could not create the monitor.*check\.url`),
	})
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		Steps:                    steps,
	})
}

func captureID(id *string) resource.TestCheckFunc {
	return func(s *terraform.State) error {
		rs, ok := s.RootModule().Resources[addr]
		if !ok {
			return fmt.Errorf("%s not in state", addr)
		}
		*id = rs.Primary.ID
		return nil
	}
}

// checkDestroyed: every monitor Terraform managed answers 410 after destroy.
func checkDestroyed(s *terraform.State) error {
	c, err := client.New(client.Options{Endpoint: envEndpoint(), Token: envToken()})
	if err != nil {
		return err
	}
	for _, rs := range s.RootModule().Resources {
		if rs.Type != "meshuptime_monitor" {
			continue
		}
		_, err := c.GetMonitor(context.Background(), rs.Primary.ID)
		if client.StatusOf(err) != 410 {
			return fmt.Errorf("monitor %s after destroy: want 410 Gone, got %v", rs.Primary.ID, err)
		}
	}
	return nil
}

// An edit that lands between plan and apply makes the apply fail with 412 instead of
// overwriting it. Planning without a refresh stands in for the race: the saved plan carries the
// old revision, and the update's If-Match names it.
func TestAccMonitor_changedBetweenPlanAndApply(t *testing.T) {
	var id string
	config := func(name string) string {
		return fmt.Sprintf(`
resource "meshuptime_monitor" "test" {
  name             = %q
  interval_seconds = 60
  timeout_ms       = 1000
  tcp = {
    host = "example.com"
    port = 80
  }
}`, name)
	}
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		AdditionalCLIOptions:     &resource.AdditionalCLIOptions{Plan: resource.PlanOptions{NoRefresh: true}},
		CheckDestroy:             checkDestroyed,
		Steps: []resource.TestStep{
			{Config: config("acc-race"), Check: captureID(&id)},
			{
				PreConfig: func() {
					_, err := testClient(t).UpdateMonitor(context.Background(), id, "", client.NewIdempotencyKey(), client.MonitorWrite{
						Name: "edited-concurrently", IntervalSeconds: 60, TimeoutMS: 1000, Enabled: true,
						Check:  client.Check{TCP: &client.TCPCheck{Host: "example.com", Port: 80}},
						Policy: &client.Policy{AllEligible: &client.AllEligiblePolicy{}},
						Health: client.DefaultHealth(), // what the provider sends when health is left out
					})
					if err != nil {
						t.Fatal(err)
					}
				},
				Config:      config("acc-race-renamed"),
				ExpectError: regexp.MustCompile(`(?s)Monitor changed outside this run.*412`),
			},
			{
				// The concurrent edit survived: the failed apply wrote nothing. Refreshing also
				// brings the revision up to date, so the (unrefreshed) post-test destroy's
				// If-Match is current; with a stale one the provider refuses to delete.
				RefreshState:       true,
				ExpectNonEmptyPlan: true,
				Check:              resource.TestCheckResourceAttr(addr, "name", "edited-concurrently"),
			},
		},
	})
}

// Names are limited in characters, not bytes: 200 two-byte characters are accepted.
func TestAccMonitor_unicodeName(t *testing.T) {
	name := strings.Repeat("é", 200)
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		CheckDestroy:             checkDestroyed,
		Steps: []resource.TestStep{{
			Config: fmt.Sprintf(`
resource "meshuptime_monitor" "test" {
  name             = %q
  interval_seconds = 60
  timeout_ms       = 1000
  heartbeat = { grace_seconds = 0 }
}`, name),
			ConfigStateChecks: []statecheck.StateCheck{expect(at("name"), knownvalue.StringExact(name))},
		}},
	})
}
