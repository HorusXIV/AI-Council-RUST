# 2. bubblewrap and systemd scopes instead of Podman

**Decision.** Untrusted commands run in bubblewrap (own user, PID, network, IPC namespaces; no home; read-only `/usr`)
inside a transient systemd scope with memory, process, CPU and time limits.

**Why.** Neither Podman nor Docker is installed, and both need administrator rights to install. bubblewrap was present,
and `ai-council doctor` tests the isolation itself. All scopes share a slice, so the kill switch can end everything even
if the orchestrator hangs.

**Consequence.** Builds use the programs of this computer, not a fixed image. Podman can be added in `security/sandbox.rs`.
