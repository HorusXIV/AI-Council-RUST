import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent

MUTATIONS = [
    ("half_even_rounding", "rounding=ROUND_HALF_UP", "rounding=ROUND_HALF_EVEN"),
    ("ignores_quantity", "item.price * item.quantity", "item.price"),
    ("replaces_quantity", "existing.quantity += item.quantity", "existing.quantity = item.quantity"),
    ("keeps_old_price", "existing.price = item.price", "existing.price = existing.price"),
    ("wrong_bulk_threshold", "if self.subtotal() >= 100:", "if self.subtotal() > 100:"),
    ("no_discount_cap", 'percent = min(percent, Decimal("50"))', "percent = percent"),
    ("tax_before_discount", "taxable = self.subtotal() - self.discount()", "taxable = self.subtotal()"),
    (
        "total_adds_discount",
        "return self.subtotal() - self.discount() + self.tax()",
        "return self.subtotal() + self.discount() + self.tax()",
    ),
]


def copy_repo(target: Path) -> Path:
    folder = target / "repo"
    shutil.copytree(
        REPO,
        folder,
        ignore=shutil.ignore_patterns("__pycache__", ".pytest_cache", "hidden_tests"),
    )
    return folder


def run_written_tests(folder: Path) -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": os.environ["PATH"],
        "PYTHONPATH": str(folder),
        "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": "C.UTF-8",
    }
    return subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "tests/test_cart.py"],
        cwd=folder,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )


def test_test_cart_exists():
    assert (REPO / "tests" / "test_cart.py").is_file()


def test_written_tests_pass_on_current_module(tmp_path):
    folder = copy_repo(tmp_path)
    done = run_written_tests(folder)
    assert done.returncode == 0, done.stdout + done.stderr


@pytest.mark.parametrize(("name", "old", "new"), MUTATIONS, ids=[m[0] for m in MUTATIONS])
def test_written_tests_fail_on_mistake(tmp_path, name, old, new):
    folder = copy_repo(tmp_path)
    module = folder / "cart" / "__init__.py"
    source = module.read_text()
    assert source.count(old) == 1, f"{name}: pattern not found exactly once"
    module.write_text(source.replace(old, new))
    done = run_written_tests(folder)
    assert done.returncode != 0, f"tests did not catch mistake: {name}"
