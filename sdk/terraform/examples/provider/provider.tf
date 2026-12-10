terraform {
  required_providers {
    meshuptime = {
      source = "meshuptime/meshuptime"
    }
  }
}

# Point the provider at one node, not a load balancer: writes replicate between nodes
# asynchronously. The token can also come from MESHUPTIME_TOKEN.
provider "meshuptime" {
  endpoint = "https://node-1.example.net"
  token    = var.meshuptime_token
}

variable "meshuptime_token" {
  type      = string
  sensitive = true
}
