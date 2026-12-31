# 16. Folders to read next to the project

Date: 2026-12-29. State: accepted.

**Context.** Much of the work is porting: a program in one language becomes one in another. Agents only see the last
commit of the project's own repository, so the original was missing. `--tools` could show it to juniors and checks, but
not to senior agents, who see no folders (ADR 9), and they make the plan.

**Decision.** `--reference <folder>`, for `run` and `start`, repeatable. When a job starts, the office copies the folder
to `.worktrees/<job>/references/<name>`. Everybody in the job sees that copy as `/references/<name>`:

- juniors and checks as a read-only folder in the sandbox,
- senior agents by asking for files in `need_files`, as for files of the project; for a big reference they first see its
  folders and can ask for the list of files in one,
- the model of the talk as a list of files, with the contents of all if they have at most 200,000 characters, else
  only with README and the like. It is told to say nothing about code that it does not see: in a first trial it knew
  only the names of the files and invented a rule of the original,
- not the agent that judges a pull request, because its words appear on GitHub.

Of a git repository only what git follows is copied, as it is on the disk; if git follows nothing there, what it does not
ignore. From other folders caches are left out. Files that can hold secrets, files with keys, links and files over 5 MB
are left out as well, and the command says which. Folders with logins, the office's own `state/` and folders with more
than 20,000 files or 500 MB are refused.

**Why a copy.** What is left out cannot be found by anybody, whichever way they look. A folder shown directly would have
to be checked again in the sandbox and in every question of a senior agent. It also stays the same for the whole job, and
the sandbox learns nothing about where it came from.

**Consequence.** Whoever may see the project may see its references: with `external_allowed` also Claude, Codex and
Gemini. The reference is not part of the result, but agents write new code after it, so with `--github` its ideas and
parts of its text can end up there. The project must not depend on the folder, because it exists only in the office. The
prompt says so, and that results of the original belong into the project as test data if tests compare with it. A senior
agent reads at most 200,000 characters in one task, so of a large original it sees only a part; juniors can read all of
it.
