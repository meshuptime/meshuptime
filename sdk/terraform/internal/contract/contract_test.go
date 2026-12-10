package contract

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
)

func loadDoc(t *testing.T) []byte {
	t.Helper()
	path := os.Getenv("MESHUPTIME_OPENAPI")
	if path == "" {
		path = "../../../../openapi/openapi.json"
		raw, err := os.ReadFile(path)
		if err == nil {
			return raw
		}
		if !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("reading the API document %s: %v", path, err)
		}
		// Standalone release exports carry a snapshot; it is not kept in the monorepo.
		path = "../../api/openapi.json"
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("reading the API document %s: %v", path, err)
	}
	return raw
}

func TestContract(t *testing.T) {
	for _, problem := range Check(loadDoc(t)) {
		t.Error(problem)
	}
}

// The checker itself must notice drift: add a field to MonitorWrite, drop a response field,
// and change an enum and a limit in a copy of the document.
func TestContractDetectsDrift(t *testing.T) {
	var d map[string]any
	if err := json.Unmarshal(loadDoc(t), &d); err != nil {
		t.Fatal(err)
	}
	schemas := d["components"].(map[string]any)["schemas"].(map[string]any)
	write := schemas["MonitorWrite"].(map[string]any)["properties"].(map[string]any)
	write["labels"] = map[string]any{"type": "object"}
	resp := schemas["MonitorResponse"].(map[string]any)["properties"].(map[string]any)
	delete(resp, "conflicts")
	schemas["HttpMethodDto"].(map[string]any)["enum"] = []any{"get", "head", "post", "put"}
	write["interval_seconds"].(map[string]any)["minimum"] = 5.0
	mutated, _ := json.Marshal(d)

	problems := strings.Join(Check(mutated), "\n")
	for _, want := range []string{
		`MonitorWrite: the API has fields the client does not send: [labels]`,
		`MonitorResponse: the client reads fields the API no longer has: [conflicts]`,
		`HttpMethodDto`,
		`interval_seconds minimum`,
	} {
		if !strings.Contains(problems, want) {
			t.Errorf("drift not detected: want %q in:\n%s", want, problems)
		}
	}
}
