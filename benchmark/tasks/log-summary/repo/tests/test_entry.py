import pytest

from logsummary import LogEntry, parse_line


def test_parse_error_line():
    entry = parse_line("2024-05-01T12:34:56 ERROR db connection lost after retry\n")
    assert entry == LogEntry("2024-05-01T12:34:56", "ERROR", "db", "connection lost after retry")
    assert entry.hour == "2024-05-01T12"


@pytest.mark.parametrize("level", ["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"])
def test_all_levels(level):
    assert parse_line(f"2024-05-01T00:00:00 {level} api-1 started").level == level


@pytest.mark.parametrize(
    "line",
    [
        "",
        "   \n",
        "2024-05-01T12:00:00 ERROR db",
        "not-a-date ERROR db failed",
        "2024-13-01T12:00:00 ERROR db failed",
        "2024-05-01T12:00:00 error db failed",
        "2024-05-01T12:00:00 ERROR db@host failed",
        "2024-05-01T12:00:00 ERROR db \n",
    ],
)
def test_invalid_lines(line):
    with pytest.raises(ValueError):
        parse_line(line)
