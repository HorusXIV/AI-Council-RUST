# 10. A senior agent decides about pull requests, once

**Decision.** With `run --github`, a finished job becomes a pull request on GitHub. Juniors have done the work, and its
checks and reviews have passed. With `--copilot`, Copilot reviews it first. Then one senior agent (Claude or Codex)
answers one form: is each comment of Copilot valid, what has to be corrected, and is it merged. Corrections are a task
for a junior; after them it is merged without asking again, unless the senior agent wants to see them. There are at most
two such decisions. Both switches are off by default and need `--data external_allowed`.

**Why.** The premium subscriptions are the scarce part. Everything except the one decision is waiting, asking GitHub, or
work for juniors, which costs nothing. The question goes to the subscription that is used up less. Copilot is asked for
its cheapest kind of review (`review_effort = "lite"`); if that is not possible, the senior agent decides without it
rather than paying for a more expensive one.

**Who merges.** Only a senior agent can lead to a merge, never a junior. A person takes over, on GitHub, if no senior
agent may see the project, if a person asked for changes, if checks on GitHub fail, if there is a conflict, if somebody
else pushed to the branch, if tasks were not finished, or if the senior agent says so. The office notices what the
person does there. The decision is written down as a comment, and the merge says `Reviewed-by`. GitHub does not count
this as an approving review, because the office uses the person's own account. A branch rule that requires one therefore
leaves the merge to the person.

**How it is kept safe.** GitHub is only reached through the official `gh` program with the person's login, from an empty
folder. Agents never see this login. The branch is pushed straight from the office's clone: the person's repository only
lends its settings and stays as it is. The address of `origin` has to lead to github.com itself: one with a login in it
is refused, because other users of the computer could read it, and so is one that the git settings turn into another.
GitHub is asked whether it has the commit from which a job starts, before the work, before each push and before the
merge, so commits of the person are never published and history that somebody took back does not return. A change with a key in it or next to it is not sent at all, even if a later commit takes
it back; a person decides. Keys are also cut out of all texts and names, and in text of agents `@name` and `#1` are made
harmless.

Only what GitHub itself marks as a review of Copilot counts as one. The senior agent needs to say something about each
of its comments, and it gets all of the question or none: only files of the change can be left out, and they are named.
Before anything is sent, the office looks again: the job is not cancelled, all of its work may leave this computer, and
the pull request still has our commit and goes where it was meant to go. The merge names the exact commit that was judged
or corrected, so nothing newer can slip in. A branch is only deleted if it still ends with this commit.

**Consequence.** The state of each pull request is a row in the database, and every step first looks at what is already
there, so a crash at any point leads to no second pull request, no second premium question and no second paid review. If
the answer to the request for a review gets lost, nobody knows whether Copilot was asked; then the office waits as usual
and goes on without a review if none comes. While the network or GitHub is down, it tries again for about an hour.
