data "meshuptime_system" "this" {}

output "meshuptime_version" {
  value = data.meshuptime_system.this.app_version
}
