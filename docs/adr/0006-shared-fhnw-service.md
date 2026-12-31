# 6. Careful use of Planet Express

The load limits below were replaced by [decision 7](0007-scale-by-tokens-per-second.md); the rest is still valid.

**Decision.** Start with 2 requests at a time, at most 4. Up to 8 off-peak only after `off_peak_authorized = true`. A job
must be declared as academic, research or educational work without personal data (`--fhnw-ok`), else it is not sent there.
Since 2026-12-29 the owner says it once in the configuration (`fhnw_allowed`), and no command asks.

**Why.** The documentation (read 2026-12-29) asks users to avoid "many parallel requests or huge batch workloads" and to
ask first if unsure. The terms of the cluster allow only such purposes and require authorization for personal data.

**Consequence.** If the service is down, work waits. It is never sent to another provider instead.
