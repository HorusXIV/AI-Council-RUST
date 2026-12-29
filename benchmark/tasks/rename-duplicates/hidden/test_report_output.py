import ast
from pathlib import Path

from reports.report import daily_report, monthly_report, weekly_report

BASELINE_LINES = 61
REPORT_MODULE = Path("reports/report.py")


def test_daily_report_exact_text():
    rows = [
        {"name": " red pen ", "units": 2, "price": 1.5},
        {"name": "BLUE BOOK", "units": 3, "price": 4.0},
    ]
    assert daily_report(rows) == "\n".join(
        [
            "Daily report",
            "=" * 12,
            "Article | Units | Price | Total",
            "-" * 35,
            "Red Pen | 2 | 1.50 | 3.00",
            "Blue Book | 3 | 4.00 | 12.00",
            "-" * 35,
            "Total | 5 | | 15.00",
        ]
    )


def test_weekly_report_exact_text():
    rows = [{"name": "  MUGS ", "units": 5, "price": "2.2"}]
    assert weekly_report(rows) == "\n".join(
        [
            "Weekly report",
            "=" * 13,
            "Article | Units | Price | Total",
            "-" * 35,
            "Mugs | 5 | 2.20 | 11.00",
            "-" * 35,
            "Week total | 5 | | 11.00",
        ]
    )


def test_monthly_report_exact_text():
    rows = [
        {"name": "desk lamp", "units": 1, "price": 30},
        {"name": "chair", "units": 2, "price": 45.5},
    ]
    assert monthly_report(rows) == "\n".join(
        [
            "Monthly report",
            "=" * 14,
            "Article | Units | Price | Total",
            "-" * 35,
            "Desk Lamp | 1 | 30.00 | 30.00",
            "Chair | 2 | 45.50 | 91.00",
            "-" * 35,
            "Month total | 3 | | 121.00",
        ]
    )


def test_daily_report_without_rows():
    assert daily_report([]) == "\n".join(
        [
            "Daily report",
            "=" * 12,
            "Article | Units | Price | Total",
            "-" * 35,
            "-" * 35,
            "Total | 0 | | 0.00",
        ]
    )


def test_weekly_report_without_rows():
    assert weekly_report([]) == "\n".join(
        [
            "Weekly report",
            "=" * 13,
            "Article | Units | Price | Total",
            "-" * 35,
            "-" * 35,
            "Week total | 0 | | 0.00",
        ]
    )


def test_monthly_report_without_rows():
    assert monthly_report([]) == "\n".join(
        [
            "Monthly report",
            "=" * 14,
            "Article | Units | Price | Total",
            "-" * 35,
            "-" * 35,
            "Month total | 0 | | 0.00",
        ]
    )


def test_report_has_no_trailing_newline():
    assert not daily_report([{"name": "x", "units": 1, "price": 1}]).endswith("\n")


def test_module_is_at_least_a_third_shorter():
    lines = REPORT_MODULE.read_text().splitlines()
    assert len(lines) <= BASELINE_LINES * 2 // 3


def test_report_functions_still_exist():
    tree = ast.parse(REPORT_MODULE.read_text())
    functions = {node.name: node for node in tree.body if isinstance(node, ast.FunctionDef)}
    for name in ("daily_report", "weekly_report", "monthly_report"):
        assert name in functions
        assert [arg.arg for arg in functions[name].args.args] == ["rows"]
