# Guide: working with the office

For installation and a quick overview, see the [README](../README.md).

## Start with a talk

```sh
cd ~/source/my-project
ai-council start
```

`start` looks in the current folder, or in `--repo <folder>`. It asks two things once per project and remembers the
answers:

- Who may see the code? `1` FHNW and Claude, Codex and Gemini (which plan, help and review), or `2` only FHNW.
- What happens with the result? `1` a new branch in this repository, `2` nothing now (you take it with `deliver`),
  or `3` a pull request on GitHub, which a senior agent may merge. Answer `3` is only offered with `1`. Then it asks
  whether GitHub Copilot shall review it first.
- `--ask-again` asks these questions again and replaces the remembered answers.

Only what is committed is looked at and worked on, in a clone of the last commit. Then a model of Planet Express asks
up to two rounds of at most five questions about the wish, each with a suggestion. Enter accepts the suggestion, and
`go` ends the questions. Without a wish as arguments, it asks what shall be done first.

The model writes an outline: the objective, the specification, what may be changed, the checks and the criteria. It
shows the outline. Enter starts the work, any other text asks for a correction and shows a new outline, and `stop`
starts nothing.

For the result: `1` the office makes a new branch in your repository when the job is finished; `2` it does nothing and
`ai-council deliver <job>` takes it later; `3` it opens a pull request on GitHub.

Other options: `--mode` sets the mode as in `run`, `--document <id>` lets the juniors read a document from the
library, `--tools <folder>` shows a folder read-only to agents and checks (a `.venv` in the repository is found by
`start`, and Rust from rustup, Haskell from ghcup and uv in your home folder are found without it), `--deadline 8h`
stops the job after that time, and `--submit-only` leaves the work to a running `serve`.

## Porting a program

Agents see only the last commit of the project they work on. To let them read another program as well, name its folder:

```sh
cd ~/source/my-port
ai-council start --reference ~/source/old-program "Port old-program to Rust"
```

The job gets a copy, which juniors, senior agents and checks can read as `/references/old-program` and nobody can change.
The option can be repeated. Whoever may see your project may see the copy: with the first answer about the code also
Claude, Codex and Gemini. It never becomes part of the result, so you need not commit it anywhere.

Of a git repository only the files that git follows are copied, with their present content. Files that can hold secrets,
such as `.env`, files with a key in them, links and files over 5 MB are left out; the command names them. See
[decision 16](adr/0016-references.md).

For a new project, make a folder, run `git init`, commit a README, and then run `start`.

## A first job

```sh
ai-council run --repo ~/source/my-project --data local_only \
    --path 'src/**' --check 'python -m pytest -q' \
    "Add a --verbose flag to the report command"
```

`--repo` is cloned and never changed. `--data local_only` keeps code from Anthropic, OpenAI and Google. If pytest is in
the project virtualenv, add `--tools ~/source/my-project/.venv`; that folder is read-only and its programs are on `PATH`.

Then:

1. The office creates job `j-...` with one task, key `main`, clones into `.worktrees/<job>/`, and starts.
2. An agent edits the copy. Each `--check` runs on a fresh checkout in a sandbox without your home folder. Package
   managers can download from the registries in `[packages]` (see [architecture](architecture.md)); nothing else of
   the internet can be reached.
3. Passing work is committed and reviewed if needed. It is merged into the job branch when allowed.
4. `run` ends when nothing is left to do without you.

Look at:

- `status`: jobs, task counts, and "Needs a person:" with ids and reasons.
- `tasks`, `tasks --all`, `tasks <task-id>`: open tasks, ended tasks and details.
- `msg read`, `decisions`, `report --since 2d`: messages, decisions, Markdown summary.
- `office`: the same live in the terminal, until Ctrl-C.
- `web`, `web --open`, `serve`: web page address, browser, or an office kept open for several jobs.
- `artifacts/<job>/<task>/<attempt>/`: `prompt.md`, `turn.log`, `result.md` and `change.patch`.

When the job is `FINISHED`, take it with `ai-council deliver <job>`.
It adds a new branch to your repository; `--branch <name>` names it and `--push` pushes it to `origin`.
The pull request text is in `artifacts/<job>/pull-request.md`. A job that changed nothing cannot be delivered.

## Say clearly what you want

An objective is the sentence passed to `run` or the `objective` field in a task. It is required, holds up to 4000
characters, and should name the concrete change in one sentence. A specification is the text from `--spec FILE` or
`specification` in a task, up to 60,000 characters. A good one says what behavior must be true, including edge
cases and errors; names of functions, commands, files and formats; what must not change; and how to check it.

Example objective: `Add a --quiet flag that hides progress messages.`
Example `spec.txt`: `When --quiet is passed, print only errors. Exit codes stay the same. Update the help text.`

Why these options matter:

- `--check 'python -m pytest -q'`: command that must exit 0. Repeat for more commands. Checks run at the repository
  root in a fresh checkout, without your home folder; package managers can download from `[packages]`. Default timeout
  is 600 seconds. In `tasks.toml` a validation entry can also set `must_match = "..."`, a regex the output must
  contain.
- `--path 'src/**'`: glob of paths the task may change. Default `**`; repeat for more globs. Paths must be relative
  and inside the repository; absolute paths and `..` are rejected. Other changes fail validation.
- `--acceptance 'tests/**'`: globs of tests the task must not change; repeat as needed. A change touching one fails
  validation. It protects tests; `--check` decides whether they run and pass.

Protected files such as `AGENTS.md` and files under `.github/` cannot be changed. Test or build configuration files
need their exact path in `--path` and trigger a review. One command with all three:

```sh
ai-council run --repo ~/source/my-project --data local_only \
    --spec spec.txt --path 'src/**' --path 'tests/**' --acceptance 'tests/test_cli.py' \
    --check 'python -m pytest -q' \
    "Add a --quiet flag that hides progress messages."
```

If what you want is in a PDF file, let the juniors read it. `read` takes it into the library and prints its id:

```sh
ai-council read exercise.pdf
ai-council run --repo ~/source/my-project --data local_only --document <id> \
    --path 'src/**' --check 'python -m pytest -q' "Solve exercise 3 of the document"
```

Claude, Codex and Gemini never get the document itself. With `--data external_allowed` they can see what a junior wrote
from it into the code.

## Several tasks with dependencies

Each `[[tasks]]` entry has `key`, optional `depends_on` and `priority`, and a `contract`. This file has two tasks;
`docs` waits for `api`:

```toml
[[tasks]]
key = "api"
priority = 10
contract = { objective = "Add discount API", permitted_paths = ["src/**"], validation = [{ run = "pytest -q" }] }

[[tasks]]
key = "docs"
depends_on = ["api"]
contract = { objective = "Document the API", kind = "document", role = "documentation_specialist" }
```

Run it with `ai-council run --repo ~/source/my-project --data local_only --tasks tasks.toml`.

- With `--tasks`, do not pass an objective, `--spec`, `--path`, `--check`, `--acceptance`, `--plan` or `--type`.
  The error says "with --tasks everything about the tasks belongs into that file".
- Job options such as `--mode`, `--tools`, `--reference`, `--project` and `--deadline` still apply to the whole job.
- Keys must be unique and match `[A-Za-z0-9_.-]{1,60}`. Unknown and circular dependencies are rejected before start.
- A task with `depends_on` waits in `WAITING_DEPENDENCY` until its dependencies are `COMPLETED`. If one is `FAILED`
  or `CANCELLED`, the waiting task becomes `FAILED` with a reason naming it. The file allows 1 to 200 tasks.

## Decide

Two task states need a person: `NEEDS_HELP` and `NEEDS_APPROVAL`. `status` lists them under "Needs a person:" with
the reason; `report --since ...` lists them under "Needs you" with a command.

- `NEEDS_HELP`: the task cannot go on by itself: no available agent for the role, a data policy, used up attempts,
  repeated failures with no progress, or too many interruptions. Outside automatic mode, a senior agent may give advice
  once in some modes; otherwise or afterwards it waits for you. In automatic mode a stuck task waits
  for you only after the ladder: advice, two senior agents that write the change, or two colleagues who start over. The
  rest of the job goes on meanwhile. `tasks <task-id>` shows the reason and attempts.
- `NEEDS_APPROVAL`: the task waits for your decision, for example because a review is unavailable or incomplete, or
  the mode asks a person to accept a reviewed change.

Commands:

- `approve <task-id>`: only in `NEEDS_APPROVAL`. If the task has a validated commit, the office tries to merge it into
  the job branch and complete the task. Without a commit, the task returns to `READY`.
- `reject <task-id>`: only in `NEEDS_APPROVAL`. The task becomes `FAILED` with reason "rejected by a person".
- `retry <task-id>`: only in `NEEDS_HELP`. It starts over in `READY` with a fresh budget and reason "tried again by a
  person"; earlier attempts stay in the records.
- `cancel <id>`: a job id (`j-...`) or a task id (`t-...`). A task becomes `CANCELLED` with reason "cancelled by a
  person". Cancelling a job cancels its open tasks and marks the job `CANCELLED`; an open pull request is closed or
  handed to you.

`approve` and `reject` are applied by the office on its next tick; start `serve` or run a job if it is not running.
On the wrong state, `approve`, `reject` and `retry` print an error naming the current state, such as
`<id> is NEEDS_HELP, not NEEDS_APPROVAL`.

## Leave it alone for a night

- `--deadline 8h` on `run` stops the job after that time. Use a number plus `m`, `h` or `d`: `90m`, `8h`, `2d`.
  Open tasks then become `FAILED` with reason "deadline passed". Bad input prints "not a time span" and an example.
- `serve` keeps the office open for several jobs until Ctrl-C and shows the web page. Open work continues next time.
- With `serve` open, `run` submits and returns with "The office is already open and takes it from here.".
  Without it, `run --submit-only` submits and prints "Start the office with `ai-council serve`.".
- `report --since 2d` prints Markdown for that span; default `--since` is `24h`, using the same forms. "Needs you"
  always appears and says "Nothing." when nothing waits, followed by job sections, Providers and Used. A job section
  has a part "Without you" when the office decided something alone.
- `keep_awake` is under `[computer]` in `config/default.toml`, default `true`. While agents work on mains power, the
  office uses `systemd-inhibit` to stop idle sleep. It takes no lock on battery. Closing the lid or suspending by hand
  still works. A computer with no battery counts as on mains. If `systemd-inhibit` is missing, it logs a warning.
- `pause` starts no new turns; `stop` ends all agents and builds at once; `resume` undoes both. Ctrl-C during `run`
  pauses the work; `serve` continues it.

## Settings of your own

`config/local.toml` is optional and is merged over `config/default.toml`; omitted keys keep their defaults.
Three examples:

```toml
mode = "economy"  # default mode for jobs without --mode

[concurrency]  # less load on a small computer
requests = 4
builds = 2

[computer]  # no keep-awake lock; remove old workspaces after 30 days
keep_awake = false
keep_days = 30
```

- `mode` must be a key in `[modes]`, such as `automatic`, `economy`, `balanced` or `quality`. A mode under `[modes]`
  in `config/local.toml` has the fields of the modes in `config/default.toml`.
- `requests` must be at least 1; `builds` is between 1 and 32.
- `keep_days` must be greater than 0. A finished job with merged work stays until you deliver it, its pull request is
  merged or closed, or you cancel it.

A new agent is a file in `agents/`; its name without `.toml` is the id. `agents/mira.toml`:

```toml
role = "junior_tester"
provider = "planet-express"
model = "dsv41-flash"
can_write = true
elastic = true
responsibilities = "Write tests from the specification. Cover edge cases and errors."
tools = ["read", "edit", "shell"]
```

- The id must match `[a-z][a-z0-9-]{1,40}`: start with a lowercase letter, then lowercase letters, digits or hyphens.
- `role` must be a role from `src/models.rs`, such as `junior_developer`, `junior_tester`,
  `junior_explorer` or `documentation_specialist`.
- `provider` must exist in the config; `model` must be in that provider's `models` list when it is not empty.
  `planet-express` lists `dsv41-flash`.
- `responsibilities` is required. `tools` defaults to an empty list.
- `can_write` defaults to `false`; set `true` to change files. `elastic` defaults to `false`; with `true`, copies
  such as `mira-2` may run while the agent is busy (for providers without fixed turns, such as `planet-express`).
- `turn_timeout` defaults to `1800` seconds (10 to 14400). `effort` is optional.

Run `ai-council agents` to see configured agents, their roles, providers, models and current tasks.
