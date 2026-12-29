"""Command line for the money package."""

import sys

from money import format_amount, parse_amount


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("usage: python -m money AMOUNT", file=sys.stderr)
        return 2
    try:
        cents = parse_amount(argv[0])
    except ValueError as error:
        print(error, file=sys.stderr)
        return 2
    print(format_amount(cents))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
