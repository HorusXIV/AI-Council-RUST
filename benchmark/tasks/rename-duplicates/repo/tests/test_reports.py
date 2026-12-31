from reports.report import daily_report, monthly_report, weekly_report


def test_daily_report():
    rows = [{"name": "pen", "units": 2, "price": 1.5}]
    assert daily_report(rows) == "\n".join(
        [
            "Daily report",
            "============",
            "Article | Units | Price | Total",
            "-" * 35,
            "Pen | 2 | 1.50 | 3.00",
            "-" * 35,
            "Total | 2 | | 3.00",
        ]
    )


def test_weekly_and_monthly_titles():
    rows = [{"name": "mug", "units": 1, "price": 2.0}]
    assert weekly_report(rows).splitlines()[:2] == ["Weekly report", "=" * 13]
    assert monthly_report(rows).splitlines()[:2] == ["Monthly report", "=" * 14]
