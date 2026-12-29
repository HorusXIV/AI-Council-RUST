"""Command line entry point for logsummary."""

import argparse
import sys

from .summary import render_json, render_table, summarize_file


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="logsummary")
    parser.add_argument("--json", action="store_true", help="print JSON instead of a table")
    parser.add_argument("file", help="log file to read")
    args = parser.parse_args(argv)
    try:
        summary = summarize_file(args.file)
    except FileNotFoundError:
        print(f"error: file not found: {args.file}", file=sys.stderr)
        return 2
    if args.json:
        print(render_json(summary))
    else:
        print(render_table(summary), end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
