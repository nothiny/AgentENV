# Sandbox backend provider checklist

- Give the provider a stable ID and declare its capability ceiling. Test
  startup with the backend disabled, ready, and unavailable. Gate host
  dependencies by enabled provider.
- Validate launch inputs before resource allocation. Keep provider-specific
  parameters typed and versioned. Confirm failed and canceled launches
  release reservations and owned resources.
- Implement idempotent teardown and separate readiness from launch. Expose
  command execution through `SandboxInteraction` when the provider can
  execute commands. Expose pause, snapshot, fork, volumes and resident
  freeze only for implemented semantics.
- Persist a provider-owned payload for checkpoint pause, or a stable
  provider and instance identity for resident freeze. Verify ownership on
  recovery, preserve unknown records, and distinguish unavailable from absent.
  Test shutdown, restart, uncertain results, and cleanup with no guest response.
- Check resource projection, admission, egress, ingress, registry access, and
  least-privilege requirements. Publish readiness after recovery. Keep live
  resource claims during freeze and keep lifecycle events advisory.
- Implement `SandboxBackend::service_proxy_ip` when the runtime exposes
  the built-in HTTP and WebSocket proxy. Return `Ok(None)` for a runtime
  without that proxy. The runtime can still start, pause, resume, freeze,
  unfreeze and recover according to its declared capabilities. Report an
  error if a proxy-enabled runtime has no usable address after readiness.
- Run the provider lifecycle assertions in `src/sandbox/contract.rs` against
  a test runtime. They exercise start/readiness, repeated freeze/thaw
  with stable identity, and repeated stop. Each backend supplies its own
  launch and interaction probes. The Docker contract runs via
  `make test-docker-backend`.

## Paper adaptation for a future full VM

A future full VM can supply its own VMM launch configuration and interaction
adapter. The orchestrator tests register a Mock provider and run cold start,
fork, checkpoint pause and restart/resume, resident freeze and reconnect,
and deletion without envd, IPv4, or OverlayBD artifacts. Checkpoint resume
decodes a versioned Mock payload from disk. A VM using files for memory and
disks can manage their lifetime inside the provider until it needs shared
repository support.

The review found these integration boundaries:

| Surface | Current contract | Required before a provider crosses this boundary |
| --- | --- | --- |
| Cold start and resident state | Registry dispatch and an opaque runtime identity | Add provider registration, options, readiness and recovery implementation |
| Process and file access | Generic internal command interface. Existing SDK data-plane uses envd protocols | Use a compatible guest agent or add a transport adapter for the public data-plane |
| Service ingress | Providers can opt out of the built-in IPv4 proxy. Proxy requests to a running runtime that opts out receive HTTP 501 | Add a transport adapter to expose service ingress over another transport |
| Local storage | Providers may manage their own artifacts. Generic local retention currently tracks OverlayBD configs | Add a retention adapter if the provider needs shared cache or repository liveness |
| Checkpoint pause | Provider-owned payload, version and runtime artifacts | Validate decode and restart against the new VM's private format |
| Committed snapshot and template | Firecracker manifest v1 and VM/OverlayBD artifact layout | Introduce a provider-owned committed artifact format and route by backend before declaring snapshot or template support |

The paper review covers integration boundaries for a new VM without adding
that provider or changing existing Firecracker snapshot formats.
