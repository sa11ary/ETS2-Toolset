r"""Load a real ATS/ETS2 save with the proven Python code path.

Run from the repository root:
    python rust_port\tests\real_save_smoke.py [path\to\game.sii]

The Rust suite runs the same file via ETS2_TEST_SAVE.  Both decoders must agree
before the Rust build is considered ready.
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT = Path(
    r"C:\Users\Administrator\Documents\American Truck Simulator\profiles"
    r"\F3A081B3\save\autosave\game.sii"
)
sys.path.insert(0, str(ROOT / "src"))

from save_manager import SaveManager  # noqa: E402


def main() -> None:
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT
    if not path.is_file():
        print(f"SAVE_SMOKE_SKIP {path}")
        return

    manager = SaveManager(game="ats")
    if not manager.load_save(str(path)):
        raise SystemExit(f"SAVE_LOAD_FAIL {manager.last_error}")

    text = manager.current_content or ""
    if not text:
        raise SystemExit("SAVE_LOAD_FAIL empty content")
    if "money_account:" not in text:
        raise SystemExit("SAVE_LOAD_FAIL money_account missing")
    if manager.save_format not in {"text", "encrypted-text", "binary", "encrypted-binary"}:
        raise SystemExit(f"SAVE_LOAD_FAIL unknown format {manager.save_format!r}")

    print(
        f"SAVE_LOAD_OK bytes={path.stat().st_size} chars={len(text)} "
        f"format={manager.save_format}"
    )


if __name__ == "__main__":
    main()
