data "meshuptime_mesh" "this" {}

output "unhealthy_peers" {
  value = [for p in data.meshuptime_mesh.this.peers : p.name if !contains(["self", "alive"], p.liveness)]
}
