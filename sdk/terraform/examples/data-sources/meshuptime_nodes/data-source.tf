data "meshuptime_nodes" "all" {}

# Regions that have at least one node, e.g. for a monitor's regions policy.
output "regions" {
  value = distinct([for n in data.meshuptime_nodes.all.nodes : n.region])
}
