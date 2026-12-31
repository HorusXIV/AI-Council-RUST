from durations import format_seconds


def test_format_seconds():
    assert [format_seconds(n) for n in (0, 59, 5400, 90061)] == ["0s", "59s", "1h 30m", "1d 1h 1m 1s"]
