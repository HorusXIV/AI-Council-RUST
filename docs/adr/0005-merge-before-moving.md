# 5. Merges are checked before the integration branch moves

**Decision.** A validated commit is merged in a scratch checkout. If the branch contains work that the commit was not
tested with, the checks run again on the result. Only then does the branch move, with a compare-and-swap.

**Why.** Two changes can each pass and fail together. Dependent tasks start from the integration branch, so it must
never contain something unchecked, not even for a moment or after a crash.

**Consequence.** Checks run twice when tasks finish at the same time. The author repairs conflicts in its own worktree.
