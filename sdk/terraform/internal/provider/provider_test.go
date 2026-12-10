package provider

import (
	"context"
	"fmt"
	"os"
	"os/signal"
	"syscall"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/acctest"
	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

// TestMain starts a throwaway meshuptime for acceptance runs (TF_ACC set), unless
// MESHUPTIME_ENDPOINT and MESHUPTIME_TOKEN already name a server. See internal/acctest.
func TestMain(m *testing.M) {
	if os.Getenv("TF_ACC") == "" {
		os.Exit(m.Run())
	}
	stop, err := acctest.Setup()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	// Ctrl-C or a CI cancel: stop the server before going. (A -timeout panic or SIGKILL
	// skips this; the next run's acctest.Start reaps what they leave behind.)
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, os.Interrupt, syscall.SIGTERM)
	go func() {
		<-sig
		stop()
		os.Exit(130)
	}()
	code := m.Run()
	signal.Stop(sig)
	stop()
	os.Exit(code)
}

var testAccProtoV6ProviderFactories = map[string]func() (tfprotov6.ProviderServer, error){
	"meshuptime": providerserver.NewProtocol6WithError(New("test")()),
}

// testClient talks to the acceptance server directly, to change things behind Terraform's back.
func testClient(t *testing.T) *client.Client {
	t.Helper()
	c, err := client.New(client.Options{Endpoint: os.Getenv(EnvEndpoint), Token: os.Getenv(EnvToken)})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func TestProviderSchemasAreValid(t *testing.T) {
	server, err := providerserver.NewProtocol6WithError(New("test")())()
	if err != nil {
		t.Fatal(err)
	}
	resp, err := server.GetProviderSchema(context.Background(), &tfprotov6.GetProviderSchemaRequest{})
	if err != nil {
		t.Fatal(err)
	}
	for _, d := range resp.Diagnostics {
		t.Errorf("%s: %s: %s", d.Severity, d.Summary, d.Detail)
	}
	for _, name := range []string{"meshuptime_monitor", "meshuptime_notification_channel", "meshuptime_maintenance_window", "meshuptime_status_page", "meshuptime_announcement"} {
		if resp.ResourceSchemas[name] == nil {
			t.Errorf("no resource %s", name)
		}
	}
	for _, name := range []string{"meshuptime_system", "meshuptime_nodes", "meshuptime_mesh"} {
		if resp.DataSourceSchemas[name] == nil {
			t.Errorf("no data source %s", name)
		}
	}
}
