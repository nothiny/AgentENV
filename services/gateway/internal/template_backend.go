package gateway

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"sync"
	"time"

	"go.uber.org/zap"

	schedulerv1 "agentenv/services/api/proto"
)

// A template launch must reach a node that runs the backend which captured
// its snapshot. The node catalog records that backend and every node shares
// the catalog, so the gateway asks any node and remembers the answer: a
// snapshot's backend never changes.
const (
	templateBackendTTL        = 10 * time.Minute
	templateBackendLookupTime = 5 * time.Second
	templateBackendMaxEntries = 4096
)

type templateBackendEntry struct {
	backend string
	expires time.Time
}

type templateBackendCache struct {
	mu      sync.Mutex
	entries map[string]templateBackendEntry
	now     func() time.Time
}

func newTemplateBackendCache() *templateBackendCache {
	return &templateBackendCache{entries: map[string]templateBackendEntry{}, now: time.Now}
}

func (c *templateBackendCache) get(templateID string) (string, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	entry, ok := c.entries[templateID]
	if !ok || c.now().After(entry.expires) {
		delete(c.entries, templateID)
		return "", false
	}
	return entry.backend, true
}

func (c *templateBackendCache) put(templateID, backend string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.entries) >= templateBackendMaxEntries {
		now := c.now()
		for id, entry := range c.entries {
			if now.After(entry.expires) {
				delete(c.entries, id)
			}
		}
		if len(c.entries) >= templateBackendMaxEntries {
			c.entries = map[string]templateBackendEntry{}
		}
	}
	c.entries[templateID] = templateBackendEntry{backend: backend, expires: c.now().Add(templateBackendTTL)}
}

// fillTemplateBackend sets the backend of a template launch hint that names
// a template but no backend. A failed lookup leaves it empty: the scheduler
// then falls back to firecracker, as before backends were recorded.
func (s *Server) fillTemplateBackend(ctx context.Context, incoming *http.Request, hint *schedulerv1.ScheduleRequestHint) {
	launch := hint.GetNewSandbox()
	if launch == nil || launch.GetBackend() != "" || launch.GetTemplateId() == "" {
		return
	}
	templateID := launch.GetTemplateId()
	if backend, ok := s.templateBackends.get(templateID); ok {
		launch.Backend = backend
		return
	}
	backend, err := s.lookupTemplateBackend(ctx, incoming, templateID)
	if err != nil {
		s.logger.Debug("cannot look up the backend of a launched template",
			zap.String("template_id", templateID), zap.Error(err))
		return
	}
	if backend == "" {
		return
	}
	s.templateBackends.put(templateID, backend)
	launch.Backend = backend
}

// lookupTemplateBackend asks a node for the template, with the caller's own
// credentials, and returns the backend it records ("" when it records none).
func (s *Server) lookupTemplateBackend(ctx context.Context, incoming *http.Request, templateID string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, templateBackendLookupTime)
	defer cancel()
	resp, err := s.scheduler.Schedule(ctx, &schedulerv1.ScheduleRequest{})
	if err != nil {
		return "", fmt.Errorf("pick a node: %w", err)
	}
	path := "/templates/" + url.PathEscape(templateID)
	target, err := joinUpstream(resp.GetNode().GetEndpoint(), path, path, "")
	if err != nil {
		return "", fmt.Errorf("build node url: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return "", fmt.Errorf("build node request: %w", err)
	}
	req.Header = incoming.Header.Clone()
	req.Header.Del("Content-Length")
	req.Header.Del("Content-Type")
	req.Host = incoming.Host
	injectForwardedHeaders(req.Header, incoming)
	nodeResp, err := s.httpClient.Do(req)
	if err != nil {
		return "", fmt.Errorf("ask node: %w", err)
	}
	defer nodeResp.Body.Close()
	if nodeResp.StatusCode < 200 || nodeResp.StatusCode >= 300 {
		return "", fmt.Errorf("node answered %d", nodeResp.StatusCode)
	}
	var template struct {
		Backend string `json:"backend"`
	}
	if err := json.NewDecoder(io.LimitReader(nodeResp.Body, 1<<20)).Decode(&template); err != nil {
		return "", fmt.Errorf("decode template: %w", err)
	}
	return template.Backend, nil
}
