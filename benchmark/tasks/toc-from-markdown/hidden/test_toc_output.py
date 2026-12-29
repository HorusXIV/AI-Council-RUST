from toc import table_of_contents


def test_basic_nested_document():
    markdown = "# Title\n\nText\n\n## First\n### Deep\n## Second\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Title](#title)",
            "  - [First](#first)",
            "    - [Deep](#deep)",
            "  - [Second](#second)",
        ]
    )


def test_code_blocks_are_ignored():
    markdown = "\n".join(
        [
            "# Real",
            "```markdown",
            "# Not a heading",
            "## Also not",
            "```",
            "## After",
            "```",
            "### Gone",
            "```",
            "### Back",
        ]
    )
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Real](#real)",
            "  - [After](#after)",
            "    - [Back](#back)",
        ]
    )


def test_duplicate_headings_get_numbered_anchors():
    markdown = "## Notes\n# Notes\n### Notes\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "  - [Notes](#notes)",
            "- [Notes](#notes-1)",
            "    - [Notes](#notes-2)",
        ]
    )


def test_skipped_levels_use_absolute_indent():
    markdown = "# Top\n### Deep\n#### Deeper\n## Middle\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Top](#top)",
            "    - [Deep](#deep)",
            "      - [Deeper](#deeper)",
            "  - [Middle](#middle)",
        ]
    )


def test_inline_code_in_heading():
    markdown = "# Using `pytest`\n## Run `python -m pytest` now\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Using pytest](#using-pytest)",
            "  - [Run python -m pytest now](#run-python--m-pytest-now)",
        ]
    )


def test_links_in_heading():
    markdown = "# See [the docs](https://example.com) today\n## [Read more](https://example.com/a/b)\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [See the docs today](#see-the-docs-today)",
            "  - [Read more](#read-more)",
        ]
    )


def test_umlauts_and_punctuation():
    markdown = "# Größe und Überblick\n## C# Tipps!\n### A & B\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Größe und Überblick](#größe-und-überblick)",
            "  - [C# Tipps!](#c-tipps)",
            "    - [A & B](#a--b)",
        ]
    )


def test_duplicate_base_anchor_matches_existing_suffix():
    markdown = "# Intro\n# Intro\n# Intro 1\n"
    assert table_of_contents(markdown) == "\n".join(
        [
            "- [Intro](#intro)",
            "- [Intro](#intro-1)",
            "- [Intro 1](#intro-1-1)",
        ]
    )


def test_invalid_headings_are_not_used():
    markdown = "#no space\n####### seven\n   # indented\n# Valid\n"
    assert table_of_contents(markdown) == "- [Valid](#valid)"


def test_no_headings_returns_empty_string():
    assert table_of_contents("") == ""
    assert table_of_contents("Just text\n```\n# code\n```\n") == ""
