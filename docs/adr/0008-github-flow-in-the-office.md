# 8. The office works with GitHub Flow and Conventional Commits

**Decision.** Every task has its own branch, is checked and reviewed there, and reaches the integration branch of its job
only through a merge. Commits and branches are named by rules in `conventions.rs`: `feat: add discount codes`,
`feat/add-discount-codes`. `ai-council deliver <job>` puts the result into the person's repository as one new branch and
writes the text of the pull request. Only with `--push` does the branch also go to `origin`.

**Who is named.** Commits belong to the person: their name for this repository is read when a job starts, and no text in
git mentions an agent. Only a job with `--github` names the agents, as in an office: the one who did a task is the author
of its commit (`Ada (dsv41-flash) <ada@ai-council.invalid>`), the person is the committer, and merges say
`Reviewed-by`. The ending `.invalid` can never belong to anybody, so no account on GitHub is linked by mistake. The
switch needs `--data external_allowed`; its default is `github.enabled` in the configuration, which is off.

**Why.** People already know this way of working, and the history stays readable. Names come from the contract and the
changed files instead of from a model, so that they are right even if an agent forgets the convention.

**Consequence.** No agent can push. Without `--github`, nothing is ever merged into the person's `main` by this program:
the person decides about the pull request. ADR 10 says what `--github` changes. Caches never become part of a change; keys and files over 5 MB send a task back. Pushing
runs without git hooks, because a hook could be part of the change. The person's own login is used only for this.
