package scheduler

import (
	"net/http"

	utilnet "k8s.io/apimachinery/pkg/util/net"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
)

func newKubernetesDiscoveryClient(cfg *rest.Config) (kubernetes.Interface, func(), error) {
	cfg = rest.CopyConfig(cfg)
	if cfg.Proxy == nil {
		cfg.Proxy = http.ProxyFromEnvironment
	}
	// An explicit proxy function makes client-go's transport uncacheable.
	// Keep the default proxy behavior, but own a fresh connection pool for
	// each discovery attempt. NewForConfig alone can reuse a wedged HTTP/2
	// connection, and Clone can retain its configured HTTP/2 pool callbacks.
	client, err := rest.HTTPClientFor(cfg)
	if err != nil {
		return nil, nil, err
	}
	closeClient := func() { utilnet.CloseIdleConnectionsFor(client.Transport) }
	clientset, err := kubernetes.NewForConfigAndClient(cfg, client)
	if err != nil {
		closeClient()
		return nil, nil, err
	}
	return clientset, closeClient, nil
}
