package main

import (
	"context"
	"flag"
	"log"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/provider"
)

// Generate the documentation in docs/ from the schema, examples/ and templates/.
//go:generate go tool tfplugindocs generate --provider-name meshuptime

// version is set at release time (-ldflags "-X main.version=...").
var version = "dev"

// Address is the provider's source address. meshuptime publishes to no public registry yet:
// local installs use dev_overrides or a filesystem mirror keyed by this address (see README).
const Address = "registry.terraform.io/meshuptime/meshuptime"

func main() {
	var debug bool
	flag.BoolVar(&debug, "debug", false, "run with support for debuggers such as delve")
	flag.Parse()

	err := providerserver.Serve(context.Background(), provider.New(version), providerserver.ServeOpts{
		Address: Address,
		Debug:   debug,
	})
	if err != nil {
		log.Fatal(err.Error())
	}
}
