from people import Person, import_people


def test_all_valid_rows():
    text = "name,email,age\nAda,ada@example.com,36\nAlan,alan@example.com,0\nGrace,grace@example.com,150\n"
    result = import_people(text)
    assert result.people == [
        Person("Ada", "ada@example.com", 36),
        Person("Alan", "alan@example.com", 0),
        Person("Grace", "grace@example.com", 150),
    ]
    assert result.errors == []


def test_fields_are_stripped():
    result = import_people(" name , email , age \n  Ada  ,  ada@example.com  ,  36  \n")
    assert result.people == [Person("Ada", "ada@example.com", 36)]
    assert result.errors == []


def test_reports_every_invalid_row_in_order():
    text = (
        "name,email,age\n"
        ",ada@example.com,36\n"
        "Alan,alan.example.com,20\n"
        "Grace,g@race@example.com,20\n"
        "Bob,bob@example.com,151\n"
        "Cara,cara@example.com,-1\n"
        "Dan,dan@example.com,old\n"
    )
    result = import_people(text)
    assert result.people == []
    assert [error.line for error in result.errors] == [2, 3, 4, 5, 6, 7]
    reasons = [error.reason for error in result.errors]
    assert "name" in reasons[0]
    assert "email" in reasons[1]
    assert "email" in reasons[2]
    assert "age" in reasons[3]
    assert "age" in reasons[4]
    assert "age" in reasons[5]


def test_imports_good_rows_between_errors():
    text = (
        "name,email,age\n"
        "Ada,ada@example.com,36\n"
        "bad,bad,20\n"
        "alan,alan@example.com,40\n"
        ",empty@example.com,20\n"
        "grace,grace@example.com,50\n"
    )
    result = import_people(text)
    assert result.people == [
        Person("Ada", "ada@example.com", 36),
        Person("alan", "alan@example.com", 40),
        Person("grace", "grace@example.com", 50),
    ]
    assert [error.line for error in result.errors] == [3, 5]


def test_quoted_line_breaks_shift_later_line_numbers():
    text = (
        "name,email,age\n"
        '"Ada\nLovelace",ada@example.com,36\n'
        "bad,bad,20\n"
        "ok,ok@example.com,40\n"
        "worse,worse@example.com,200\n"
    )
    result = import_people(text)
    assert result.people == [
        Person("Ada\nLovelace", "ada@example.com", 36),
        Person("ok", "ok@example.com", 40),
    ]
    assert [error.line for error in result.errors] == [4, 6]


def test_quoted_comma_and_line_break_in_field():
    result = import_people('name,email,age\n"Lovelace, Ada\nII",ada@example.com,36\n')
    assert result.people == [Person("Lovelace, Ada\nII", "ada@example.com", 36)]
    assert result.errors == []


def test_byte_order_mark_is_ignored():
    text = "\ufeffname,email,age\nAda,ada@example.com,36\nbad,bad,20\n"
    result = import_people(text)
    assert result.people == [Person("Ada", "ada@example.com", 36)]
    assert [error.line for error in result.errors] == [3]


def test_empty_and_whitespace_lines_are_skipped():
    text = "name,email,age\n\nAda,ada@example.com,36\n   \n\t\nbad,bad,20\n\n"
    result = import_people(text)
    assert result.people == [Person("Ada", "ada@example.com", 36)]
    assert [error.line for error in result.errors] == [6]


def test_wrong_column_count():
    text = "name,email,age\nAda,ada@example.com\nAda,ada@example.com,36,extra\n"
    result = import_people(text)
    assert result.people == []
    assert [error.line for error in result.errors] == [2, 3]
    assert all("columns" in error.reason for error in result.errors)


def test_empty_text_and_header_only():
    assert import_people("").people == []
    assert import_people("").errors == []
    result = import_people("name,email,age\n")
    assert result.people == []
    assert result.errors == []
