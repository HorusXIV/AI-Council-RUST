import pytest

from fileserver import FileStore, read, resolve


@pytest.fixture
def tree(tmp_path):
    root = tmp_path / "data"
    root.mkdir()
    (root / "notes.txt").write_text("public", encoding="utf-8")
    (root / "my file.txt").write_text("spaced", encoding="utf-8")
    (root / "sub").mkdir()
    (root / "sub" / "report.md").write_text("nested", encoding="utf-8")
    outside = tmp_path / "data-private"
    outside.mkdir()
    (outside / "secret.txt").write_text("secret", encoding="utf-8")
    (tmp_path / "secret.txt").write_text("top", encoding="utf-8")
    (root / "link-out.txt").symlink_to(outside / "secret.txt")
    (root / "link-in.txt").symlink_to(root / "notes.txt")
    return root, outside


@pytest.mark.parametrize(
    ("name", "text"),
    [
        ("notes.txt", "public"),
        ("sub/report.md", "nested"),
        ("my%20file.txt", "spaced"),
        ("link-in.txt", "public"),
    ],
)
def test_allowed_names(tree, name, text):
    root, _ = tree
    assert read(root, name) == text
    assert FileStore(root).read(name) == text


def test_resolve_returns_inside_path(tree):
    root, _ = tree
    assert resolve(root, "sub/report.md") == (root / "sub" / "report.md").resolve()
    assert FileStore(root).resolve("notes.txt") == (root / "notes.txt").resolve()


@pytest.mark.parametrize(
    "name",
    [
        "",
        "../secret.txt",
        "../data-private/secret.txt",
        "sub/../../data-private/secret.txt",
        "sub/../notes.txt",
        "./notes.txt",
        "sub//report.md",
        "notes.txt/",
        "%2e%2e/secret.txt",
        "..%2fdata-private%2fsecret.txt",
        "%2Fetc%2Fpasswd",
        "link-out.txt",
    ],
)
def test_rejected_names(tree, name):
    root, _ = tree
    with pytest.raises(ValueError) as error:
        read(root, name)
    assert name in str(error.value)


def test_absolute_path_is_rejected(tree):
    root, outside = tree
    name = str(outside / "secret.txt")
    with pytest.raises(ValueError) as error:
        resolve(root, name)
    assert name in str(error.value)


def test_file_store_methods_reject_escapes(tree):
    root, _ = tree
    store = FileStore(root)
    with pytest.raises(ValueError) as error:
        store.read("../data-private/secret.txt")
    assert "../data-private/secret.txt" in str(error.value)
    with pytest.raises(ValueError):
        store.resolve("link-out.txt")


def test_invalid_utf8_percent_escape(tree):
    root, _ = tree
    name = "bad%FFname"
    with pytest.raises(ValueError) as error:
        resolve(root, name)
    assert name in str(error.value)


def test_missing_file_and_directory(tree):
    root, _ = tree
    with pytest.raises(FileNotFoundError):
        read(root, "missing.txt")
    with pytest.raises(IsADirectoryError):
        resolve(root, "sub")
