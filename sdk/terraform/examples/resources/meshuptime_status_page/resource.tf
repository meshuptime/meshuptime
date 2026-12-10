resource "meshuptime_status_page" "service" {
  slug    = "services"
  title   = "Service status"
  public  = true
  domains = ["status.example.org"]
  sections = [{
    name       = "Services"
    components = [{ name = "API", monitor_id = meshuptime_monitor.api.id }]
  }]
}
