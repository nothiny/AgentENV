package scheduler

import (
	"context"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	discoveryv1 "k8s.io/api/discovery/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/rest"
)

func TestDiscoveryClientReplacesPoisonedHTTP2Connection(t *testing.T) {
	type connectionKey struct{}
	var connections atomic.Int64
	var poison atomic.Bool
	var http2Requests atomic.Int64
	server := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.ProtoMajor == 2 {
			http2Requests.Add(1)
		}
		if poison.Load() && r.Context().Value(connectionKey{}).(int64) == 1 {
			// HTTP/2 PINGs remain functional while requests on this old
			// connection cannot return. Per-request cancellation leaves the
			// connection pool available for accidental reuse.
			<-r.Context().Done()
			return
		}
		slice := discoveryReadyFixture()
		if poison.Load() {
			slice.Endpoints[0].TargetRef.Name = "node-b"
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(&discoveryv1.EndpointSliceList{
			TypeMeta: metav1.TypeMeta{Kind: "EndpointSliceList", APIVersion: "discovery.k8s.io/v1"},
			Items:    []discoveryv1.EndpointSlice{*slice},
		})
	}))
	server.EnableHTTP2 = true
	server.Config.ConnContext = func(ctx context.Context, _ net.Conn) context.Context {
		return context.WithValue(ctx, connectionKey{}, connections.Add(1))
	}
	server.StartTLS()
	defer server.Close()
	defer server.CloseClientConnections()
	cfg := &rest.Config{Host: server.URL, TLSClientConfig: rest.TLSClientConfig{Insecure: true}}
	first, closeFirst, err := newKubernetesDiscoveryClient(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer closeFirst()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if _, err := first.DiscoveryV1().EndpointSlices("default").List(ctx, metav1.ListOptions{}); err != nil {
		t.Fatal(err)
	}
	poison.Store(true)
	stuckCtx, cancelStuck := context.WithTimeout(ctx, 100*time.Millisecond)
	defer cancelStuck()
	if _, err := first.DiscoveryV1().EndpointSlices("default").List(stuckCtx, metav1.ListOptions{}); err == nil {
		t.Fatal("old connection did not reproduce the stalled request")
	}
	second, closeSecond, err := newKubernetesDiscoveryClient(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer closeSecond()
	list, err := second.DiscoveryV1().EndpointSlices("default").List(ctx, metav1.ListOptions{})
	if err != nil {
		t.Fatalf("rebuilt client reused the poisoned connection: %v", err)
	}
	if len(list.Items) != 1 || list.Items[0].Endpoints[0].TargetRef.Name != "node-b" {
		t.Fatalf("rebuilt client returned stale data: %+v", list.Items)
	}
	if connections.Load() < 2 || http2Requests.Load() != 3 {
		t.Fatalf("expected independent HTTP/2 connections: connections=%d requests=%d", connections.Load(), http2Requests.Load())
	}
}
