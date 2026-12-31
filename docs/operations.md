# What to do when something is wrong

This page is for when a job stops, a check fails or the computer restarts. Installation and normal use are in the
[README](../README.md).

## Where everything is

Paths are below the installation root, where `config/default.toml` is. `state/`, `.worktrees/` and `artifacts/` are
ignored by git.

| Path | What is there | Delete while closed? | What is lost |
|---|---|---|---|
| `state/council.db` | jobs, tasks, attempts, checks, messages, decisions, flags | no | all history and open work |
| `.worktrees/<job>/` | the job's clone `repo.git` and its worktrees | only when tidy would remove it | the result cannot be delivered |
| `artifacts/<job>/` | `<task>/<attempt>/` with `prompt.md`, `result.md`, `turn.log`, `change.patch`; `pull-request.md` | no, tidy never removes it | logs, patches, result texts, pull request text |
| `state/homes/<task>/<agent>/` | agent home kept between turns for native sessions | only when tidy would remove it | the saved conversation for that task |
| `state/logins/<program>/` | the office's own login for `claude`, `codex`, `antigravity` | no | run `ai-council login <program>` again |
| `state/packages/` | downloads from the registries of packages, kept so not every check loads them again | yes, when closed | nothing lasting; they are downloaded again when needed |
| `state/run/` | sockets and files of running attempts | yes | nothing lasting; the office deletes it at every start |

Tidy runs while the office is open, at once and then every hour. It removes `.worktrees/<job>/` and the task homes of
a job when the job is `FINISHED` or `CANCELLED`, its last event is older than `keep_days` (default 14 days), and it was
cancelled, delivered, has a merged or closed pull request, or never merged a task. It never removes the database or
`artifacts/`. A finished result that is neither delivered nor merged stays.

## What a task is waiting for

| State | What it means | What you can do |
|---|---|---|
| `PENDING` | stored, not yet linked to its dependencies | nothing; it moves on at once |
| `WAITING_DEPENDENCY` | waits for another task to end | wait; a dependency that fails or is cancelled fails this task too |
| `READY` | waits for a free, suitable agent or a retry delay | wait; see `ai-council quota` if no provider is available |
| `RUNNING` | an agent works on it | watch with `ai-council agents`; `ai-council cancel <id>` stops it |
| `VALIDATING` | the checks run in a fresh sandbox checkout | wait; `ai-council cancel <id>` stops it |
| `REVIEWING` | checks passed and a review task is waiting or running | wait; `ai-council tasks --all` shows the review |
| `NEEDS_APPROVAL` | a person has to accept or reject the change | `ai-council approve <id>` or `ai-council reject <id>` |
| `NEEDS_HELP` | stopped: attempts used up, no progress, no agent, data rule, review failed | read `ai-council tasks <id>`, fix the cause, then `ai-council retry <id>` |
| `WAITING_MESSAGE` | waits for an answer from another agent | wait; after `message_wait` (default 3600 s) it continues; `msg send` writes |
| `WAITING_QUOTA` | a provider is paused or down, or waits for a reset or daily limit | see `ai-council quota`; wait for the time shown; `resume <provider>` if paused |
| `COMPLETED` | done and merged, or a read-only task finished | nothing; when the job is finished use `ai-council deliver <job>` |
| `FAILED` | deadline passed, a dependency failed, or a person rejected it | nothing; `retry` only works on `NEEDS_HELP` |
| `CANCELLED` | cancelled by a person | nothing |

`ai-council status` prints the jobs and lists the tasks in `NEEDS_HELP` and `NEEDS_APPROVAL` with their full reason.

## When a job is finished

If you agreed at the start that the result becomes a branch, the office makes it itself when the job is finished, also
after a restart: one new branch in your repository, nothing else changed, nothing pushed. If the branch name is taken,
the end of the job's id is added. The event `job.delivered` records the branch. If parts of the job are missing or the
branch cannot be made, the event `job.undelivered` says why. Then run `ai-council deliver <job>` yourself once the
cause is fixed. A job that changed nothing cannot be delivered.

## Doctor says PROBLEM

`ai-council doctor` prints `ok` or `PROBLEM` for each check and asks no model anything. It exits with 1 if any check is
`PROBLEM`.

- **sandbox**: tests in a sandbox that the home folder is hidden, the workspace is read-only and there is no network.
  On success the detail is `isolates files and network`. Otherwise it names a leak, or the sandbox is unavailable.
  Install the tools the detail names (`bwrap`, `systemd-run`, `prlimit`, `setpriv`) and make sure bubblewrap and the
  user systemd session work.
- **OpenCode**: looks for `opencode` on `PATH` or in `~/.opencode/bin/opencode`. Install it there if the detail says
  `not installed`.
- **a provider name** (`claude`, `codex`, `antigravity` when enabled): checks sandbox tools, the program and the login
  of the office. The detail names each problem. Run `ai-council login <program>` when it says the office is not logged
  in.
- **a provider key** (such as `planet-express key`): checks `api_key_file`, by default
  `~/.config/opencode/secrets/planet-express.key`. Put the key at that path if it does not exist. If the detail says
  `other users may read it`, run the `chmod 600 <path>` command that it prints.
- **GitHub**: runs when `github.enabled` is true or `gh` is installed. It needs the program `gh` and `gh auth login`.
  The detail says so; without GitHub jobs you can ignore this check.
- **database**: runs SQLite `PRAGMA quick_check`. If it is not `ok`, the file is damaged. Restore a copy, or move
  `state/council.db` and its `-wal` and `-shm` files aside to start empty. Moving it loses all history.
- **resources**: found too little room on this computer. The detail is `CPU load is N per core`,
  `only N MB memory available` or `only N MB disk space free`. Free CPU, memory or disk, or change the limits under
  `[concurrency]` in `config/local.toml`: `max_load_per_cpu` (1.5), `min_free_memory_mb` (4096) and
  `min_free_disk_mb` (10240).
- **inference**: always `ok`. It shows `concurrency.requests` (default 8) requests at once, and more while tokens per
  second hold up. Nothing to fix.
- **office**: shows `open` or `closed` and is always `ok`. If closed, start `ai-council serve` or `ai-council run ...`.

## Nothing happens

- **The office is closed.** `doctor` shows `office: closed`. Start `ai-council serve` to keep it open, or use
  `ai-council run ...` for one job. Until then, tasks stay in `READY` or another stored state.
- **The office is paused.** `ai-council pause` starts no new turns; running turns end normally. `ai-council status`
  prints `Office is paused.` and `ai-council run` refuses with the same reason. Go on with `ai-council resume`.
- **Kill switch.** `ai-council stop` sets the stop flag and kills every process in the `aicouncil.slice` systemd slice
  at once, also when the office hangs. `ai-council status` prints `Office is stopped.` Nothing runs until
  `ai-council resume`, which clears both stop and pause.
- **Resource pressure.** Before starting a turn the office checks three limits from `[concurrency]`: load average of
  one minute per core above `max_load_per_cpu` (default 1.5), available memory below `min_free_memory_mb` (default
  4096 MB), or free disk space at the installation root below `min_free_disk_mb` (default 10240 MB). When one fails
  no new turn starts; running turns continue. The office logs `starting nothing new: <reason>` and `doctor` shows
  `resources: PROBLEM` with that reason. Free the resource or change the limits in `config/local.toml`.
- **A provider is paused.** `ai-council pause <provider>` pauses one provider; `ai-council resume <provider>` brings
  it back. `ai-council quota` shows the state `paused` and the detail. Tasks that need it wait in `READY` or
  `WAITING_QUOTA`.
- **A provider is down.** `ai-council quota` shows `waiting`, the next try as `known` or `guess`, and the detail.
  Causes are quota, an unavailable service, an auth error from a turn, or the daily limit `max_per_day` (default 25
  turns in 24 hours for premium providers). The detail names the cause and, for the daily limit, says
  `our own limit of N turns in 24 hours is reached`. Tasks wait in `WAITING_QUOTA` with the reason shown by
  `ai-council tasks <id>`. Wait for the time shown, run `ai-council quota --refresh` to ask Codex and Antigravity what
  is left, or fix the login with `ai-council login <program>` and `ai-council doctor`. After a provider failure the
  wait starts at 60 s and doubles up to 3600 s; an unknown quota wait starts at 3600 s.

## A task fails its checks again and again

`ai-council tasks <task-id>` shows the contract, state, reason, dependencies, every attempt with outcome and detail,
the last validation, and the path of the artifacts. The output of a check is not a separate file: the report in the
database holds the violations and, for the first failed command, its exit code and the last 4000 characters of its
output. A timeout adds `[stopped after <n>s]`. Checks stop at the first failed command.

The folder `artifacts/<job>/<task>/<attempt>/` holds `prompt.md` sent to the agent, `result.md` its answer, `turn.log`
its log, and `change.patch` when a change was staged. Calls to Claude, Codex and Gemini write one log per call as
`turn.<n>.log`.

After a turn on a writing task, the gate commits the change if it is allowed and runs the checks in a fresh checkout
in a sandbox without your home folder, with the job's `--tools` folders and the toolchains found in your home folder.
Package managers can download from the registries in `[packages]` (see [architecture](architecture.md)). Each check
has its own timeout (default 600 s). A rule violation also fails the task, for example a forbidden path, a changed
acceptance test, a key, nothing changed, conflict markers or a missing required file.

On failure the task goes back to `READY` with reason `validation failed: ...`. For a writing task the same agent
continues its session, and the prompt says `Your last attempt was not accepted. Fix the cause:` followed by the
report. The office compares the changed tree and the failure text, ignoring hex numbers, durations and `/tmp` paths.
If the same failure comes twice in a row, it stops early with `no progress: ...` in `NEEDS_HELP`. Otherwise it retries
up to `budget.max_attempts` (default 3, at most 10), then moves to `NEEDS_HELP` with `after N attempts: ...`. A
review that asks for changes sends the request to the agent and retries too. In automatic mode a `changes` verdict of
a peer counts only once; if it asks for changes again, a senior agent decides. If no senior agent can decide, the
checks decide and the office records `task.remarks`. Other failed turns retry after 15 s, 60 s, 240 s and so on.
Review, plan, advice and judge turns have no memory, so any suitable agent can continue them.

In balanced and quality modes, a writing task in `NEEDS_HELP` with a reason starting `after ` or `no progress` gets one
advice turn from a senior agent with a different model, when one may see the task. If the advice says a person must
decide, the task stays in `NEEDS_HELP`. Otherwise it starts over with reason `a senior agent gave advice`. In economy
mode there is no advice.

In automatic mode, a task in `NEEDS_HELP` with such a reason goes on after the advice. A senior agent with a different
model may write the change itself, at most twice in a row by different agents; the office records `task.rescued`. If
no senior agent may see the task or the task changes no files, a colleague starts over, at most twice
(`task.restarted`); an objective for which nobody finds a plan is then done as one task. Only after that does the task
wait for you. Everything that does not depend on the task goes on meanwhile. If a review that is needed cannot
happen, a peer reviews instead and in the end the checks count; the office records `task.unreviewed`. The report
lists these events under "Without you".

For a task in `NEEDS_HELP`, fix the cause (the environment, a missing tool, the provider, a wrong check in a new job),
then run `ai-council retry <task-id>`. It sets the task to `READY` with a fresh budget: attempts are 0 and earlier
usage stays in the records without counting. The reason becomes `tried again by a person`. `retry` works only in
`NEEDS_HELP`; otherwise it prints an error saying the task is in another state. `ai-council cancel <task-id>` ends
one task, and `ai-council cancel <job-id>` ends the whole job.

## A check cannot reach a registry

A check that fails while a registry does not answer is repeated after 15 seconds, then 1, 5, 15 and 30 minutes. Only
then it counts as failed. What to look at:

- Is there internet on this computer? Check that `[packages]` is not switched off in `config/local.toml`.
- Some registries block an address for a day after too many requests. Their answer has the header `retry-after`; wait
  until that time.
- Look at the log of the office for `cannot be reached`; it names the registry.
- Git dependencies (for example from github.com) and private registries cannot be downloaded.
- Java needs a JDK and Maven or Gradle installed on the computer.

## After a crash or a power cut

Start the office again with `ai-council serve` or `ai-council run ...`. At start it cleans up by itself:

- it kills every sandbox process in the `aicouncil.slice` slice;
- for active and paused jobs it removes leftover git lock files and worktrees that git locked while creating them, and
  puts files back to the last commit of the worker if git was killed while it updated them;
- it marks unfinished attempts `interrupted`, moves their tasks from `RUNNING` or `VALIDATING` to `READY` with reason
  `interrupted while <STATE>`, and counts an interruption. After more than 5 interruptions a task moves to `NEEDS_HELP`;
- a writing task interrupted while `VALIDATING` goes to `READY` and continues with the checks;
- it deletes and recreates `state/run`, clears the `pressure` flag and gauges; flags and provider wait times stay in
  the database.

The database is the only truth. Every change is a SQLite transaction in WAL mode with `synchronous = FULL`, so
committed state survives a crash. Pending tasks, the paused and stop flags, and provider waits are read again from it.
A planned end with Ctrl-C or `ai-council stop` does not count as an interruption: shutdown puts running tasks back to
`READY`.

After a crash, run `ai-council doctor` to check the database and the sandbox, then `ai-council status`. If the office
was stopped before the crash, `ai-council resume` clears it. If a task is in `NEEDS_HELP` because of interruptions,
read `ai-council tasks <id>` and run `ai-council retry <id>`. Do not delete files to fix a crash.
