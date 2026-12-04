"""Small manager for SCS in-game plugin DLLs.

Games load every ``*.dll`` from ``bin/win_x64/plugins`` at startup.  Renaming a
DLL to ``*.dll.disabled`` is a reversible way to turn it off without deleting
anything.
"""

from __future__ import annotations

import os
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Optional

from mod_manager import GAMES

DISABLED_SUFFIX = ".disabled"


@dataclass
class GamePlugin:
    path: Path
    name: str
    enabled: bool
    size: int
    modified: float

    @property
    def status(self) -> str:
        return "включён" if self.enabled else "выключен"


class PluginManager:
    def __init__(self, game: str = "ets2", plugins_dir: Optional[Path] = None):
        self.game = game if game in GAMES else "ets2"
        self.plugins_dir = Path(plugins_dir) if plugins_dir else self.detect_dir(self.game)
        self.hidden: set[str] = set()
        self.last_error = ""

    @classmethod
    def detect_dir(cls, game: str = "ets2") -> Optional[Path]:
        info = GAMES.get(game, GAMES["ets2"])
        candidates = [
            Path("C:/Program Files (x86)/Steam/steamapps/common") /
            info["steam_dir"] / "bin" / "win_x64" / "plugins",
            Path("C:/Program Files/Steam/steamapps/common") /
            info["steam_dir"] / "bin" / "win_x64" / "plugins",
            Path.home() / "Steam" / "steamapps" / "common" /
            info["steam_dir"] / "bin" / "win_x64" / "plugins",
        ]
        return next((p for p in candidates if p.is_dir()), None)

    def set_game(self, game: str, plugins_dir: Optional[Path] = None):
        self.game = game if game in GAMES else "ets2"
        self.plugins_dir = Path(plugins_dir) if plugins_dir else self.detect_dir(self.game)
        self.last_error = ""

    def scan(self) -> list[GamePlugin]:
        self.last_error = ""
        if not self.plugins_dir or not self.plugins_dir.is_dir():
            self.last_error = "Папка плагинов не найдена"
            return []
        result: list[GamePlugin] = []
        try:
            entries = list(self.plugins_dir.iterdir())
        except OSError as exc:
            self.last_error = f"Нет доступа к папке плагинов: {exc}"
            return []
        for path in entries:
            if not path.is_file():
                continue
            name = path.name
            enabled = name.lower().endswith(".dll")
            if enabled:
                display = name[:-4]
            elif name.lower().endswith(".dll" + DISABLED_SUFFIX):
                display = name[:-(len(".dll") + len(DISABLED_SUFFIX))]
            else:
                continue
            try:
                stat = path.stat()
            except OSError:
                continue
            result.append(GamePlugin(
                path=path, name=display, enabled=enabled,
                size=stat.st_size, modified=stat.st_mtime,
            ))
        result.sort(key=lambda p: (p.name.lower(), not p.enabled))
        return result

    def toggle(self, plugin: GamePlugin) -> tuple[bool, str]:
        """Enable or disable one DLL by renaming it. Never deletes a file."""
        if not self.plugins_dir or not self.plugins_dir.is_dir():
            return False, "Папка плагинов не найдена"
        source = plugin.path
        if plugin.enabled:
            target = source.with_name(source.name + DISABLED_SUFFIX)
            action = "выключен"
        else:
            target = source.with_name(
                source.name[:-(len(".dll") + len(DISABLED_SUFFIX))] + ".dll")
            action = "включён"
        if not source.exists():
            return False, f"Файл не найден: {source.name}"
        if target.exists():
            return False, f"Имя {target.name} уже занято — переименуйте файл вручную"
        try:
            source.rename(target)
        except OSError as exc:
            return False, f"Не удалось изменить имя: {exc}. Запустите приложение от имени администратора."
        return True, f"«{plugin.name}» {action}. Перезапустите игру."

    def hide(self, name: str):
        self.hidden.add(name)

    def show(self, name: str):
        self.hidden.discard(name)

    def open_folder(self) -> tuple[bool, str]:
        if not self.plugins_dir or not self.plugins_dir.is_dir():
            return False, "Папка плагинов не найдена"
        try:
            os.startfile(self.plugins_dir)  # type: ignore[attr-defined]
            return True, ""
        except Exception:
            try:
                subprocess.Popen(["explorer", str(self.plugins_dir)])
                return True, ""
            except Exception as exc:
                return False, str(exc)
