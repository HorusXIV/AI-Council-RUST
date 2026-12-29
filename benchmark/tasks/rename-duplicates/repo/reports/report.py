"""Text reports for sales."""


def daily_report(rows: list[dict]) -> str:
    """Format one day of sales as a table."""
    lines = ["Daily report", "=" * 12]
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
    lines.append(f"Total | {total_units} | | {total_value:.2f}")
    return "\n".join(lines)


def weekly_report(rows: list[dict]) -> str:
    """Format one week of sales as a table."""
    lines = ["Weekly report", "=" * 13]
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
    lines.append(f"Week total | {total_units} | | {total_value:.2f}")
    return "\n".join(lines)


def monthly_report(rows: list[dict]) -> str:
    """Format one month of sales as a table."""
    lines = ["Monthly report", "=" * 14]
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
    lines.append(f"Month total | {total_units} | | {total_value:.2f}")
    return "\n".join(lines)
