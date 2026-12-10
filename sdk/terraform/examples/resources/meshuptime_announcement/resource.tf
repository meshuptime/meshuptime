resource "meshuptime_announcement" "upgrade" {
  title     = "Database upgrade"
  body      = "Maintenance has been scheduled for the API."
  severity  = "info"
  pages     = [meshuptime_status_page.service.id]
  published = true
}
