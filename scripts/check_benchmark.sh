#!/usr/bin/env bash
# Checks the benchmark tasks: the hidden tests have to fail before the solution and pass with it.
set -u

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname "$here")
tasks="$root/benchmark/tasks"

python=
for candidate in python3 python; do
    if command -v "$candidate" >/dev/null 2>&1 && "$candidate" -m pytest --version >/dev/null 2>&1; then
        python=$candidate
        break
    fi
done
if [ -z "$python" ]; then
    if command -v python3 >/dev/null 2>&1 || command -v python >/dev/null 2>&1; then
        echo "skipped: pytest is not installed" >&2
    else
        echo "skipped: Python is not installed" >&2
    fi
    exit 0
fi

"$python" - "$tasks" "$@" <<'PY'
"""Checks the benchmark tasks: the hidden tests have to fail before the solution and pass with it."""

import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatch
from pathlib import Path

TASKS = Path(sys.argv[1])
NAMES = sys.argv[2:]
KINDS = {"feature", "fix", "refactor", "tests", "performance", "security"}
FIELDS = {"title", "kind", "difficulty", "objective", "specification", "paths", "check"}


def passes(command: list[str], folder: Path) -> tuple[bool, str]:
    env = {"PATH": os.environ["PATH"], "PYTHONPATH": str(folder), "PYTHONDONTWRITEBYTECODE": "1", "LANG": "C.UTF-8"}
    try:
        done = subprocess.run(command, cwd=folder, env=env, capture_output=True, text=True, timeout=60, check=False)
    except subprocess.TimeoutExpired:
        return False, "it took longer than 60 seconds"
    return done.returncode == 0, (done.stdout + done.stderr)[-1500:]


def problems(task: Path) -> list[str]:
    try:
        about = tomllib.loads((task / "task.toml").read_text())
    except (OSError, ValueError) as e:
        return [f"task.toml: {e}"]
    found = []
    if set(about) != FIELDS:
        return [f"task.toml needs exactly these fields: {', '.join(sorted(FIELDS))}"]
    if about["kind"] not in KINDS or about["difficulty"] not in ("easy", "medium", "hard"):
        found.append("unknown kind or difficulty")
    if "hidden" in (about["objective"] + about["specification"]).lower():
        found.append("the text must not mention the hidden tests")
    solution = [p.relative_to(task / "solution") for p in (task / "solution").rglob("*") if p.is_file()]
    if not solution:
        found.append("there is no solution")
    found += [f"the solution changes {p}, which is not in `paths`" for p in solution
              if not any(fnmatch(str(p), pattern) for pattern in about["paths"])]  # fmt: skip
    if any((task / "repo" / p.name).exists() for p in (task / "hidden").iterdir()):
        found.append("a hidden test has the name of a file in repo/")
    tests = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "--rootdir=.", "hidden_tests"]
    with tempfile.TemporaryDirectory() as folder:
        before, after = Path(folder, "before"), Path(folder, "after")
        for tree in (before, after):
            shutil.copytree(task / "repo", tree)
        shutil.copytree(task / "solution", after, dirs_exist_ok=True)
        check = [sys.executable if part == "python" else part for part in about["check"].split()]
        good, output = passes(check, after)
        if not good:
            found.append(f"`{about['check']}` fails with the solution:\n{output}")
        for tree in (before, after):
            shutil.copytree(task / "hidden", tree / "hidden_tests")
        if passes(tests, before)[0]:
            found.append("the hidden tests pass without the solution")
        good, output = passes(tests, after)
        if not good:
            found.append(f"the hidden tests fail with the solution:\n{output}")
    return found


def main(names: list[str]) -> int:
    tasks = [TASKS / name for name in names] or sorted(p for p in TASKS.iterdir() if p.is_dir())
    with ThreadPoolExecutor(8) as pool:
        results = dict(zip(tasks, pool.map(problems, tasks), strict=True))
    for task, found in results.items():
        print(f"{'ok ' if not found else 'BAD'} {task.name}", *found, sep="\n    " if found else "")
    return any(results.values())


if __name__ == "__main__":
    sys.exit(main(NAMES))
PY
