from people import Person, import_people


def test_imports_people():
    result = import_people("name,email,age\nAda,ada@example.com,36\nAlan,alan@example.com,20\n")
    assert result.people == [Person("Ada", "ada@example.com", 36), Person("Alan", "alan@example.com", 20)]
    assert result.errors == []


def test_quoted_comma_in_name():
    result = import_people('name,email,age\n"Lovelace, Ada",ada@example.com,36\n')
    assert result.people == [Person("Lovelace, Ada", "ada@example.com", 36)]
    assert result.errors == []
