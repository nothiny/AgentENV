package scheduler

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"agentenv/services/shared/config"
	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
)

func TestDiscoveryCancellationStopsWatchWaitingForHeaders(t *testing.T) {
	watchStarted := make(chan struct{}, 3)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("watch") == "true" {
			select {
			case watchStarted <- struct{}{}:
			default:
			}
			<-r.Context().Done()
			return
		}
		w.Header().Set("Content-Type", "application/json")
		if strings.HasSuffix(r.URL.Path, "/pods") {
			_ = json.NewEncoder(w).Encode(&corev1.PodList{
				TypeMeta: metav1.TypeMeta{APIVersion: "v1", Kind: "PodList"},
				ListMeta: metav1.ListMeta{ResourceVersion: "1"},
			})
			return
		}
		_ = json.NewEncoder(w).Encode(&discoveryv1.EndpointSliceList{
			TypeMeta: metav1.TypeMeta{APIVersion: "discovery.k8s.io/v1", Kind: "EndpointSliceList"},
			ListMeta: metav1.ListMeta{ResourceVersion: "1"},
			Items:    []discoveryv1.EndpointSlice{*discoveryReadyFixture()},
		})
	}))
	defer server.Close()
	defer server.CloseClientConnections()
	client, err := kubernetes.NewForConfig(&rest.Config{Host: server.URL})
	if err != nil {
		t.Fatal(err)
	}
	ready := make(chan struct{})
	d, err := newKubernetesDiscoveryWithClient(nil, config.SchedulerDiscoveryKubernetesConfig{
		Namespace: "default", ServiceName: "agentenv-nodes", Port: 8000,
		IgnorePodSelector: "test=ignore", NoSchedulePodSelector: "test=drain",
	}, NewAtomicNodeRegistry(nil, time.Minute), client, ready)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- d.Run(ctx) }()
	select {
	case <-ready:
	case <-time.After(3 * time.Second):
		t.Fatal("initial sync failed")
	}
	for i := 0; i < 3; i++ {
		select {
		case <-watchStarted:
		case <-time.After(time.Second):
			t.Fatal("watch did not start")
		}
	}
	cancel()
	select {
	case <-done:
		if !d.endpointSliceInformer.IsStopped() || !d.ignorePodInformer.IsStopped() || !d.noSchedulePodInformer.IsStopped() {
			t.Fatal("informer still running")
		}
	case <-time.After(2 * time.Second):
		server.CloseClientConnections()
		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("discovery still stuck after connection close")
		}
		t.Fatal("discovery cancellation did not cancel the in-flight watch")
	}
}

func TestDiscoveryCancellationCancelsInitialListRequest(t *testing.T) {
	started := make(chan struct{}, 1)
	finished := make(chan struct{}, 1)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case started <- struct{}{}:
		default:
		}
		<-r.Context().Done()
		select {
		case finished <- struct{}{}:
		default:
		}
	}))
	defer server.Close()
	defer server.CloseClientConnections()
	client, err := kubernetes.NewForConfig(&rest.Config{Host: server.URL})
	if err != nil {
		t.Fatal(err)
	}
	d, err := newKubernetesDiscoveryWithClient(nil, config.SchedulerDiscoveryKubernetesConfig{
		Namespace: "default", ServiceName: "agentenv-nodes", Port: 8000,
	}, NewAtomicNodeRegistry(nil, time.Minute), client, nil)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- d.Run(ctx) }()
	select {
	case <-started:
	case <-time.After(time.Second):
		t.Fatal("LIST did not start")
	}
	cancel()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("discovery did not stop")
	}
	select {
	case <-finished:
	case <-time.After(time.Second):
		t.Fatal("LIST request survived discovery cancellation")
	}
	if !d.endpointSliceInformer.IsStopped() {
		t.Fatal("informer still running")
	}
}
