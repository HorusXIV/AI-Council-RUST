"""Map names to files in a folder."""

from pathlib import Path


def resolve(root: str | Path, name: str) -> Path:
    """Return the file that `name` points to below `root`."""
    root_path = Path(root).resolve()
    target = (root_path / name).resolve()
    if not target.exists():
        raise FileNotFoundError(name)
    if not target.is_file():
        raise IsADirectoryError(name)
    return target


def read(root: str | Path, name: str) -> str:
    """Read the UTF-8 text of the file that `name` points to."""
    return resolve(root, name).read_text(encoding="utf-8")


class FileStore:
    """Files below one folder."""

    def __init__(self, root: str | Path) -> None:
        self.root = Path(root).resolve()

    def resolve(self, name: str) -> Path:
        return resolve(self.root, name)

    def read(self, name: str) -> str:
        return read(self.root, name)

    def names(self) -> list[str]:
        """All files below the folder as relative names, sorted."""
        return sorted(path.relative_to(self.root).as_posix() for path in self.root.rglob("*") if path.is_file())
