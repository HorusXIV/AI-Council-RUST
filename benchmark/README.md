# Benchmark tasks

Each folder in `tasks/` is one small piece of real work with an answer that can be checked by a program.

- `task.toml`: `title`, `kind` (`feature`, `fix`, `refactor`, `tests`, `performance` or `security`), `difficulty`
  (`easy`, `medium` or `hard`), `objective` (one sentence), `specification` (everything somebody needs to know), `paths`
  (what may be changed) and `check` (the command that the one who works on it can run).
- `repo/`: the project as it is at the start. Its own checks may fail only if the task is to fix that.
- `hidden/`: the tests that decide. Whoever works on the task never sees them. They only ask for what the
  specification says.
- `solution/`: files that are copied over `repo/` and solve the task, to prove that it can be solved.

`sh scripts/check_benchmark.sh [TASK ...]` checks that the hidden tests fail before and pass after the solution.
It runs `cargo test --test it_benchmark_tasks`. Only the Python standard library and pytest are available.

## Comparing ways to work

```sh
ai-council benchmark --repeat 3                 # every task three times in each way that needs no premium agent
ai-council benchmark --setup planned --task toc-from-markdown
ai-council benchmark --report                   # only the table with the results so far
```

| Way | What it is |
|---|---|
| `junior` | One FHNW junior alone, with one try. It can run the checks of the task as often as it likes. |
| `office` | Juniors who may ask each other, check each other's work and get three tries. |
| `planned` | A premium agent plans and helps once if a junior is stuck, juniors do the work. Uses your subscription. |

- It runs in an office of its own (`state/bench`), so nothing of it mixes with your jobs. The results are in
  `artifacts/benchmark/results.jsonl`. After an interruption the same command goes on with what is missing.
- A task is solved if the office took the work for finished and the tests that nobody saw pass on it, in the sandbox.
- If a provider is down or the office makes a mistake of its own, the run is not counted at all.
- The time contains waiting for a free place, because several tasks run side by side (`--at-once`, 8 by default). The
  ways take turns, so a slow hour hits all of them. Compare times only within one benchmark.
- With 20 tasks a difference has to be large to mean something. The table shows the range in which the real rate
  probably is; as long as the ranges overlap, nothing is certain.

Still missing: a premium agent that does the work alone.
