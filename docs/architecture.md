# Architecture

This file explains how the office works inside. Setup and commands are in the [README](../README.md).

## In one minute

AI-Council is an office of AI coding agents on one computer. One Rust process, the orchestrator
(`orchestrator/office/mod.rs`, `orchestrator/office/run.rs` and `orchestrator/office/followup.rs`), schedules work.
It keeps all facts in SQLite (`db.rs`) and starts an agent only when a task is ready. See
[decision 1](adr/0001-one-process-and-sqlite.md).

Software makes the structural decisions. `orchestrator/states.rs` alone decides legal state changes, and
`security/policy.rs` alone decides who may see data. `validation/gate.rs` accepts a change from its diff, a clean
checkout and exit codes. `security/broker.rs` enforces task budgets; `orchestrator/limiter.rs` limits concurrency.
`security/writing.rs` puts files and replacements that an agent wrote as text into a workspace: only regular files
below the permitted paths, never through links, all or nothing.

Models make the content decisions: they write code, review, plan, advise and judge a pull request. A model cannot
widen a contract or a permission. A message never changes a contract, a state or a permission (`mailbox/mailbox.rs`).

## The life of a task

1. `orchestrator/store.rs` creates the job and stores a task graph in one transaction. A new task starts in `PENDING`
   with a `TaskContract`.
2. On each round, `orchestrator/office/run.rs` runs `tick`: recover leases, `store.advance`, create reply turns, follow up,
   dispatch, move pull requests and finish jobs.
3. `store.advance` moves tasks when dependencies complete or a deadline passes. `store.dispatchable` lists `READY`
   tasks of active jobs.
4. `dispatch` in `orchestrator/office/run.rs` picks an agent after checking computer load, data policy, provider
   availability and turns already running for that provider. `store.claim` sets `RUNNING`, writes an attempt and sets
   a lease.
5. `workspace.rs` gives the attempt a worktree on the task branch. It creates the branch from integration on first use
   and refreshes it later if integration moved. The turn runs through an adapter (`adapters/base.rs`) with a prompt,
   the workspace, a private home folder and the office socket.
6. After a work turn, `validation/gate.rs` calls `workspace.capture`. That stages files, checks paths, looks for keys
   and commits allowed changes. `gate.judge` checks a fresh checkout, runs the contract's commands in the sandbox and
   stores exit codes and the report.
7. `validation/review.rs` decides whether a review is needed, using risk, job mode and whether tooling files changed.
   A review is a separate task with verdict `approve` or `changes`. Anything unclear is not an approval. A `changes`
   verdict messages the author and retries the task. In automatic mode a peer may send a change back once; if it asks
   again, a senior agent decides. Also in automatic mode, a review that cannot happen falls back to a peer and finally
   to the checks, which have passed; in other modes a person decides.
8. `merge` in `orchestrator/office/followup.rs` merges the validated commit with integration in a scratch checkout
   (`workspace.try_merge`). A conflict or oversized file sends the task back. If integration contains untested work,
   `gate.check` reruns checks on the merge result. `workspace.advance` moves the branch with a compare-and-swap.
   See [decision 5](adr/0005-merge-before-moving.md).
9. `workspace.deliver` adds the result to the person's repository as one new branch. With `--github`,
   `orchestrator/pull_requests.rs` creates a pull request. See
   [decision 8](adr/0008-github-flow-in-the-office.md) and [decision 10](adr/0010-pull-requests.md).

```
contract -> store.submit -> READY -> dispatch -> RUNNING -> VALIDATING (gate.judge) -> REVIEWING, if needed
                              ^                                          |                         |
                              +---------- checks failed, or the review asks for changes -----------+
                                                                         |
                                                                           merge -> COMPLETED
```

When a task is stuck in `NEEDS_HELP`, a senior agent may advise the junior (`Orchestrator::help` in
`orchestrator/office/followup.rs`). In automatic mode the office goes on: a senior agent may write the change itself,
or a colleague starts over if no senior agent may see the task or it changes no files. Only then does the task wait for a person, and everything that does
not depend on it goes on meanwhile. The report lists these choices under "Without you".
See [decision 12](adr/0012-automatic-mode.md).

## Agents talk to each other

Messages live in SQLite (`mailbox/mailbox.rs`). `Mailbox.send` takes an agent id, `human` or `orchestrator` as sender.
A recipient is an agent id, `human` or `role:<role>`. A body is at most `MAX_BODY` (8000) characters. References are
at most 20 of at most 300 characters. `observed` evidence needs a reference. A reply stays in the same job and thread.
Each message carries a data policy and is refused if the recipient may not see it.

Unread `QUESTION`, `BLOCKER`, `REVIEW_REQUEST` or `HANDOFF` messages create a short reply turn.
`Orchestrator::create_reply_turns` in `orchestrator/office/mod.rs` makes a `REPLY` task with `max_attempts = 2` and
`turn_timeout = 600`. Reply and review turns cannot start new conversations, wait or delegate. For external providers, messages wait for
`premium_batch_window` until there are `premium_batch_size` of them, unless one is urgent.

An agent can end its turn and wait for an answer or a child task. The wait is in the `waits` table with an expiry.
`store.advance` returns the task to `READY` when the answer arrives, the other task ends or the wait expires. Waiting
for an answer from `human` is refused.

Two circles are refused. `wait_for_answer` raises `CircularWait` if the recipient already waits, directly or through
others, for the sender. `wait_for_task` raises `CircularWait` if the target depends or waits back on the task. The
error says to answer the open question first. A task waiting for its child while the child asks its author something is
allowed. See [decision 4](adr/0004-waiting-and-circles.md).

Budgets come from the task contract. Agent-to-agent messages to an `EXTERNAL` agent count against `premium_messages`.
Other agent-to-agent messages count against `junior_messages`. Messages to or from `human` and `orchestrator` are not
counted or limited. The first `ANSWER` to a `NEEDS_TURN` question is free; answers to answers count.
`Mailbox::check_budget` enforces this. `store.delegate` also limits children to `MAX_DEPTH` (2), at most
`max_children` other children, narrower paths, no larger budget, no lower risk and no later deadline than the parent.

## What an agent can reach

A sandbox (`security/sandbox.rs`) runs commands with bubblewrap (`bwrap`) in its own namespaces, with capabilities
dropped and a clean environment. It sees read-only `/usr`, a private home and `/tmp`, and `/work`. `/work` is writable
only in a writing turn. `.git`, the git directory, bundled skills (`/etc/opencode/skills`) and tool folders are
read-only; repository-local `.opencode`, `.claude` and `.agents` folders are masked. Files that can hold secrets are
replaced by an empty file. A transient systemd scope adds limits: default `Limits` are 4096 MB memory, 2 CPUs, 512
processes, 1536 MB per file and 1024 MB for `/tmp`. All scopes live in `aicouncil.slice`, which `sandbox.kill_all` stops
for the kill switch. See [decision 2](adr/0002-bubblewrap.md) and [decision 14](adr/0014-bundled-skills.md).

A sandbox has no network of its own. With `[packages]` enabled in the configuration, package managers (Cargo, uv, pip,
Cabal, Maven, Gradle) can download from the official registries listed there; nothing else of the internet can be
reached. `enabled = false` under `[packages]` in `config/local.toml` switches this off. Each sandbox gets a Unix socket
to the office, which acts as the HTTP proxy of the package managers. The office answers in place of the registry with a
certificate that only the sandbox trusts, and asks the registry itself. It passes on only `GET` and `HEAD`, without a
query or a body, and only to the listed hosts. What was downloaded is kept in `state/packages`, so that not every check
loads it again; only the office writes there. Git dependencies (for example from github.com) and private registries
cannot be downloaded. Java needs a JDK and Maven or Gradle installed on the computer.

Agents add dependencies on their own, in the project's own file and lock file. A change of such a file is always
reviewed by somebody else. A check that fails while a registry does not answer is repeated after 15 seconds, then 1, 5,
15 and 30 minutes, before it counts. Cabal needs a list of all Haskell packages with more than 1 GB, so the office loads
it once a week (`security/supplies.rs`) and shows it to every sandbox. See
[decision 15](adr/0015-downloading-dependencies.md).

Rust from rustup (the version that the project asks for in `rust-toolchain.toml`, otherwise the default one), Haskell
from ghcup and uv in the home folder are found and shown to the sandboxes read-only without `--tools`. `--tools` is
still there for everything else. A `.venv` is found by `ai-council start`.

`--reference <folder>` gives a job a copy of a folder next to the project (`references.rs`), in
`.worktrees/<job>/references/`. Sandboxes show it read-only as `/references`, senior agents ask for its files in
`need_files`. What may not be seen is left out when it is copied. See [decision 16](adr/0016-references.md).

The broker (`security/broker.rs`) is the only path from a sandbox to a model. Each attempt gets a Unix socket with mode
0600. The API key stays in the orchestrator. Only `GET /v1/models` and `POST /v1/chat/completions` are allowed. The
broker filters request fields, checks the model is in the grant, caps `max_tokens` at `Grant.max_output` (default
32000), checks the request and token budget and refuses linked images. Before every request it asks the office gate,
which rejects a stopped office, a paused provider or a task that is no longer running. Only Planet Express uses it.
See [decision 3](adr/0003-inference-broker.md).

Each attempt also gets an office socket (`mailbox/agent_socket.rs`) with mode 0600. Identity comes from the socket,
never the request. A request is one JSON line; the server reads lines up to `MAX_REQUEST` (100000) bytes and closes
after 30 seconds. After 300 calls in one turn (`MAX_CALLS`) it refuses more. Commands cover messages, reviews,
decisions, reading a thread and submitting a child task. They call the same `Mailbox`, `Decisions` and `TaskStore`
functions as the rest of the office, so all checks apply.

Premium agents get something different. Claude, Codex and Gemini get text and return one filled-in form: a plan, a
review, advice or an answer. They have no tools and no repository. Their official programs run in a box that shows only
a login the office keeps for itself in `state/logins/`, with no other file or environment variables. Files are quoted
in the text, and the form can ask for more at most twice. After every call the office checks what the program reported.
If it offered or used a tool, did not report clearly, or the call broke off, the answer is thrown away and the provider
is paused until a person resumes it. They have network access and use subscriptions, not API keys. The task budget
still applies; each provider has at most 25 turns in 24 hours and one at a time.
See [decision 9](adr/0009-premium-agents-in-writing.md).

## Who may see what

`security/policy.rs` defines three reaches. `judge` decides whether data with a given `DataPolicy` may go there.

| Reach | Where data goes | When allowed |
|---|---|---|
| `MACHINE` | nothing leaves this computer | always |
| `FHNW` | Planet Express | only when `fhnw_allowed` in the configuration is true |
| `EXTERNAL` | Anthropic, OpenAI, Google | only when policy is `DataPolicy.EXTERNAL_ALLOWED` |

Policies are `DataPolicy.UNSET`, `DataPolicy.LOCAL_ONLY` and `DataPolicy.EXTERNAL_ALLOWED`. `inherit` lets a silent
part follow its parent; any other part can only be stricter. `strictest` lets `LOCAL_ONLY` win and returns `UNSET` if
any input is `UNSET`. For `EXTERNAL`, `Orchestrator::may_see` in `orchestrator/office/mod.rs` uses the strictest
policy of the job and all its tasks, so one stricter task blocks external providers for the whole job. A refused `FHNW` send says the configuration does not allow
Planet Express (`fhnw_allowed`). A refused `EXTERNAL` send names the policy.
See [decision 6](adr/0006-shared-fhnw-service.md) and [decision 9](adr/0009-premium-agents-in-writing.md).

## Speed

`SpeedLimiter` in `orchestrator/limiter.rs` sets how many inference requests run at once. It starts at `free = 8`; up
to 8 always run. There is no fixed maximum and no schedule. `forward` in `security/broker.rs` takes a `slot()` before
each upstream request. `slot()` waits while `in_flight` is at or above `limit` or a provider block is active.
See [decision 7](adr/0007-scale-by-tokens-per-second.md).

The limiter measures streamed answer speed in tokens per second. `speed_of` uses only answers with at least
`MIN_TOKENS` (20) and busy time over 0.05 seconds. If the first token took more than `QUEUED` (30) seconds, the whole
answer counts as slow. The broker records speed only when the stream reported exact token usage.

Above `free`, the limit compares the median of recent speeds with normal speeds, measured while at most `free`
requests ran at once. After `settle` (10) seconds and enough samples, it grows by `max(1, limit // 4)` when the share
is at least `KEEPS_UP` (0.85) and a request had to wait. It shrinks to `max(free, limit * 3 // 4)` when the share is
below `FALLS_BEHIND` (0.7). Answers that began before the last change are ignored.

Errors count more. A 429, timeout or server error calls `congested`, which halves the limit with a `cooldown` of 20
seconds so one bad moment counts once. This can go below `free`, down to 1. A `Retry-After` blocks new requests for up
to 600 seconds. Below `free`, a later answer doubles the limit, at most once per `settle` (10) seconds, up to `free`.

## After a crash

Only one orchestrator runs per installation. `Orchestrator.run` holds a non-blocking file lock on
`state/orchestrator.lock`; a second raises `AlreadyRunning`. The database is the only truth: SQLite WAL mode with
`synchronous = FULL`, one explicit transaction per change and an event for each change (`db.rs`, `orchestrator/store.rs`).
See [decision 1](adr/0001-one-process-and-sqlite.md).

A task in `RUNNING` or `VALIDATING` holds a lease. `store.claim` sets `lease_owner` to the orchestrator owner id (pid
plus a random token) and `lease_expires` to now plus `timing.lease`. `heartbeat` in `orchestrator/office/run.rs` calls
`store.heartbeat` every `timing.heartbeat` to extend it. If `store.heartbeat` returns `False`, the task was cancelled or taken over;
`heartbeat` stops and cancels the attempt if the task is terminal.

A normal `tick` starts with `store.recover(self.owner)`. A leased task is left alone only when it belongs to this owner
and its lease has not expired. Only the lock holder calls `recover`, so any other owner is dead. Other leased tasks
are recovered: open attempts end as `INTERRUPTED`, the interruption count rises, and the task returns to `READY`.
After more than `MAX_INTERRUPTIONS` (5) interruptions it goes to `NEEDS_HELP`. A planned stop uses `planned=True` and
does not count as an interruption.

At startup, `clean_up_after_a_crash` in `orchestrator/office/run.rs` kills all sandboxes, removes stray git locks and
locked worktrees and undoes a cut-off update of files with `workspaces.recover`, recovers tasks, clears the run folder,
deletes gauges and answer rows older than `KEEP_ANSWERS`
(30 days), and clears the pressure flag. Nothing needed after a restart lives only in memory. Dedupe keys stop a second
copy of a reply turn, review, advice, child task or message. A task whose commit is already merged completes with "was
already merged" instead of merging again. Pull request state is also in the database, so a crash creates no second pull
request or premium question (`orchestrator/pull_requests.rs`). See
[decision 10](adr/0010-pull-requests.md).

## Where to change something

Each row names the module to start with and the matching record.

| You want to ... | Start with | Record |
|---|---|---|
| Change which task state changes are legal | `orchestrator/states.rs` | [1](adr/0001-one-process-and-sqlite.md) |
| Change jobs, tasks, leases or recovery | `orchestrator/store.rs` | [1](adr/0001-one-process-and-sqlite.md) |
| Change the scheduling loop or follow-up | `orchestrator/office/run.rs`, `orchestrator/office/followup.rs` | [1](adr/0001-one-process-and-sqlite.md) |
| Change how many requests run at once | `orchestrator/limiter.rs` | [7](adr/0007-scale-by-tokens-per-second.md) |
| Change sandbox isolation, tools or limits | `security/sandbox.rs` | [2](adr/0002-bubblewrap.md) |
| Change what a sandbox may ask a model for | `security/broker.rs` | [3](adr/0003-inference-broker.md) |
| Change from where packages can be downloaded | `[packages]`, `security/packages.rs` | [15](adr/0015-downloading-dependencies.md) |
| Change who may see what | `security/policy.rs` | [6](adr/0006-shared-fhnw-service.md) |
| Change messages, waits or circles | `mailbox/mailbox.rs` | [4](adr/0004-waiting-and-circles.md) |
| Change office socket calls | `mailbox/agent_socket.rs` | [4](adr/0004-waiting-and-circles.md) |
| Change validation commands or acceptance | `validation/gate.rs` | [5](adr/0005-merge-before-moving.md) |
| Change who reviews or what a verdict means | `validation/review.rs` | [5](adr/0005-merge-before-moving.md) |
| Change clones, worktrees or merges | `workspace.rs` | [5](adr/0005-merge-before-moving.md) |
| Change delivery of a finished job | `workspace.rs` | [8](adr/0008-github-flow-in-the-office.md) |
| Change how premium agents are consulted | `adapters/written.rs` | [9](adr/0009-premium-agents-in-writing.md) |
| Change the pull request flow | `orchestrator/pull_requests.rs` | [10](adr/0010-pull-requests.md) |
| Change reading of documents | `documents/intake.rs` | [11](adr/0011-documents.md) |
| Change what of a reference is copied | `references.rs` | [16](adr/0016-references.md) |
| Change bundled skills | `skills.rs` | [14](adr/0014-bundled-skills.md) |
