package scheduler

import (
	"context"
	"errors"
	"testing"
	"time"

	"agentenv/services/shared/config"

	"go.uber.org/zap"
	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/watch"
	"k8s.io/client-go/tools/cache"
)

func TestDiscoveryRunStopsInformersAfterSyncFailure(t *testing.T) {
	newInformer := func(object runtime.Object) cache.SharedIndexInformer {
		return cache.NewSharedIndexInformer(&cache.ListWatch{
			ListFunc: func(metav1.ListOptions) (runtime.Object, error) {
				return nil, errors.New("injected API outage")
			},
			WatchFunc: func(metav1.ListOptions) (watch.Interface, error) {
				return watch.NewEmptyWatch(), nil
			},
		}, object, 0, cache.Indexers{})
	}
	d := &KubernetesDiscovery{
		config:                config.SchedulerDiscoveryKubernetesConfig{MaxStaleness: time.Second},
		logger:                zap.NewNop(),
		registry:              NewAtomicNodeRegistry(nil, time.Minute),
		endpointSliceInformer: newInformer(&discoveryv1.EndpointSlice{}),
		ignorePodInformer:     newInformer(&corev1.Pod{}),
		noSchedulePodInformer: newInformer(&corev1.Pod{}),
	}
	root, cancel := context.WithCancel(context.Background())
	defer cancel()
	err := d.Run(root)
	if err == nil {
		t.Fatal("expected initial sync failure")
	}
	if root.Err() != nil {
		t.Fatal("attempt canceled parent context")
	}
	for name, informer := range map[string]cache.SharedIndexInformer{
		"endpointslices":   d.endpointSliceInformer,
		"ignore_pods":      d.ignorePodInformer,
		"no_schedule_pods": d.noSchedulePodInformer,
	} {
		if !informer.IsStopped() {
			t.Errorf("Run returned but %s informer is still running", name)
		}
	}
}
