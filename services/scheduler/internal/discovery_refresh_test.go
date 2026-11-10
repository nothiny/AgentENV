package scheduler

import (
	"context"
	"fmt"
	"testing"
	"time"

	"agentenv/services/shared/config"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/watch"
	"k8s.io/client-go/kubernetes/fake"
	k8stesting "k8s.io/client-go/testing"
)

func TestDiscoveryRefreshRecoversDroppedWatchUpdates(t *testing.T) {
	client := fake.NewSimpleClientset(discoveryReadyFixture())
	client.PrependWatchReactor("*", func(k8stesting.Action) (bool, watch.Interface, error) {
		return true, watch.NewRaceFreeFake(), nil
	})
	cfg := config.SchedulerDiscoveryKubernetesConfig{
		Namespace: "default", ServiceName: "agentenv-nodes", Port: 8000, MaxStaleness: 3 * time.Second,
	}
	h := NewDiscoveryHealth(cfg.MaxStaleness)
	registry := NewAtomicNodeRegistry(nil, time.Minute)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	ready := make(chan struct{})
	first, err := newKubernetesDiscoveryWithClient(nil, cfg, registry, client, ready)
	if err != nil {
		t.Fatal(err)
	}
	first.health = h
	done := make(chan error, 1)
	go func() { done <- first.Run(ctx) }()
	select {
	case <-ready:
	case <-time.After(3 * time.Second):
		t.Fatal("first refresh did not sync")
	}
	slice := discoveryReadyFixture()
	slice.Endpoints[0].TargetRef.Name = "node-b"
	if _, err := client.DiscoveryV1().EndpointSlices("default").Update(ctx, slice, metav1.UpdateOptions{}); err != nil {
		t.Fatal(err)
	}
	if got := registry.Snapshot(false); len(got) != 1 || got[0].ID != "node-a" {
		t.Fatalf("fixture must leave the old watch stale: %+v", got)
	}
	select {
	case err := <-done:
		if err != nil || !first.endpointSliceInformer.IsStopped() {
			t.Fatalf("refresh did not join the old informer: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("refresh did not end its bounded attempt")
	}
	ready = make(chan struct{})
	second, err := newKubernetesDiscoveryWithClient(nil, cfg, registry, client, ready)
	if err != nil {
		t.Fatal(err)
	}
	second.health = h
	go func() { done <- second.Run(ctx) }()
	select {
	case <-ready:
	case <-time.After(3 * time.Second):
		t.Fatal("replacement refresh did not sync")
	}
	if got := registry.Snapshot(false); len(got) != 1 || got[0].ID != "node-b" || !h.Ready() {
		t.Fatalf("full refresh did not recover node-b: %+v ready=%v", got, h.Ready())
	}
	cancel()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		t.Fatal("replacement informer did not stop")
	}
}

func TestDiscoveryRefreshRequiresEveryEnabledCache(t *testing.T) {
	for _, failedSelector := range []string{"test=ignore", "test=drain"} {
		t.Run(failedSelector, func(t *testing.T) {
			client := fake.NewSimpleClientset(discoveryReadyFixture())
			client.PrependReactor("list", "pods", func(action k8stesting.Action) (bool, runtime.Object, error) {
				if action.(k8stesting.ListAction).GetListRestrictions().Labels.String() == failedSelector {
					return true, nil, fmt.Errorf("injected Pod API failure")
				}
				return false, nil, nil
			})
			cfg := config.SchedulerDiscoveryKubernetesConfig{
				Namespace: "default", ServiceName: "agentenv-nodes", Port: 8000,
				IgnorePodSelector: "test=ignore", NoSchedulePodSelector: "test=drain", MaxStaleness: time.Second,
			}
			h := NewDiscoveryHealth(cfg.MaxStaleness)
			d, err := newKubernetesDiscoveryWithClient(nil, cfg, NewAtomicNodeRegistry(nil, time.Minute), client, nil)
			if err != nil {
				t.Fatal(err)
			}
			d.health = h
			ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			if err := d.Run(ctx); err == nil {
				t.Fatal("partial cache sync succeeded")
			}
			if live, ready, _ := h.status(); !live || ready {
				t.Fatalf("API failure should be live but unready: live=%v ready=%v", live, ready)
			}
			if !d.endpointSliceInformer.IsStopped() || !d.ignorePodInformer.IsStopped() || !d.noSchedulePodInformer.IsStopped() {
				t.Fatal("failed attempt left informers running")
			}
		})
	}
}

func TestDiscoveryRefreshAcceptsEmptyQuietCluster(t *testing.T) {
	cfg := config.SchedulerDiscoveryKubernetesConfig{
		Namespace: "default", ServiceName: "agentenv-nodes", Port: 8000,
		IgnorePodSelector: "test=ignore", NoSchedulePodSelector: "test=drain", MaxStaleness: time.Second,
	}
	h := NewDiscoveryHealth(cfg.MaxStaleness)
	client := fake.NewSimpleClientset()
	for i := 0; i < 3; i++ {
		d, err := newKubernetesDiscoveryWithClient(nil, cfg, NewAtomicNodeRegistry(nil, time.Minute), client, nil)
		if err != nil {
			t.Fatal(err)
		}
		d.health = h
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		err = d.Run(ctx)
		cancel()
		if err != nil || !h.Ready() {
			t.Fatalf("quiet empty cluster refresh %d: err=%v ready=%v", i, err, h.Ready())
		}
	}
}
