# 14. Bundled skills for every spawned agent

Date: 2026-12-29. State: accepted.

**Decision.** Skills that every agent should have live in `skills/<id>/SKILL.md` (alongside their references, assets
and scripts), starting with `ponytail`, `scientific-writing` (K-Dense) and `stop-slop`. `skills.rs` discovers them at
turn time and exposes them to both adapter families with progressive disclosure:

- **Junior agents (`adapters/opencode.rs`).** `skills/` is mounted read-only at `/etc/opencode/skills`. The OpenCode
  configuration allows the native `skill` tool only for the discovered bundled skill IDs and allows `external_directory`
  reads only under `/etc/opencode/skills`. Repository-local `.opencode`, `.claude` and `.agents` folders are masked in
  the sandbox so an untrusted repository cannot inject or shadow skills.
- **Premium agents consulted in writing (`adapters/written.rs`).** They keep no tools and no filesystem access (ADR 9).
  Each turn includes a compact catalog of bundled skills (name, `/skills/<id>/SKILL.md` path and description). When a
  skill applies, the model requests `/skills/<id>/SKILL.md` (or any supporting file under `/skills/<id>/...`) in
  `need_files`; `SkillReader` quotes it from the trusted `skills/` folder using the same traversal-safe, symlink-free
  `Reader` and shared character budget as repository quotes.

**Why.** Putting the full text of every skill into every prompt would waste context on unrelated turns (for instance,
`scientific-writing` on a small bug fix). Advertising only names and descriptions and letting each agent load the full
instructions on demand matches how OpenCode's native `skill` tool works and fits the existing `need_files` loop of
written consultations without adding tools or changing schemas.

**Consequence.** Adding another folder with a `SKILL.md` under `skills/` makes it automatically visible to every newly
spawned agent. Because `skills/` is read-only in sandboxes and repository skill directories are masked, untrusted code
cannot alter or forge bundled skills.
