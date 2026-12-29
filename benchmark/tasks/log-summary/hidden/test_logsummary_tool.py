import io
import json
import subprocess
import sys
from pathlib import Path

from logsummary import Summary, summarize_file


def run_cli(*args):
    return subprocess.run(
        [sys.executable, "-m", "logsummary", *map(str, args)],
        capture_output=True,
        text=True,
        check=False,
    )


SAMPLE = (
    "2024-05-01T12:34:56 ERROR db connection lost\n"
    "2024-05-01T12:59:59 ERROR api request failed\n"
    "2024-05-01T13:00:00 INFO api started\n"
    "2024-05-01T13:05:00 ERROR db timeout\n"
    "not a log line\n"
    "\n"
)


def test_table_output(tmp_path):
    log = tmp_path / "app.log"
    log.write_text(SAMPLE, encoding="utf-8")
    done = run_cli(log)
    assert done.returncode == 0
    assert done.stderr == ""
    assert done.stdout == (
        "hours:\n"
        "  2024-05-01T12 2\n"
        "  2024-05-01T13 1\n"
        "components:\n"
        "  api 1\n"
        "  db 2\n"
        "malformed: 2\n"
    )


def test_json_output(tmp_path):
    log = tmp_path / "app.log"
    log.write_text(SAMPLE, encoding="utf-8")
    done = run_cli("--json", log)
    assert done.returncode == 0
    assert done.stderr == ""
    assert json.loads(done.stdout) == {
        "errors_by_hour": {"2024-05-01T12": 2, "2024-05-01T13": 1},
        "errors_by_component": {"api": 1, "db": 2},
        "malformed": 2,
    }


def test_missing_file_exit_code_and_message(tmp_path):
    missing = tmp_path / "missing.log"
    done = run_cli(missing)
    assert done.returncode == 2
    assert done.stdout == ""
    assert "Traceback" not in done.stderr
    assert f"error: file not found: {missing}" in done.stderr


def test_malformed_lines_are_counted_not_lost(tmp_path):
    log = tmp_path / "bad.log"
    log.write_text(
        "2024-05-01T10:00:00 ERROR api good one\n"
        "garbage\n"
        "2024-02-30T10:00:00 ERROR api bad date\n"
        "2024-05-01T10:00:00 ERROR api@host bad component\n"
        "2024-05-01T10:00:00 error api bad level\n"
        "2024-05-01T10:00:00 ERROR api\n"
        "2024-05-01T10:59:59 ERROR api good two",
        encoding="utf-8",
    )
    done = run_cli("--json", log)
    assert done.returncode == 0
    data = json.loads(done.stdout)
    assert data["errors_by_hour"] == {"2024-05-01T10": 2}
    assert data["errors_by_component"] == {"api": 2}
    assert data["malformed"] == 5


def test_other_levels_are_valid_and_not_errors(tmp_path):
    log = tmp_path / "levels.log"
    log.write_text(
        "2024-05-01T10:00:00 DEBUG db one\n"
        "2024-05-01T10:00:00 INFO db two\n"
        "2024-05-01T10:00:00 WARNING db three\n"
        "2024-05-01T10:00:00 CRITICAL db four\n",
        encoding="utf-8",
    )
    done = run_cli("--json", log)
    assert done.returncode == 0
    assert json.loads(done.stdout) == {
        "errors_by_hour": {},
        "errors_by_component": {},
        "malformed": 0,
    }


def test_empty_file_table(tmp_path):
    log = tmp_path / "empty.log"
    log.write_text("", encoding="utf-8")
    done = run_cli(log)
    assert done.returncode == 0
    assert done.stdout == "hours:\ncomponents:\nmalformed: 0\n"


def test_summarize_file_returns_summary(tmp_path):
    log = tmp_path / "app.log"
    log.write_text(SAMPLE, encoding="utf-8")
    summary = summarize_file(log)
    assert isinstance(summary, Summary)
    assert summary.errors_by_hour == {"2024-05-01T12": 2, "2024-05-01T13": 1}
    assert summary.errors_by_component == {"api": 1, "db": 2}
    assert summary.malformed == 2


def test_summarize_file_reads_line_by_line(tmp_path, monkeypatch):
    log = tmp_path / "fake.log"
    log.write_text("placeholder\n", encoding="utf-8")
    lines = [
        "2024-05-01T12:00:00 ERROR db one\n",
        "bad line\n",
        "2024-05-01T13:00:00 ERROR api two\n",
    ]

    class LineFile:
        def __init__(self):
            self._lines = iter(lines)

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def __iter__(self):
            return self

        def __next__(self):
            return next(self._lines)

        def readline(self):
            return next(self._lines, "")

        def read(self, *args):
            raise AssertionError("the whole file was read")

        def readlines(self, *args):
            raise AssertionError("the whole file was read")

    def fake_open(*args, **kwargs):
        return LineFile()

    monkeypatch.setattr("builtins.open", fake_open)
    monkeypatch.setattr(io, "open", fake_open)
    monkeypatch.setattr(Path, "open", lambda self, *args, **kwargs: LineFile())

    summary = summarize_file(log)
    assert summary.errors_by_hour == {"2024-05-01T12": 1, "2024-05-01T13": 1}
    assert summary.errors_by_component == {"api": 1, "db": 1}
    assert summary.malformed == 1


def test_error_grouped_by_hour_and_component(tmp_path):
    log = tmp_path / "group.log"
    log.write_text(
        "2024-05-01T12:00:00 ERROR db first\n"
        "2024-05-01T12:30:00 ERROR db second\n"
        "2024-05-01T12:45:00 ERROR api first\n"
        "2024-05-01T23:59:59 ERROR db third\n",
        encoding="utf-8",
    )
    summary = summarize_file(log)
    assert summary.errors_by_hour == {"2024-05-01T12": 3, "2024-05-01T23": 1}
    assert summary.errors_by_component == {"api": 1, "db": 3}
