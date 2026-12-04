"""Small local history helpers: profile.sii snapshots and recent save paths.

Everything here is intentionally cheap: a few tiny JSON reads and file copies.
No game memory access, no network, no scanning of the whole Documents folder.
"""

from __future__ import annotations

import json
import shutil
import time
from pathlib import Path
from typing import Optional

MAX_SNAPSHOTS = 12
MAX_RECENT_SAVES = 8


def _stamp() -> str:
    return time.strftime("%Y-%m-%d %H:%M:%S")


def _file_id() -> str:
    return time.strftime("%Y%m%d-%H%M%S") + f"-{int(time.time() * 1000) % 1000:03d}"


class OrderHistory:
    """Snapshots of profile.sii, keyed by game and profile folder name."""

    def __init__(self, docs_path: Optional[str | Path], game: str):
        root = Path(docs_path) if docs_path else Path.home() / "Documents"
        self.root = root / ".ets2_toolset" / "order_history" / game
        self.index_path = self.root / "index.json"
        self.entries: list[dict] = self._load()

    def _load(self) -> list[dict]:
        try:
            data = json.loads(self.index_path.read_text(encoding="utf-8-sig"))
            entries = data.get("entries", [])
            return [e for e in entries if isinstance(e, dict)] if isinstance(entries, list) else []
        except Exception:
            return []

    def _save_index(self):
        try:
            self.root.mkdir(parents=True, exist_ok=True)
            tmp = self.index_path.with_suffix(".json.tmp")
            tmp.write_text(
                json.dumps({"entries": self.entries}, ensure_ascii=False, indent=2),
                encoding="utf-8")
            tmp.replace(self.index_path)
        except Exception:
            pass

    def snapshot(self, profile_path: Optional[str | Path], profile_name: str) -> Optional[dict]:
        """Copy the current profile.sii into history before an order change."""
        if not profile_path:
            return None
        source = Path(profile_path) / "profile.sii"
        if not source.exists():
            return None
        try:
            self.root.mkdir(parents=True, exist_ok=True)
            file_id = _file_id()
            name = f"{file_id}.sii"
            shutil.copy2(source, self.root / name)
            entry = {
                "id": file_id,
                "time": _stamp(),
                "profile": profile_name,
                "file": name,
            }
            self.entries.insert(0, entry)
            self.entries = self.entries[:MAX_SNAPSHOTS]
            keep = {str(e.get("file", "")) for e in self.entries}
            for old in self.root.glob("*.sii"):
                if old.name not in keep:
                    try:
                        old.unlink()
                    except Exception:
                        pass
            self._save_index()
            return entry
        except Exception:
            return None

    def forget(self, entry_id: str):
        """Drop a snapshot whose save failed / should not be offered."""
        removed = [e for e in self.entries if e.get("id") == entry_id]
        self.entries = [e for e in self.entries if e.get("id") != entry_id]
        if not removed:
            return
        for entry in removed:
            try:
                (self.root / str(entry.get("file", ""))).unlink(missing_ok=True)
            except Exception:
                pass
        self._save_index()

    def list_for(self, profile_name: str) -> list[dict]:
        return [e for e in self.entries if e.get("profile") == profile_name]

    def restore(self, entry_id: str, profile_path: Optional[str | Path]) -> tuple[bool, str]:
        """Restore a snapshot over the current profile.sii (with .bak safety)."""
        if not profile_path:
            return False, "Профиль не выбран"
        entry = next((e for e in self.entries if e.get("id") == entry_id), None)
        if not entry:
            return False, "Снимок не найден"
        snapshot = self.root / str(entry.get("file", ""))
        target = Path(profile_path) / "profile.sii"
        if not snapshot.exists():
            return False, "Файл снимка отсутствует"
        try:
            if target.exists():
                shutil.copy2(target, target.with_suffix(".sii.bak"))
            shutil.copy2(snapshot, target)
            return True, f"Порядок от {entry.get('time', '?')} восстановлен"
        except Exception as exc:
            return False, f"Не удалось восстановить: {exc}"


def add_recent_save(settings: dict, path: str | Path, game: str,
                    profile: str = "") -> list[dict]:
    """Prepend a save path to the in-memory recent list (max 8)."""
    value = str(path)
    items = settings.get("recent_saves")
    if not isinstance(items, list):
        items = []
    cleaned = [item for item in items
               if isinstance(item, dict) and item.get("path") != value]
    cleaned.insert(0, {
        "path": value,
        "game": game,
        "profile": profile,
        "time": _stamp(),
    })
    result = cleaned[:MAX_RECENT_SAVES]
    settings["recent_saves"] = result
    return result


def recent_save_paths(settings: dict, game: Optional[str] = None) -> list[str]:
    items = settings.get("recent_saves")
    if not isinstance(items, list):
        return []
    result = []
    for item in items:
        if not isinstance(item, dict):
            continue
        if game and item.get("game") not in (None, game):
            continue
        path = item.get("path")
        if path and Path(path).exists():
            result.append(str(path))
    return result
