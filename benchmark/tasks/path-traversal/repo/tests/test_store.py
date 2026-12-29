import pytest

from fileserver import FileStore, read, resolve


@pytest.fixture
def root(tmp_path):
    folder = tmp_path / "data"
    folder.mkdir()
    (folder / "notes.txt").write_text("hello", encoding="utf-8")
    (folder / "sub").mkdir()
    (folder / "sub" / "report.md").write_text("grüße", encoding="utf-8")
    return folder


def test_resolve_and_read(root):
    assert resolve(root, "notes.txt") == (root / "notes.txt").resolve()
    assert resolve(root, "sub/report.md") == (root / "sub" / "report.md").resolve()
    assert read(root, "notes.txt") == "hello"
    assert read(root, "sub/report.md") == "grüße"


def test_file_store(root):
    store = FileStore(root)
    assert store.resolve("notes.txt") == (root / "notes.txt").resolve()
    assert store.read("sub/report.md") == "grüße"
    assert store.names() == ["notes.txt", "sub/report.md"]


def test_missing_and_directory(root):
    with pytest.raises(FileNotFoundError):
        resolve(root, "missing.txt")
    with pytest.raises(IsADirectoryError):
        resolve(root, "sub")
