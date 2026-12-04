"""Lightweight version helpers for mods and the installed game.

No third-party packages, no registry hacks and no background scans: the game
version is read once from the executable's Win32 version resource and cached.
"""

from __future__ import annotations

import ctypes
import os
import re
from ctypes import wintypes
from functools import lru_cache
from pathlib import Path
from typing import Optional

_VERSION_RE = re.compile(r"(?<!\d)(\d{1,2})[._-](\d{1,3})(?:[._-](\d{1,3}))?")
# SCS game versions always look like 1.62 / 1.62.2. Mods have their own
# numbering (ProMods 2.84, RusMap 2.5), so only 1.x is treated as a game build.
_GAME_VERSION_RE = re.compile(r"(?<!\d)1\.(\d{1,3})(?:\.(\d{1,3}))?(?!\d)")


def parse_version(text: str) -> tuple[int, ...]:
    """Return the first a.b[.c] version found in arbitrary text."""
    if not text:
        return ()
    match = _VERSION_RE.search(str(text))
    if not match:
        return ()
    return tuple(int(part or 0) for part in match.groups())


def game_target_version(text: str) -> tuple[int, ...]:
    """Extract an explicit SCS game version (1.62, 1.62.2) from text."""
    if not text:
        return ()
    match = _GAME_VERSION_RE.search(str(text))
    if not match:
        return ()
    return (1, int(match.group(1)), int(match.group(2) or 0))


def format_version(value: tuple[int, ...]) -> str:
    return ".".join(str(part) for part in value) if value else ""


@lru_cache(maxsize=8)
def exe_version(path: str) -> str:
    """Read ProductVersion/FILEVERSION from a Windows exe. Empty on failure."""
    if os.name != "nt" or not path:
        return ""
    try:
        size = ctypes.windll.version.GetFileVersionInfoSizeW(str(path), None)
        if not size:
            return ""
        buffer = ctypes.create_string_buffer(size)
        if not ctypes.windll.version.GetFileVersionInfoW(
                str(path), None, size, buffer):
            return ""
        length = wintypes.UINT()
        pointer = ctypes.c_void_p()
        if not ctypes.windll.version.VerQueryValueW(
                buffer, "\\", ctypes.byref(pointer), ctypes.byref(length)):
            return ""
        info = ctypes.cast(
            pointer, ctypes.POINTER(ctypes.c_uint32 * 13)).contents
        ms, ls = info[2], info[3]  # dwFileVersionMS / dwFileVersionLS
        return f"{ms >> 16}.{ms & 0xffff}.{ls >> 16}.{ls & 0xffff}"
    except Exception:
        return ""


def game_version(exe: Optional[str | Path]) -> str:
    """Cached game version string, e.g. '1.62.2.2'."""
    if not exe:
        return ""
    return exe_version(str(exe))


def version_status(mod_version: str, mod_name: str, game_ver: str,
                   description: str = "") -> tuple[str, str]:
    """Return (short badge, tooltip) for a mod version.

    Mods have their own version numbers, so only an explicit 1.x game build in
    the name/file/manifest is compared with the installed game version.
    """
    own = parse_version(mod_version) or parse_version(mod_name)
    target = game_target_version(f"{mod_name} {mod_version} {description}")
    game = parse_version(game_ver)
    if target:
        label = format_version(target[:2]) if not target[2] else format_version(target)
        if len(game) < 2:
            return label, f"Мод заявлен под {label}; версия игры не определена"
        if target[:2] == game[:2]:
            return label, f"Мод под игру {label} — совпадает с текущей {format_version(game[:2])}"
        direction = "старый" if target[:2] < game[:2] else "новее"
        return label, f"Мод под {label} — {direction} текущей игры {format_version(game[:2])}"
    if own:
        label = f"v{format_version(own[:2]) if not own[2] else format_version(own)}"
        return label, (
            f"Версия мода {label.lstrip('v')}. Под какую игру — не указано; "
            "номер мода не равен номеру игры")
    return "версия?", "Версия не указана в имени файла или манифесте"
