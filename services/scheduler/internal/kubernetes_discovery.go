package scheduler

import (
	"context"
	"fmt"
	"net"
	"net/netip"
	"strconv"
	"strings"
	"sync"
	"time"

	"agentenv/services/shared/config"

	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/labels"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/watch"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/cache"

	"go.uber.org/zap"
)

const kubernetesDiscoveryCacheSyncTimeout = 30 * time.Second

type KubernetesDiscovery struct {
	ready                 chan<- struct{}
	requestContext        context.Context
	health                *DiscoveryHealth
	closeClient           func()
	logger                *zap.Logger
	config                config.SchedulerDiscoveryKubernetesConfig
	registry              *AtomicNodeRegistry
	endpointSliceInformer cache.SharedIndexInformer
	ignorePodInformer     cache.SharedIndexInformer
	noSchedulePodInformer cache.SharedIndexInformer
}

// NewKubernetesDiscovery builds discovery. When ready is non-nil, it is
// closed once the initial informer cache sync completes (the first time the
// registry actually reflects the cluster); leader election waits on it so an
// early acquisition cannot capture an empty registry (#341 review).
// Discovery owns the close: pass nil whenever startup does not wait, or the
// post-sync close panics as "close of closed channel" (#341 review,
// guozy18).
func NewKubernetesDiscovery(
	logger *zap.Logger,
	cfg config.SchedulerDiscoveryKubernetesConfig,
	registry *AtomicNodeRegistry,
	ready chan<- struct{},
	health *DiscoveryHealth,
) (*KubernetesDiscovery, error) {
	restConfig, err := rest.InClusterConfig()
	if err != nil {
		return nil, fmt.Errorf("load in-cluster kubernetes config: %w", err)
	}
	clientset, closeClient, err := newKubernetesDiscoveryClient(restConfig)
	if err != nil {
		return nil, fmt.Errorf("build kubernetes client: %w", err)
	}
	discovery, err := newKubernetesDiscoveryWithClient(logger, cfg, registry, clientset, ready)
	if err != nil {
		closeClient()
		return nil, err
	}
	discovery.health = health
	discovery.closeClient = closeClient
	return discovery, nil
}

// newKubernetesDiscoveryWithClient is the test seam: same wiring, but with
// the clientset injected instead of built from in-cluster config.
func newKubernetesDiscoveryWithClient(
	logger *zap.Logger,
	cfg config.SchedulerDiscoveryKubernetesConfig,
	registry *AtomicNodeRegistry,
	clientset kubernetes.Interface,
	ready chan<- struct{},
) (*KubernetesDiscovery, error) {
	if logger == nil {
		logger = zap.NewNop()
	}
	if registry == nil {
		return nil, fmt.Errorf("registry is required")
	}

	if err := validateOptionalPodSelector(cfg.IgnorePodSelector, "ignore_pod_selector"); err != nil {
		return nil, err
	}
	if err := validateOptionalPodSelector(cfg.NoSchedulePodSelector, "no_schedule_pod_selector"); err != nil {
		return nil, err
	}

	discovery := &KubernetesDiscovery{
		ready: ready, logger: logger, config: cfg, registry: registry, requestContext: context.Background(),
	}
	selector := discoveryv1.LabelServiceName + "=" + cfg.ServiceName
	discovery.endpointSliceInformer = cache.NewSharedIndexInformer(&cache.ListWatch{
		ListFunc: func(options metav1.ListOptions) (runtime.Object, error) {
			options.LabelSelector = selector
			return clientset.DiscoveryV1().EndpointSlices(cfg.Namespace).List(discovery.requestContext, options)
		},
		WatchFunc: func(options metav1.ListOptions) (watch.Interface, error) {
			options.LabelSelector = selector
			return clientset.DiscoveryV1().EndpointSlices(cfg.Namespace).Watch(discovery.requestContext, options)
		},
	}, &discoveryv1.EndpointSlice{}, 0, cache.Indexers{cache.NamespaceIndex: cache.MetaNamespaceIndexFunc})
	if strings.TrimSpace(cfg.IgnorePodSelector) != "" {
		discovery.ignorePodInformer = discovery.newPodSelectorInformer(clientset, cfg.IgnorePodSelector)
	}
	if strings.TrimSpace(cfg.NoSchedulePodSelector) != "" {
		discovery.noSchedulePodInformer = discovery.newPodSelectorInformer(clientset, cfg.NoSchedulePodSelector)
	}

	addSyncEventHandler(discovery.endpointSliceInformer, discovery.syncFromStore)
	addSyncEventHandler(discovery.ignorePodInformer, discovery.syncFromStore)
	addSyncEventHandler(discovery.noSchedulePodInformer, discovery.syncFromStore)

	return discovery, nil
}

func validateOptionalPodSelector(raw string, field string) error {
	selector := strings.TrimSpace(raw)
	if selector == "" {
		return nil
	}
	if _, err := labels.Parse(selector); err != nil {
		return fmt.Errorf("scheduler.discovery.kubernetes.%s is invalid: %w", field, err)
	}
	return nil
}

func (d *KubernetesDiscovery) newPodSelectorInformer(clientset kubernetes.Interface, selector string) cache.SharedIndexInformer {
	return cache.NewSharedIndexInformer(&cache.ListWatch{
		ListFunc: func(options metav1.ListOptions) (runtime.Object, error) {
			options.LabelSelector = selector
			return clientset.CoreV1().Pods(d.config.Namespace).List(d.requestContext, options)
		},
		WatchFunc: func(options metav1.ListOptions) (watch.Interface, error) {
			options.LabelSelector = selector
			return clientset.CoreV1().Pods(d.config.Namespace).Watch(d.requestContext, options)
		},
	}, &corev1.Pod{}, 0, cache.Indexers{cache.NamespaceIndex: cache.MetaNamespaceIndexFunc})
}

func addSyncEventHandler(informer cache.SharedIndexInformer, sync func()) {
	if informer == nil {
		return
	}
	informer.AddEventHandler(cache.ResourceEventHandlerFuncs{
		AddFunc: func(_ interface{}) {
			sync()
		},
		UpdateFunc: func(_, _ interface{}) {
			sync()
		},
		DeleteFunc: func(_ interface{}) {
			sync()
		},
	})
}

// Run owns one bounded informer attempt. A nil result requests an immediate
// full refresh with new informers and connections; errors use startup backoff.
func (d *KubernetesDiscovery) Run(ctx context.Context) error {
	started := time.Now()
	refreshInterval := max(time.Nanosecond, d.config.EffectiveMaxStaleness()/3)
	refresh := time.NewTimer(refreshInterval)
	defer refresh.Stop()
	// Stop this attempt's informers before a failed initial sync is retried.
	attemptCtx, cancelAttempt := context.WithCancel(ctx)
	ctx = attemptCtx
	d.requestContext = ctx
	var workers sync.WaitGroup
	defer func() {
		cancelAttempt()
		workers.Wait()
		if d.closeClient != nil {
			d.closeClient()
		}
		d.health.recordProgress()
	}()
	start := func(informer cache.SharedIndexInformer) {
		workers.Add(1)
		go func() {
			defer workers.Done()
			informer.Run(ctx.Done())
		}()
	}

	start(d.endpointSliceInformer)

	cacheSyncs := []cache.InformerSynced{d.endpointSliceInformer.HasSynced}
	if d.ignorePodInformer != nil {
		start(d.ignorePodInformer)
		cacheSyncs = append(cacheSyncs, d.ignorePodInformer.HasSynced)
	}
	if d.noSchedulePodInformer != nil {
		start(d.noSchedulePodInformer)
		cacheSyncs = append(cacheSyncs, d.noSchedulePodInformer.HasSynced)
	}

	syncTimeout := min(kubernetesDiscoveryCacheSyncTimeout, refreshInterval)
	syncCtx, cancelSync := context.WithTimeout(ctx, syncTimeout)
	defer cancelSync()
	if !cache.WaitForCacheSync(syncCtx.Done(), cacheSyncs...) {
		if err := ctx.Err(); err != nil {
			return err
		}
		if err := syncCtx.Err(); err != nil {
			return fmt.Errorf("kubernetes discovery cache sync timed out after %s", syncTimeout)
		}
	}
	d.syncFromStore()
	// Timestamp the start of this full read, rather than its publication: a
	// delayed registry write must not make an old snapshot appear fresh.
	d.health.recordRefresh(started)

	// Signal only after the registry reflects the cluster: closing before
	// syncFromStore lets the election gate fire with an empty registry
	// (#341 maintainer review, issue ④).
	if d.ready != nil {
		close(d.ready)
	}

	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-refresh.C:
		return nil
	}
}

func (d *KubernetesDiscovery) syncFromStore() {
	if !d.cacheSynced() {
		return
	}

	objects := d.endpointSliceInformer.GetStore().List()
	active, lingering := nodesFromEndpointSliceObjects(objects, d.config)
	active, lingering = d.filterNodesByPodLabels(active, lingering)
	d.registry.Set(active, lingering)

	d.logger.Debug("scheduler refreshed kubernetes-discovered nodes",
		zap.String("namespace", d.config.Namespace),
		zap.String("service_name", d.config.ServiceName),
		zap.Int("active_count", len(active)),
		zap.Int("lingering_count", len(lingering)),
	)
}

func (d *KubernetesDiscovery) cacheSynced() bool {
	if d.endpointSliceInformer == nil || !d.endpointSliceInformer.HasSynced() {
		return false
	}
	if d.ignorePodInformer != nil && !d.ignorePodInformer.HasSynced() {
		return false
	}
	if d.noSchedulePodInformer != nil && !d.noSchedulePodInformer.HasSynced() {
		return false
	}
	return true
}

func nodesFromEndpointSliceObjects(objects []interface{}, cfg config.SchedulerDiscoveryKubernetesConfig) ([]Node, []Node) {
	slices := make([]*discoveryv1.EndpointSlice, 0, len(objects))
	for _, object := range objects {
		slice, ok := object.(*discoveryv1.EndpointSlice)
		if !ok || slice == nil {
			continue
		}
		slices = append(slices, slice)
	}
	return nodesFromEndpointSlices(slices, cfg)
}

func nodesFromEndpointSlices(slices []*discoveryv1.EndpointSlice, cfg config.SchedulerDiscoveryKubernetesConfig) (active []Node, lingering []Node) {
	if len(slices) == 0 {
		return nil, nil
	}

	scheme := strings.TrimSpace(cfg.Scheme)
	if scheme == "" {
		scheme = "http"
	}

	activeByID := make(map[string]Node)
	lingeringByID := make(map[string]Node)
	for _, slice := range slices {
		if slice == nil {
			continue
		}
		if !hasMatchingEndpointPort(slice.Ports, cfg.Port) {
			continue
		}
		for _, endpoint := range slice.Endpoints {
			node, lingering, ok := nodeFromEndpoint(endpoint, cfg.Port, scheme)
			if !ok {
				continue
			}
			if lingering {
				lingeringByID[node.ID] = node
			} else {
				activeByID[node.ID] = node
			}
		}
	}

	active = mapsValues(activeByID)
	lingering = mapsValues(lingeringByID)
	return
}

func mapsValues(m map[string]Node) []Node {
	nodes := make([]Node, 0, len(m))
	for _, node := range m {
		nodes = append(nodes, node)
	}
	return nodes
}

func hasMatchingEndpointPort(ports []discoveryv1.EndpointPort, port int32) bool {
	for _, candidate := range ports {
		if candidate.Port != nil && *candidate.Port == port {
			return true
		}
	}
	return false
}

func (d *KubernetesDiscovery) filterNodesByPodLabels(active []Node, lingering []Node) ([]Node, []Node) {
	if d.ignorePodInformer == nil && d.noSchedulePodInformer == nil {
		return active, lingering
	}

	activeByID := nodesByID(active)
	lingeringByID := nodesByID(lingering)
	for _, node := range append(append([]Node{}, active...), lingering...) {
		if node.ID == "" {
			continue
		}

		key := d.config.Namespace + "/" + node.ID
		if objectExistsInStore(d.ignorePodInformer, key) {
			delete(activeByID, node.ID)
			delete(lingeringByID, node.ID)
			continue
		}
		if objectExistsInStore(d.noSchedulePodInformer, key) {
			delete(activeByID, node.ID)
			lingeringByID[node.ID] = node
		}
	}

	return mapsValues(activeByID), mapsValues(lingeringByID)
}

func nodesByID(nodes []Node) map[string]Node {
	byID := make(map[string]Node, len(nodes))
	for _, node := range nodes {
		byID[node.ID] = node
	}
	return byID
}

func objectExistsInStore(informer cache.SharedIndexInformer, key string) bool {
	if informer == nil {
		return false
	}
	object, exists, err := informer.GetStore().GetByKey(key)
	return err == nil && exists && object != nil
}

// nodeFromEndpoint converts an EndpointSlice endpoint into a Node.
// It uses the Serving condition (not Ready) to decide whether the endpoint
// is usable, and Terminating to distinguish active from lingering nodes.
func nodeFromEndpoint(endpoint discoveryv1.Endpoint, port int32, scheme string) (node Node, lingering bool, ok bool) {
	serving := endpoint.Conditions.Serving != nil && *endpoint.Conditions.Serving
	if !serving {
		return Node{}, false, false
	}

	if endpoint.TargetRef == nil || endpoint.TargetRef.Name == "" {
		return Node{}, false, false
	}

	address, addrOK := selectRoutableEndpointAddress(endpoint.Addresses)
	if !addrOK {
		return Node{}, false, false
	}

	terminating := endpoint.Conditions.Terminating != nil && *endpoint.Conditions.Terminating

	hostPort := net.JoinHostPort(address, strconv.Itoa(int(port)))
	return Node{
		ID:       endpoint.TargetRef.Name,
		Endpoint: fmt.Sprintf("%s://%s", scheme, hostPort),
	}, terminating, true
}

func selectRoutableEndpointAddress(addresses []string) (string, bool) {
	for _, candidate := range addresses {
		address := strings.TrimSpace(candidate)
		if address == "" {
			continue
		}
		if _, err := netip.ParseAddr(address); err != nil {
			continue
		}
		return address, true
	}
	return "", false
}
