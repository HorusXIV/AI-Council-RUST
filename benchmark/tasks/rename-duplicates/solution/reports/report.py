"""Text reports for sales."""


def _report(title: str, rows: list[dict], total_label: str) -> str:
    lines = [title, "=" * len(title)]
    lines.append("Article | Units | Price | Total")
    lines.append("-" * 35)
    total_units = 0
    total_value = 0.0
    for row in rows:
        name = str(row["name"]).strip().title()
        units = int(row["units"])
        price = float(row["price"])
        value = units * price
        total_units += units
        total_value += value
        lines.append(f"{name} | {units} | {price:.2f} | {value:.2f}")
    lines.append("-" * 35)
    lines.append(f"{total_label} | {total_units} | | {total_value:.2f}")
    return "\n".join(lines)


def daily_report(rows: list[dict]) -> str:
    """Format one day of sales as a table."""
    return _report("Daily report", rows, "Total")


def weekly_report(rows: list[dict]) -> str:
    """Format one week of sales as a table."""
    return _report("Weekly report", rows, "Week total")


def monthly_report(rows: list[dict]) -> str:
    """Format one month of sales as a table."""
    return _report("Monthly report", rows, "Month total")
