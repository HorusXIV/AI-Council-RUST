# AI-Council

An office of AI coding agents that work on a copy of your repository, ask each other for help, check each other's work
and leave you a branch. Scheduling, checks and permissions are ordinary software, not model decisions.

State: junior agents (OpenCode with FHNW's Planet Express), the web page, Claude, Codex and Gemini as consultants, and
pull requests on GitHub work. The consultants are off until you switch them on.

The program is one Rust crate (`ai-council-rs` in `Cargo.toml`, library `ai_council`, binary `ai-council`). Python is
used only by the scripts that run inside a sandbox (`src/ai_council/sandbox_files/entry.py`).

More: [how to work with it](docs/guide.md), [what to do when something is wrong](docs/operations.md), [how it works
inside](docs/architecture.md), [why it is built like this](docs/adr/).

## Build, test and install

Dependencies are the crates in `Cargo.toml` and `Cargo.lock`.

```sh
cargo build --release                    # binary at target/release/ai-council
cargo test                               # Rust unit and integration tests
node --test tests/web/*.test.mjs         # web tests
sh scripts/check.sh                      # build and all tests
cargo install --path .                   # installs `ai-council` into ~/.cargo/bin
```

`sh scripts/check.sh` runs `cargo build`, `cargo test` and `node --test tests/web/*.test.mjs`, and fails if any of
them fails.

## Start

```sh
ai-council doctor                     # checks the installation, asks no model anything
cd ~/source/my-project
ai-council start                      # a few questions, then it works alone
```

Without installing, use `cargo run --quiet --` in place of `ai-council`.

`start` asks who may see the code and what happens with the result, once per project, then a few questions about your
wish. Enter accepts a suggestion, and `go` ends the questions. Afterwards the office works alone until it is done.

Or say everything in one command:

```sh
ai-council run --repo ~/source/my-project --data local_only \
    --tools ~/source/my-project/.venv --path 'src/**' --check 'PYTHONPATH=src pytest -q' \
    "Implement the requested feature"
```

- `--data local_only` keeps the code away from Anthropic, OpenAI and Google; `external_allowed` permits them.
- `--check` commands decide whether work is accepted. They run in a sandbox without your home folder. Package managers
  can download from the official registries in `[packages]` of `config/default.toml`; nothing else of the internet can
  be reached. `enabled = false` under `[packages]` in `config/local.toml` switches this off.
  See [how it works](docs/architecture.md).
- `--tools` shows a folder of yours read-only in the sandbox, here the virtualenv with pytest in it. Rust from rustup,
  Haskell from ghcup and uv in your home folder are found without it, and `start` finds a `.venv`.
- `--reference ~/source/old-program` lets everybody in the job read a copy of another folder, such as a program that is
  to be ported. Of a git repository only what git follows is copied. It works with `start`, too.
- While agents work, the computer does not fall asleep by itself, unless it runs on battery (`keep_awake` in
  `config/default.toml`). Closing the lid still suspends it.
- Clones of jobs that ended two weeks ago are removed (`keep_days`), but never a result that you have neither delivered
  nor merged nor cancelled.
- `--risk low` merges after the checks, `medium` (default) after a review by another agent, `high` after a review by a
  premium agent (Claude, Codex or Gemini). If they are off, may not see the project or cannot see the whole change,
  `high` waits for you, except in automatic mode, where the next best review counts.

`--mode` says how much a job may cost and how much the office decides without you. What is checked and who may see the
code is the same in every mode:

| | `automatic` (default) | `economy` | `balanced` | `quality` |
|---|---|---|---|---|
| low risk | checks | checks | checks | and another agent |
| medium risk | and another agent | and another agent | and another agent | and a premium agent |
| high risk | and a premium agent, or the next best | and a premium agent | and a premium agent | and a premium agent, then you |
| a junior is stuck | a senior helps, then writes it; you only if that fails | you | a senior helps once, then you | a senior helps once, then you |

`automatic` also lets an architect plan first. `--no-plan` turns that off; `--plan` turns it on in the other modes.
`ai-council report` lists under "Without you" what was decided alone.
See [decision 12](docs/adr/0012-automatic-mode.md).

The agents work on a copy. When a job is finished, take the result as a new branch such as `feat/discount-codes`:

```sh
ai-council deliver <job>          # adds the branch to your repository, changes nothing else
ai-council deliver <job> --push   # also pushes it to origin, ready for a pull request
```

The text for the pull request is in `artifacts/<job>/pull-request.md`. Merging into `main` is up to you, and git shows
only your name.

## GitHub

Two switches bring a project to GitHub; both are off by default and need `--data external_allowed`. Set them for a
single job, or for all of them under `[github]` in `config/local.toml`; then `--no-github` is the exception for a single
job.

- `run --github`: the result becomes a pull request. Agents are the authors of their commits, a senior agent decides
  about the merge, and juniors do the corrections it asks for. Without a senior agent (see below), you decide on GitHub.
- `run --github --copilot`: GitHub Copilot reviews first, with its cheapest effort (`review_effort`), and the senior
  agent decides which of its comments are valid. This uses the Copilot allowance of your account.

It needs the official GitHub program: `sudo apt install gh`, then `gh auth login`. `ai-council doctor` checks the login.
The remote `origin` has to lead to github.com, without a password in its address, and your last commit has to be there
already: [what else is checked](docs/adr/0010-pull-requests.md).

## Claude, Codex and Gemini

They are off until you switch them on in `config/local.toml` (`[providers.claude]`, `enabled = true`; the others are
`codex` and `antigravity`). They only see projects started with `--data external_allowed`, and nothing of a job in which
a single task is stricter.

The office needs a login of its own, once for each: `ai-council login claude`, `ai-council login codex` and
`ai-council login antigravity` (Gemini: open the address that it prints and paste the code). It is kept in
`state/logins/`; the office never sees or changes yours, nor the keyring of the desktop. Both use the same subscription.

What it costs: before every call the office asks the program itself, without using anything up. Codex and Gemini have to
say how much of the plan is left, Claude that it is logged in with a subscription and not with an API key; otherwise
there is no call. How much is left Claude says only in its answers. The first call after a pause can therefore reach the
limit of the plan; if you have allowed paid extra usage in your Claude account, that one call can use it before the
office stops. Switch extra usage off there if you do not want that.

- `ai-council run --plan "..."` lets the architect split an objective into tasks for the juniors first.
- Tasks with `--risk high` are reviewed by a premium agent before they are merged. Keys and files with passwords are
  never sent; a change with a key in or next to it waits for you.
- If a junior is stuck, a senior explains once what to do. In automatic mode seniors then also write the change
  themselves if needed. Only after that the task waits for you.
- `ai-council quota --refresh` shows what is left of the subscriptions.

They get text and answer in writing, without tools or access to files:
[why](docs/adr/0009-premium-agents-in-writing.md).

## Documents

```sh
ai-council read script.pdf scan.pdf   # takes them into a library on this computer
ai-council find "gradient descent"    # tells the document and the page
ai-council ask "Why does gradient descent need a step size?"
ai-council documents <id> --page 3    # shows the text of a page
```

Text that a PDF contains is taken from it. Only scanned pages and pages with large pictures are read by the OCR model of
Planet Express, and only when `fhnw_allowed` in the configuration is true; otherwise, nothing leaves this computer.
Text that was read from a picture is marked, because it can contain mistakes. `ask` looks up the pages that fit the
question, sends them to a model of Planet Express and prints its answer with the pages it names; check them, because
the model can be wrong. With `--document <id>` it reads a whole document instead. PDF files need
`sudo apt install poppler-utils`: [why it works like this](docs/adr/0011-documents.md).

## Does it help?

`ai-council benchmark` lets different ways of working solve the same twenty small tasks and compares how many they
solve, in which time and with how much help: [how it works](benchmark/README.md).

## Watch and steer

| Command | |
|---|---|
| `status`, `tasks`, `tasks <id>` | what happens, and what needs you |
| `office` | the whole office in the terminal, live, until Ctrl-C |
| `report`, `report --since 2d` | what happened in the last 24 hours or since then, and what needs you, as Markdown |
| `agents`, `msg read`, `decisions`, `quota` | who does what, what they say, what was decided and used |
| `approve`, `reject`, `retry`, `cancel <id>` | decide about a task |
| `msg send --to ada --task <id> "..."` | tell an agent something |
| `pause`, `stop`, `resume` | start nothing new; end everything at once; go on |
| `serve` | keep the office open for several jobs |

Several tasks with dependencies: `run --tasks tasks.toml`, with one `[[tasks]]` entry each (`key`, `depends_on`,
`contract`; the fields of a contract are in `src/models.rs`).

Personal settings belong into `config/local.toml`, agents into `agents/<name>.toml`, and always-available skills into
`skills/<id>/SKILL.md` (bundled by default: `ponytail`, `scientific-writing` and `stop-slop`; see
[decision 14](docs/adr/0014-bundled-skills.md)).
