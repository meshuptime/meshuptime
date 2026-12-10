package provider

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strconv"
	"sync/atomic"
	"testing"
	"time"

	"github.com/meshuptime/meshuptime/sdk/terraform/internal/client"
)

const getMonitorJSON = `{"id":"m1","name":"x","check":{"type":"tcp","host":"h","port":1},"interval_seconds":10,
"timeout_ms":100,"enabled":true,"policy":{"mode":"all_eligible"},"status":"active","read_only":false,
"revision":{"id":"r1","clock":1,"kind":"create","created_at":"t","author_node_id":"n"},"conflicts":[],"created_at":"t"}`

func fakeNode(t *testing.T, statuses ...int) (*monitorResource, *atomic.Int32) {
	t.Helper()
	var calls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n := int(calls.Add(1)) - 1
		status := statuses[min(n, len(statuses)-1)]
		if status == http.StatusOK {
			w.Header().Set("Content-Type", "application/json")
			_, _ = io.WriteString(w, getMonitorJSON)
			return
		}
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(status)
		_, _ = io.WriteString(w, `{"type":"urn:meshuptime:problem:x","title":"x","status":`+strconv.Itoa(status)+`,"code":"x"}`)
	}))
	t.Cleanup(srv.Close)
	c, err := client.New(client.Options{Endpoint: srv.URL, Token: "t"})
	if err != nil {
		t.Fatal(err)
	}
	return &monitorResource{client: c}, &calls
}

func shortWait(t *testing.T, wait time.Duration) {
	t.Helper()
	oldWait, oldPoll := notFoundWait, notFoundPoll
	notFoundWait, notFoundPoll = wait, 10*time.Millisecond
	t.Cleanup(func() { notFoundWait, notFoundPoll = oldWait, oldPoll })
}

// A node that has not received the monitor yet answers 404 for a while, then 200.
func TestGetWaitsOutReplicationLag(t *testing.T) {
	shortWait(t, 5*time.Second)
	r, calls := fakeNode(t, 404, 404, 200)
	mon, err := r.get(context.Background(), "m1")
	if err != nil || mon.Revision.ID != "r1" {
		t.Fatalf("mon %+v err %v", mon, err)
	}
	if calls.Load() != 3 {
		t.Errorf("%d reads, want 3", calls.Load())
	}
}

// A persistent 404 gives up after the wait.
func TestGetGivesUpAfterTheWait(t *testing.T) {
	shortWait(t, 50*time.Millisecond)
	r, calls := fakeNode(t, 404)
	_, err := r.get(context.Background(), "m1")
	if client.StatusOf(err) != http.StatusNotFound {
		t.Fatalf("err %v", err)
	}
	if calls.Load() < 2 {
		t.Errorf("%d reads, want a few", calls.Load())
	}
}

// 410 (deleted) is final: no waiting.
func TestGetDoesNotWaitOnGone(t *testing.T) {
	shortWait(t, 5*time.Second)
	r, calls := fakeNode(t, 410)
	_, err := r.get(context.Background(), "m1")
	if client.StatusOf(err) != http.StatusGone || calls.Load() != 1 {
		t.Fatalf("err %v after %d reads", err, calls.Load())
	}
}
