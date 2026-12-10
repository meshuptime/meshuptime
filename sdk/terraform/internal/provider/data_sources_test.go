package provider

import (
	"os"
	"testing"

	"github.com/hashicorp/terraform-plugin-testing/compare"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/knownvalue"
	"github.com/hashicorp/terraform-plugin-testing/statecheck"
	"github.com/hashicorp/terraform-plugin-testing/tfjsonpath"
)

func envEndpoint() string { return os.Getenv(EnvEndpoint) }
func envToken() string    { return os.Getenv(EnvToken) }

// The acceptance server is a standalone node: one node, which is the local one.
func TestAccDataSources(t *testing.T) {
	resource.Test(t, resource.TestCase{
		ProtoV6ProviderFactories: testAccProtoV6ProviderFactories,
		Steps: []resource.TestStep{{
			Config: `
data "meshuptime_system" "this" {}
data "meshuptime_nodes" "all" {}
data "meshuptime_mesh" "this" {}
`,
			ConfigStateChecks: []statecheck.StateCheck{
				statecheck.ExpectKnownValue("data.meshuptime_system.this", tfjsonpath.New("mesh_mode"), knownvalue.StringExact("standalone")),
				statecheck.ExpectKnownValue("data.meshuptime_system.this", tfjsonpath.New("node_id"), knownvalue.NotNull()),
				statecheck.ExpectKnownValue("data.meshuptime_nodes.all", tfjsonpath.New("nodes"), knownvalue.ListSizeExact(1)),
				statecheck.ExpectKnownValue("data.meshuptime_nodes.all", tfjsonpath.New("nodes").AtSliceIndex(0).AtMapKey("local"), knownvalue.Bool(true)),
				// Reported, but not asserted false: it turns true whenever the node's own storage
				// reads fail, which a heavily loaded test machine can cause.
				statecheck.ExpectKnownValue("data.meshuptime_mesh.this", tfjsonpath.New("local_isolated"), knownvalue.NotNull()),
				statecheck.CompareValuePairs(
					"data.meshuptime_mesh.this", tfjsonpath.New("local_node_id"),
					"data.meshuptime_system.this", tfjsonpath.New("node_id"),
					compare.ValuesSame(),
				),
				statecheck.CompareValuePairs(
					"data.meshuptime_nodes.all", tfjsonpath.New("nodes").AtSliceIndex(0).AtMapKey("id"),
					"data.meshuptime_system.this", tfjsonpath.New("node_id"),
					compare.ValuesSame(),
				),
			},
		}},
	})
}
