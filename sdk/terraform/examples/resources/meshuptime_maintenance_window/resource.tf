resource "meshuptime_maintenance_window" "database" {
  title     = "Database upgrade"
  monitors  = [meshuptime_monitor.api.id]
  starts_at = var.maintenance_start
  ends_at   = var.maintenance_end
  message   = "The API may briefly be unavailable."
}
