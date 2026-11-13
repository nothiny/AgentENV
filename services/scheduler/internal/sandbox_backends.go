package scheduler

import (
	"slices"

	schedulerv1 "agentenv/services/api/proto"
)

func validBackendID(value string) bool {
	if len(value) == 0 || len(value) > 64 || value[0] < 'a' || value[0] > 'z' {
		return false
	}
	for _, c := range value[1:] {
		if (c < 'a' || c > 'z') && (c < '0' || c > '9') && c != '-' {
			return false
		}
	}
	return true
}

func supportsSandboxBackend(snapshot *schedulerv1.NodeSnapshot, backend string, required []string) bool {
	catalog := snapshot.GetSandboxBackends()
	if catalog == nil {
		return backend == "firecracker" && capabilitiesInclude(
			[]string{"pause", "snapshot", "fork", "volumes"}, required)
	}
	for _, ready := range catalog.GetReady() {
		if ready.GetBackend() == backend && capabilitiesInclude(ready.GetCapabilities(), required) {
			return true
		}
	}
	return false
}

func capabilitiesInclude(advertised, required []string) bool {
	for _, capability := range required {
		switch capability {
		case "pause", "snapshot", "fork", "volumes", "freeze":
			if !slices.Contains(advertised, capability) {
				return false
			}
		default:
			return false
		}
	}
	return true
}
