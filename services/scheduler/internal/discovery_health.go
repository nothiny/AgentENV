package scheduler

import (
	"context"
	"sync"
	"time"

	schedulerv1 "agentenv/services/api/proto"

	"google.golang.org/grpc/health"
	"google.golang.org/grpc/health/grpc_health_v1"
)

// DiscoveryHealth separates a fresh, fully applied discovery view from a
// progressing retry loop. API failures make scheduling unready, but do not
// turn a shared API outage into a liveness restart loop.
type DiscoveryHealth struct {
	mu           sync.RWMutex
	maxStaleness time.Duration
	now          func() time.Time
	started      time.Time
	lastProgress time.Time
	lastRefresh  time.Time
}

func NewDiscoveryHealth(maxStaleness time.Duration) *DiscoveryHealth {
	now := time.Now()
	return &DiscoveryHealth{
		maxStaleness: maxStaleness, now: time.Now, started: now, lastProgress: now,
	}
}

func (h *DiscoveryHealth) recordProgress() {
	if h == nil {
		return
	}
	h.mu.Lock()
	h.lastProgress = h.now()
	h.mu.Unlock()
}

// RecordFailure records a completed failed attempt, including client setup
// failures. Individual LIST/WATCH completions do not refresh liveness: one
// healthy informer must not mask a stuck publication or worker shutdown.
func (h *DiscoveryHealth) RecordFailure() {
	h.recordProgress()
	schedulerDiscoveryRefreshes.WithLabelValues("error").Inc()
}

func (h *DiscoveryHealth) recordRefresh(started time.Time) {
	if h == nil {
		return
	}
	h.mu.Lock()
	h.lastRefresh = started
	h.lastProgress = h.now()
	h.mu.Unlock()
	schedulerDiscoveryRefreshes.WithLabelValues("success").Inc()
}

func (h *DiscoveryHealth) status() (live, ready bool, age time.Duration) {
	h.mu.RLock()
	defer h.mu.RUnlock()
	now := h.now()
	lastRefresh := h.lastRefresh
	if lastRefresh.IsZero() {
		lastRefresh = h.started
	}
	age = now.Sub(lastRefresh)
	return now.Sub(h.lastProgress) <= h.maxStaleness,
		!h.lastRefresh.IsZero() && age <= h.maxStaleness, age
}

func (h *DiscoveryHealth) Ready() bool {
	if h == nil {
		return true
	}
	_, ready, _ := h.status()
	return ready
}

// updateHealth is the only publisher of discovery-composed health statuses.
// Leadership writes to a separate health server, so acquisition/loss cannot
// overwrite discovery readiness and vice versa.
func (h *DiscoveryHealth) updateHealth(hs, leadership *health.Server) {
	live, ready, age := h.status()
	schedulerDiscoveryLastRefreshAge.Set(age.Seconds())
	hs.SetServingStatus("", servingStatus(live))
	hs.SetServingStatus(schedulerv1.Scheduler_ServiceDesc.ServiceName, servingStatus(ready))
	if leader, err := leadership.Check(context.Background(), &grpc_health_v1.HealthCheckRequest{Service: LeaderHealthService}); err == nil {
		hs.SetServingStatus(LeaderHealthService, servingStatus(ready && leader.Status == grpc_health_v1.HealthCheckResponse_SERVING))
	}
}

func servingStatus(serving bool) grpc_health_v1.HealthCheckResponse_ServingStatus {
	if serving {
		return grpc_health_v1.HealthCheckResponse_SERVING
	}
	return grpc_health_v1.HealthCheckResponse_NOT_SERVING
}

func (h *DiscoveryHealth) RunHealth(ctx context.Context, hs, leadership *health.Server) {
	h.updateHealth(hs, leadership)
	ticker := time.NewTicker(max(time.Millisecond, min(time.Second, h.maxStaleness/10)))
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			hs.Shutdown()
			return
		case <-ticker.C:
			h.updateHealth(hs, leadership)
		}
	}
}
