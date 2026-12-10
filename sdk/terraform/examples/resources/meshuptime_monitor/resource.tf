# An HTTPS health check with an authenticated request (headers are sensitive).
resource "meshuptime_monitor" "api" {
  name             = "api health"
  interval_seconds = 60
  timeout_ms       = 5000

  http = {
    url             = "https://api.example.com/healthz"
    expected_status = [200]
    headers         = { Authorization = "Bearer ${var.probe_token}" }
    body_contains   = "ok"
  }

  policy = {
    mode       = "regions"
    regions    = ["eu-west", "us-east"]
    per_region = 2
  }
}

# A database port.
resource "meshuptime_monitor" "postgres" {
  name             = "postgres"
  interval_seconds = 30
  timeout_ms       = 2000

  tcp = {
    host = "db.internal.example.com"
    port = 5432
  }
}

# Certificate expiry.
resource "meshuptime_monitor" "certificate" {
  name             = "www certificate"
  interval_seconds = 3600
  timeout_ms       = 10000

  tls = {
    host               = "www.example.com"
    port               = 443
    min_days_remaining = 21
  }
}

# A nightly job that reports in; it fails when the job is more than 10 minutes late.
resource "meshuptime_monitor" "backup" {
  name             = "nightly backup"
  interval_seconds = 86400
  timeout_ms       = 60000

  heartbeat = {
    grace_seconds = 600
  }
}

variable "probe_token" {
  type      = string
  sensitive = true
}
