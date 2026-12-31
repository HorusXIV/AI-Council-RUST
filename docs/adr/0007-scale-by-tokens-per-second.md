# 7. Scale by tokens per second

Replaces the load limits of [decision 6](0006-shared-fhnw-service.md). Decided by the owner on 2026-12-29.

**Decision.** Up to 8 inference requests run at the same time, as needed and at any hour. Beyond that the number grows
step by step while requests are waiting and the speed of a single answer (tokens per second) holds up. When it drops,
the number shrinks again. There is no fixed maximum, no schedule and no approval. Workers are multiplied on demand.

**Why.** The service runs on four H200, and a fixed number says nothing about its load. The speed of each answer does:
it falls for everybody when the batch gets too full, whoever causes it. So the rule uses free capacity at any hour and
gives way when others need it.

**Consequence.** Errors still count more than speed: HTTP 429, timeouts and server errors halve the number at once and a
`Retry-After` is respected. What else limits the office is this computer (memory, CPU, disk space). That a job must be
declared as academic, research or educational work without personal data (`--fhnw-ok`) stays as it was.
Since 2026-12-29 the owner says it once in the configuration (`fhnw_allowed`), and no command asks.
