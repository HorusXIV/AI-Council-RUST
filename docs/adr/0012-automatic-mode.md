# 12. The office works on its own, and a person is the last resort

Date: 2026-12-29. State: accepted.

**Decision.** `automatic` is the default mode. The person says at the start what they want; after that the office goes
on as long as it can. Juniors still do nearly all of the work. On timeouts, the office checks whether the worktree
changed: 0 edits trigger a nudge to stop reading and start writing without extending the timeout, while edits extend
the timeout `1.5×` (up to 3600 s). When a task is stuck, the office climbs a ladder:

1. a senior agent gives advice (seeing full attempt history, worktree progress and rejected review findings), and the
   junior tries again; if the task is simply too large for one junior, that senior may split it into 2–8 smaller
   subtasks (atomically rewiring downstream dependencies and preserving human checks); on timeout escalations, the
   senior may grant a fresh attempt budget up to `extensions` times (default 2) when the junior was making progress, or
   set `take_over` to skip directly to a senior rescue;
2. a senior agent writes the change itself, at most two different ones after each other (a rescue cancelled by a person
   does not consume a slot, and a rescuing senior may also hand a progressing task back to the junior via
   `continue_junior`);
3. if no senior agent may see the project, or the task changes no files, a colleague starts over, at most twice; an
   objective for which nobody finds a plan is then done as one task;
4. only then the task waits for the person. Everything that does not depend on it goes on.

**Mid-job replanning.** Changing an active job's plan (via `ai-council replan <job> "..."` or concrete ideas noted by
the free post-coffee scout) requires two independent senior models/providers to agree (`REPLAN` then `REPLAN_REVIEW`).
Running and completed tasks are never touched.

**Reviews.** A peer may send a change back once. If it asks for changes again, a senior agent decides who is right. If a
review that is needed cannot happen, because every subscription is used up or may not see the project, a peer reviews
instead, and in the end the checks count, which have passed.

**Why.** In the benchmark, two of the three tasks that the office did not finish were stuck between a junior and a
strict reviewer. A person who has to answer such questions cannot leave the office alone.

**What a senior agent may change.** It answers in writing, as always (decision 9), with whole files or replacements of
exact text. The office puts them into the workspace of the task: only below the permitted paths, never through links,
all of it or nothing (`security/writing.rs`). The result has to pass the same checks and gets a review like the change
of a junior, but not by the same model. A check that came from the plan may be corrected, because plans can be wrong.
The commands and the acceptance tests of the person stay as they are.

**What stays with the person.** Who may see the code, whether something goes to GitHub, whether the result gets into the
repository, and everything about keys, logins and money. The office never decides any of that on its own.

**Consequence.** Changes of high risk can get into the result with less than a senior review. That is only the office's
own copy of the project: the pull request still needs a senior agent (decision 10), and a branch in the repository needs
the person. The report lists under "Without you" what was decided like this. Who wants to be asked instead uses
`--mode balanced` or `quality`.
