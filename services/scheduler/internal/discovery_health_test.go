package scheduler

import (
	"context"
	"net"
	"sync/atomic"
	"testing"
	"time"

	schedulerv1 "agentenv/services/api/proto"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/health"
	"google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/status"
)

func TestDiscoveryHealthRequiresAppliedRefresh(t *testing.T) {
	now := time.Now()
	h := NewDiscoveryHealth(time.Minute)
	h.now = func() time.Time { return now }
	if live, ready, _ := h.status(); !live || ready {
		t.Fatalf("startup status: live=%v ready=%v", live, ready)
	}
	h.recordRefresh(now)
	if !h.Ready() {
		t.Fatal("applied refresh did not enable scheduling")
	}
	now = now.Add(2 * time.Minute)
	h.recordProgress() // A completed failed attempt is not a cache refresh.
	if live, ready, _ := h.status(); !live || ready {
		t.Fatalf("stale snapshot with progressing retries: live=%v ready=%v", live, ready)
	}
	now = now.Add(2 * time.Minute)
	if live, ready, _ := h.status(); live || ready {
		t.Fatalf("stuck retry loop: live=%v ready=%v", live, ready)
	}
	h.recordRefresh(now.Add(-2 * time.Minute))
	if h.Ready() {
		t.Fatal("delayed publication made an old snapshot appear fresh")
	}
	h.recordRefresh(now)
	if !h.Ready() {
		t.Fatal("fresh snapshot did not recover readiness")
	}
}

func TestDiscoveryHealthComposesLeadership(t *testing.T) {
	now := time.Now()
	h := NewDiscoveryHealth(time.Minute)
	h.now = func() time.Time { return now }
	hs, leader := health.NewServer(), health.NewServer()
	leader.SetServingStatus(LeaderHealthService, grpc_health_v1.HealthCheckResponse_SERVING)
	check := func(service string, serving bool) {
		t.Helper()
		h.updateHealth(hs, leader)
		got, err := hs.Check(context.Background(), &grpc_health_v1.HealthCheckRequest{Service: service})
		if err != nil || got.GetStatus() != servingStatus(serving) {
			t.Fatalf("health(%q) = %v, %v", service, got, err)
		}
	}
	check("", true)
	check(LeaderHealthService, false)
	h.recordRefresh(now)
	check(LeaderHealthService, true)
	leader.SetServingStatus(LeaderHealthService, grpc_health_v1.HealthCheckResponse_NOT_SERVING)
	check(LeaderHealthService, false)
	leader.SetServingStatus(LeaderHealthService, grpc_health_v1.HealthCheckResponse_SERVING)
	now = now.Add(2 * time.Minute)
	h.recordProgress()
	check("", true)
	check(schedulerv1.Scheduler_ServiceDesc.ServiceName, false)
	check(LeaderHealthService, false)
	h.recordRefresh(now)
	check(LeaderHealthService, true)
}

func TestDiscoveryGateRejectsExistingGRPCConnection(t *testing.T) {
	registry := NewAtomicNodeRegistry([]Node{{ID: "node-a", Endpoint: "http://127.0.0.1:8000"}}, time.Minute)
	store := NewInMemoryBindingStore(time.Minute)
	if err := store.Record("existing", Node{ID: "node-a", Endpoint: "http://127.0.0.1:8000"}, time.Now()); err != nil {
		t.Fatal(err)
	}
	h := NewDiscoveryHealth(time.Minute)
	now := time.Now()
	var clock atomic.Int64
	clock.Store(now.UnixNano())
	h.now = func() time.Time { return time.Unix(0, clock.Load()) }
	server := grpc.NewServer()
	schedulerv1.RegisterSchedulerServer(server, NewService(nil, registry, NewStrategy("round_robin"), store, WithDiscoveryHealth(h)))
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer server.Stop()
	go func() { _ = server.Serve(listener) }()
	conn, err := grpc.NewClient(listener.Addr().String(), grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	client := schedulerv1.NewSchedulerClient(conn)
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if _, err := client.Schedule(ctx, &schedulerv1.ScheduleRequest{}); status.Code(err) != codes.Unavailable {
		t.Fatalf("scheduled before the first discovery sync: %v", err)
	}
	h.recordRefresh(now)
	if _, err := client.Schedule(ctx, &schedulerv1.ScheduleRequest{}); err != nil {
		t.Fatal(err)
	}
	now = now.Add(2 * time.Minute)
	clock.Store(now.UnixNano())
	if _, err := client.Schedule(ctx, &schedulerv1.ScheduleRequest{}); status.Code(err) != codes.Unavailable {
		t.Fatalf("existing connection scheduled with stale discovery: %v", err)
	}
	if _, err := client.LookupNode(ctx, &schedulerv1.LookupNodeRequest{SandboxId: "existing"}); err != nil {
		t.Fatalf("discovery gate blocked an existing binding: %v", err)
	}
	h.recordRefresh(now)
	if _, err := client.Schedule(ctx, &schedulerv1.ScheduleRequest{}); err != nil {
		t.Fatalf("connection did not resume after discovery recovery: %v", err)
	}
}
