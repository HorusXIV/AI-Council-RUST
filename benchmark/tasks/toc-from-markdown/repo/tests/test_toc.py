from toc import Heading, format_entry, headings


def test_headings_simple():
    markdown = "# Title\n\nSome text\n\n## Part\n### Small\n"
    assert headings(markdown) == [
        Heading(1, "Title"),
        Heading(2, "Part"),
        Heading(3, "Small"),
    ]


def test_headings_ignore_plain_text():
    assert headings("Hello\n#no space\n####### seven") == []


def test_format_entry_indents_by_level():
    assert format_entry(Heading(1, "Title"), "title") == "- [Title](#title)"
    assert format_entry(Heading(3, "Small"), "small") == "    - [Small](#small)"
