resource "meshuptime_notification_channel" "ops" {
  name   = "Operations"
  events = ["opened", "resolved", "maintenance"]
  target = {
    type    = "slack"
    url_ref = "ops-slack" # node-local secret name
  }
}
