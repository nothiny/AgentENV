package scheduler

import (
	"context"
	"testing"
	"time"

	schedulerv1 "agentenv/services/api/proto"
	"go.uber.org/zap"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func TestScheduleBackendCatalogAndLegacyFallback(t *testing.T) {
	ctx := context.Background()
	nodes := []Node{{ID: "legacy", Endpoint: "http://legacy"}, {ID: "docker", Endpoint: "http://docker"}, {ID: "mixed", Endpoint: "http://mixed"}}
	registry := NewAtomicNodeRegistry(nodes, defaultObservedReportTTL)
	service := NewService(zap.NewNop(), registry, NewStrategy("round_robin"), NewInMemoryBindingStore(defaultObservedReportTTL))
	heartbeat := func(id string, catalog *schedulerv1.SandboxBackendCatalog) {
		t.Helper()
		_, err := service.Heartbeat(ctx, &schedulerv1.HeartbeatRequest{
			NodeId: id, ServiceInstanceId: id,
			Snapshot: &schedulerv1.NodeSnapshot{
				Status: schedulerv1.NodeStatus_NODE_STATUS_READY, SandboxBackends: catalog,
			},
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	docker := &schedulerv1.ReadySandboxBackend{Backend: "docker", Capabilities: []string{"freeze", "unrecognized"}}
	firecracker := &schedulerv1.ReadySandboxBackend{Backend: "firecracker", Capabilities: []string{"snapshot"}}
	heartbeat("legacy", nil)
	heartbeat("docker", &schedulerv1.SandboxBackendCatalog{Ready: []*schedulerv1.ReadySandboxBackend{docker}})
	heartbeat("mixed", &schedulerv1.SandboxBackendCatalog{Ready: []*schedulerv1.ReadySandboxBackend{firecracker, docker}})

	for range 4 {
		for _, backend := range []string{"firecracker", "docker"} {
			resp, err := service.Schedule(ctx, &schedulerv1.ScheduleRequest{SandboxBackend: backend})
			if err != nil || resp.GetSandboxBackend() != backend ||
				(backend == "docker" && resp.GetNode().GetNodeId() == "legacy") ||
				(backend == "firecracker" && resp.GetNode().GetNodeId() == "docker") {
				t.Fatalf("%s: got %v, %v", backend, resp, err)
			}
		}
	}
	_, err := service.Schedule(ctx, &schedulerv1.ScheduleRequest{SandboxBackend: "docker", RequiredCapabilities: []string{"unrecognized"}})
	if status.Code(err) != codes.Unavailable {
		t.Fatalf("unknown capability: got %v", err)
	}
	heartbeat("mixed", &schedulerv1.SandboxBackendCatalog{Ready: []*schedulerv1.ReadySandboxBackend{firecracker}})
	heartbeat("docker", &schedulerv1.SandboxBackendCatalog{})
	_, err = service.Schedule(ctx, &schedulerv1.ScheduleRequest{SandboxBackend: "docker"})
	if status.Code(err) != codes.Unavailable {
		t.Fatalf("unready Docker: got %v", err)
	}
}

func TestIncompleteRosterPreservesAssignments(t *testing.T) {
	ctx := context.Background()
	node := Node{ID: "node", Endpoint: "http://node"}
	service := NewService(zap.NewNop(), NewAtomicNodeRegistry([]Node{node}, time.Minute), NewStrategy("round_robin"), NewInMemoryBindingStore(time.Minute))
	hb := &schedulerv1.HeartbeatRequest{NodeId: node.ID, ServiceInstanceId: node.ID, SandboxIds: []string{"existing"}}
	if _, err := service.Heartbeat(ctx, hb); err != nil {
		t.Fatal(err)
	}
	hb.SandboxIds = nil
	hb.SandboxRosterStatus = &schedulerv1.SandboxRosterStatus{}
	if _, err := service.Heartbeat(ctx, hb); err != nil {
		t.Fatal(err)
	}
	req := &schedulerv1.LookupNodeRequest{SandboxId: "existing"}
	if _, err := service.LookupNode(ctx, req); err != nil {
		t.Fatalf("incomplete report removed existing binding: %v", err)
	}
	hb.SandboxRosterStatus.Complete = true
	if _, err := service.Heartbeat(ctx, hb); err != nil {
		t.Fatal(err)
	}
	if _, err := service.LookupNode(ctx, req); status.Code(err) != codes.NotFound {
		t.Fatalf("complete empty roster left binding: %v", err)
	}
}
