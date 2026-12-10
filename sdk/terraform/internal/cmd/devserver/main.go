// Command devserver runs the acceptance tests' throwaway meshuptime until interrupted, for
// trying the provider by hand (`make dev-server`). It prints the environment to export.
package main

import (
	"fmt"
	"os"
	"os/signal"
	"syscall"

	"github.com/meshuptime/meshuptime/sdk/terraform/internal/acctest"
)

func main() {
	s, err := acctest.Start()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Printf("export %s=%s\nexport %s=%s\n# running; Ctrl-C stops it and deletes its data\n",
		acctest.EnvEndpoint, s.Endpoint, acctest.EnvToken, s.Token)
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, os.Interrupt, syscall.SIGTERM)
	<-sig
	s.Stop()
}
