package gateway

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	schedulerv1 "agentenv/services/api/proto"

	"google.golang.org/grpc"
)

func TestTemplateLaunchCarriesTheTemplatesBackend(t *testing.T) {
	var lookups atomic.Int32
	node := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/templates/tmpl-ct":
			lookups.Add(1)
			if r.Header.Get(headerAPIKey) != testAPIKey {
				t.Errorf("lookup without the caller's credentials")
			}
			_, _ = w.Write([]byte(`{"templateID":"tmpl-ct","backend":"container"}`))
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/templates/"):
			http.NotFound(w, r)
		case r.Method == http.MethodPost && r.URL.Path == "/sandboxes":
			w.WriteHeader(http.StatusCreated)
			_, _ = w.Write([]byte(`{"sandboxID":"sbx"}`))
		default:
			t.Errorf("unexpected node request %s %s", r.Method, r.URL.Path)
		}
	}))
	defer node.Close()

	var mu sync.Mutex
	var launched []*schedulerv1.NewSandboxHint
	server := newTestServer(t, stubSchedulerClient{
		scheduleFunc: func(_ context.Context, req *schedulerv1.ScheduleRequest, _ ...grpc.CallOption) (*schedulerv1.ScheduleResponse, error) {
			if hint := req.GetHint().GetNewSandbox(); hint != nil {
				mu.Lock()
				launched = append(launched, hint)
				mu.Unlock()
			}
			return &schedulerv1.ScheduleResponse{Node: &schedulerv1.Node{NodeId: "node-1", Endpoint: node.URL}}, nil
		},
		recordAssignmentFunc: func(context.Context, *schedulerv1.RecordAssignmentRequest, ...grpc.CallOption) (*schedulerv1.RecordAssignmentResponse, error) {
			return &schedulerv1.RecordAssignmentResponse{}, nil
		},
	}, time.Second, 1<<20)
	gateway := httptest.NewServer(authenticatedTestHandler(server))
	defer gateway.Close()

	launch := func(body string) {
		t.Helper()
		resp, err := http.Post(gateway.URL+"/sandboxes", "application/json", strings.NewReader(body))
		if err != nil {
			t.Fatalf("launch: %v", err)
		}
		resp.Body.Close()
		if resp.StatusCode != http.StatusCreated {
			t.Fatalf("launch answered %d", resp.StatusCode)
		}
	}
	launch(`{"templateID":"tmpl-ct"}`)
	launch(`{"templateID":"tmpl-ct","metadata":{"a":"b"}}`)
	launch(`{"templateID":"unknown"}`)
	launch(`{"templateID":"tmpl-ct","backend":"ignored-by-the-node-api"}`)

	mu.Lock()
	defer mu.Unlock()
	if len(launched) != 4 {
		t.Fatalf("got %d launch hints, want 4", len(launched))
	}
	for i, want := range []string{"container", "container", "", "container"} {
		if got := launched[i].GetBackend(); got != want {
			t.Errorf("launch %d: backend %q, want %q", i, got, want)
		}
	}
	if launched[0].GetTemplateId() != "tmpl-ct" {
		t.Errorf("template id %q", launched[0].GetTemplateId())
	}
	if got := lookups.Load(); got != 1 {
		t.Errorf("looked tmpl-ct up %d times, want once (cached)", got)
	}
}

func TestTemplateBackendCacheExpires(t *testing.T) {
	cache := newTemplateBackendCache()
	now := time.Unix(1000, 0)
	cache.now = func() time.Time { return now }
	cache.put("t", "container")
	if backend, ok := cache.get("t"); !ok || backend != "container" {
		t.Fatalf("got %q %v", backend, ok)
	}
	now = now.Add(templateBackendTTL + time.Second)
	if _, ok := cache.get("t"); ok {
		t.Fatal("an expired entry was returned")
	}
}
