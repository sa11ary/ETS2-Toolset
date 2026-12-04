"""Theme presets and live widget recoloring for ETS2 Toolset.

The UI used module-level color constants captured when widgets were created.
That made live theme switching impossible without rebuilding every view.  This
module keeps the palettes in one place and can map every captured color to a
new value by walking the live widget tree.
"""

from __future__ import annotations

import re
from typing import Iterable

import customtkinter as ctk

# Keep this in sync with the design-system constants in main.py.
PALETTE_KEYS = (
    "BG", "SIDE", "SURFACE", "SURFACE_HI", "BORDER",
    "TEXT", "MUTED", "FAINT", "ACCENT", "ACCENT_SOFT",
    "SUCCESS", "WARN", "DANGER", "CYAN",
)

DEFAULT_THEME = "Тёмная классика"

THEMES: dict[str, dict[str, str]] = {
    "Тёмная классика": {
        "BG": "#0B0B0F", "SIDE": "#0F0F14", "SURFACE": "#141419",
        "SURFACE_HI": "#1B1B22", "BORDER": "#24242E", "TEXT": "#F4F4F7",
        "MUTED": "#8A8A99", "FAINT": "#5C5C69", "ACCENT": "#7C6CF6",
        "ACCENT_SOFT": "#3B346E", "SUCCESS": "#2DD4A0", "WARN": "#F5B942",
        "DANGER": "#FB7185", "CYAN": "#38BDF8",
    },
    "Тёмно-синяя": {
        "BG": "#070B14", "SIDE": "#0B1220", "SURFACE": "#101A2C",
        "SURFACE_HI": "#172641", "BORDER": "#22365A", "TEXT": "#EAF2FF",
        "MUTED": "#91A7C8", "FAINT": "#5D7396", "ACCENT": "#4F8DF7",
        "ACCENT_SOFT": "#1E3B70", "SUCCESS": "#35D0A5", "WARN": "#F7C35B",
        "DANGER": "#FF7A90", "CYAN": "#56D3F5",
    },
    "Графит": {
        "BG": "#101012", "SIDE": "#17171A", "SURFACE": "#1E1E22",
        "SURFACE_HI": "#28282E", "BORDER": "#383840", "TEXT": "#EFEFF2",
        "MUTED": "#9A9AA5", "FAINT": "#6A6A74", "ACCENT": "#A0A0AD",
        "ACCENT_SOFT": "#44444E", "SUCCESS": "#69C9A8", "WARN": "#D8B46A",
        "DANGER": "#E0828F", "CYAN": "#88B7C8",
    },
    "Светлая": {
        "BG": "#F4F5F8", "SIDE": "#ECEEF3", "SURFACE": "#FFFFFF",
        "SURFACE_HI": "#F0F1F6", "BORDER": "#D5D8E2", "TEXT": "#171925",
        "MUTED": "#5E6474", "FAINT": "#949AAB", "ACCENT": "#5A50D8",
        "ACCENT_SOFT": "#D9D5FB", "SUCCESS": "#128A67", "WARN": "#B87608",
        "DANGER": "#C63653", "CYAN": "#1B7FA3",
    },
    "Серый металл": {
        "BG": "#E4E6EA", "SIDE": "#D7D9DF", "SURFACE": "#F7F8FA",
        "SURFACE_HI": "#E9EBF0", "BORDER": "#BFC3CD", "TEXT": "#20232B",
        "MUTED": "#606675", "FAINT": "#969BA8", "ACCENT": "#52607A",
        "ACCENT_SOFT": "#CFD5E2", "SUCCESS": "#18775F", "WARN": "#A16812",
        "DANGER": "#B24457", "CYAN": "#31778F",
    },
    "Мятная": {
        "BG": "#081413", "SIDE": "#0C1D1B", "SURFACE": "#102724",
        "SURFACE_HI": "#173530", "BORDER": "#245047", "TEXT": "#E8FFF9",
        "MUTED": "#8FBDB0", "FAINT": "#5A857A", "ACCENT": "#2DD4A0",
        "ACCENT_SOFT": "#174A3B", "SUCCESS": "#5BE6B0", "WARN": "#EBC56A",
        "DANGER": "#FF8098", "CYAN": "#54D8E8",
    },
    "Океан": {
        "BG": "#06131C", "SIDE": "#0A1D2A", "SURFACE": "#0E2738",
        "SURFACE_HI": "#15364B", "BORDER": "#20506B", "TEXT": "#E8F7FF",
        "MUTED": "#8FB7CC", "FAINT": "#5C849B", "ACCENT": "#22B8CF",
        "ACCENT_SOFT": "#155A68", "SUCCESS": "#3FD3A4", "WARN": "#F0C55E",
        "DANGER": "#FF7791", "CYAN": "#6EE7F5",
    },
    "Фиолетовая": {
        "BG": "#0D0816", "SIDE": "#150D22", "SURFACE": "#1C1130",
        "SURFACE_HI": "#291B42", "BORDER": "#3B285C", "TEXT": "#F6EEFF",
        "MUTED": "#B199CC", "FAINT": "#7E67A0", "ACCENT": "#A069F6",
        "ACCENT_SOFT": "#3E2568", "SUCCESS": "#43CEA4", "WARN": "#F3C15A",
        "DANGER": "#FF7896", "CYAN": "#5FC8F0",
    },
    "Огненная": {
        "BG": "#160B0B", "SIDE": "#220F0F", "SURFACE": "#2E1515",
        "SURFACE_HI": "#3E1E1E", "BORDER": "#5A2B2B", "TEXT": "#FFF1EE",
        "MUTED": "#C79A94", "FAINT": "#906A66", "ACCENT": "#FF6B57",
        "ACCENT_SOFT": "#6B2A24", "SUCCESS": "#63CFA2", "WARN": "#FFC95E",
        "DANGER": "#FF5C7A", "CYAN": "#62C3D8",
    },
    "Янтарь": {
        "BG": "#14100A", "SIDE": "#1D170E", "SURFACE": "#282013",
        "SURFACE_HI": "#372B1A", "BORDER": "#503D24", "TEXT": "#FFF6E4",
        "MUTED": "#C6AE86", "FAINT": "#8E7857", "ACCENT": "#F0A93B",
        "ACCENT_SOFT": "#6A4818", "SUCCESS": "#5BC49B", "WARN": "#FFD166",
        "DANGER": "#F27482", "CYAN": "#64BDD4",
    },
    "Монохром": {
        "BG": "#0A0A0A", "SIDE": "#111111", "SURFACE": "#181818",
        "SURFACE_HI": "#222222", "BORDER": "#333333", "TEXT": "#FFFFFF",
        "MUTED": "#AAAAAA", "FAINT": "#777777", "ACCENT": "#FFFFFF",
        "ACCENT_SOFT": "#444444", "SUCCESS": "#CCCCCC", "WARN": "#EEEEEE",
        "DANGER": "#999999", "CYAN": "#DDDDDD",
    },
    "Высокий контраст": {
        "BG": "#000000", "SIDE": "#050505", "SURFACE": "#0A0A0A",
        "SURFACE_HI": "#161616", "BORDER": "#FFFF00", "TEXT": "#FFFFFF",
        "MUTED": "#E0E0E0", "FAINT": "#B0B0B0", "ACCENT": "#FFFF00",
        "ACCENT_SOFT": "#5A5A00", "SUCCESS": "#00FF88", "WARN": "#FFCC00",
        "DANGER": "#FF4D6D", "CYAN": "#00E5FF",
    },
    # Additional palettes added with the game-feature pack.  All values are
    # verified 6-digit hex so normalize_palette() can never install a broken
    # color at runtime.
    "Северное сияние": {
        "BG": "#050D12", "SIDE": "#0A1820", "SURFACE": "#0F2530",
        "SURFACE_HI": "#163545", "BORDER": "#245869", "TEXT": "#E9FDFF",
        "MUTED": "#8FBCC9", "FAINT": "#5A8796", "ACCENT": "#35E0C8",
        "ACCENT_SOFT": "#145B56", "SUCCESS": "#41D69E", "WARN": "#F2C25E",
        "DANGER": "#FF7B93", "CYAN": "#54E0FF",
    },
    "Космос": {
        "BG": "#080611", "SIDE": "#100C1F", "SURFACE": "#181230",
        "SURFACE_HI": "#241B44", "BORDER": "#37295D", "TEXT": "#F3EDFF",
        "MUTED": "#A99BC8", "FAINT": "#75679A", "ACCENT": "#7C5CFF",
        "ACCENT_SOFT": "#34246B", "SUCCESS": "#43D6AE", "WARN": "#F3BE63",
        "DANGER": "#FF759B", "CYAN": "#62C8FF",
    },
    "Пустыня": {
        "BG": "#14100B", "SIDE": "#1E1710", "SURFACE": "#2A2016",
        "SURFACE_HI": "#382B1D", "BORDER": "#533E28", "TEXT": "#FFF6E8",
        "MUTED": "#CDB593", "FAINT": "#92795A", "ACCENT": "#E0A55A",
        "ACCENT_SOFT": "#68461F", "SUCCESS": "#6EC59A", "WARN": "#FFD07A",
        "DANGER": "#F4807E", "CYAN": "#6DBFC9",
    },
    "Лес": {
        "BG": "#080F0B", "SIDE": "#0E1A12", "SURFACE": "#14261A",
        "SURFACE_HI": "#1D3524", "BORDER": "#2C5036", "TEXT": "#EDFFF0",
        "MUTED": "#96BD9E", "FAINT": "#61856A", "ACCENT": "#67D58A",
        "ACCENT_SOFT": "#1C5632", "SUCCESS": "#59E0A1", "WARN": "#E7C569",
        "DANGER": "#FF8195", "CYAN": "#68D5D0",
    },
    "Неон": {
        "BG": "#0A0710", "SIDE": "#110B1B", "SURFACE": "#191028",
        "SURFACE_HI": "#25183B", "BORDER": "#3A2559", "TEXT": "#FFF0FF",
        "MUTED": "#C4A5D6", "FAINT": "#8B6FA3", "ACCENT": "#FF4FD8",
        "ACCENT_SOFT": "#702060", "SUCCESS": "#4FE0B0", "WARN": "#FFD15C",
        "DANGER": "#FF5B7D", "CYAN": "#54E5FF",
    },
    "Розовый закат": {
        "BG": "#150C12", "SIDE": "#201019", "SURFACE": "#2C1622",
        "SURFACE_HI": "#3C1E2E", "BORDER": "#5A2D43", "TEXT": "#FFF1F6",
        "MUTED": "#D3A7BB", "FAINT": "#9A7186", "ACCENT": "#FF8FA8",
        "ACCENT_SOFT": "#743349", "SUCCESS": "#66CBA1", "WARN": "#FFC978",
        "DANGER": "#FF6B7E", "CYAN": "#7CC9DF",
    },
    "Стальной": {
        "BG": "#0B0E12", "SIDE": "#11161C", "SURFACE": "#182028",
        "SURFACE_HI": "#222D38", "BORDER": "#33424F", "TEXT": "#EDF3F8",
        "MUTED": "#97A9B7", "FAINT": "#697B89", "ACCENT": "#8FB8D6",
        "ACCENT_SOFT": "#324C61", "SUCCESS": "#58C6A2", "WARN": "#E8BC6C",
        "DANGER": "#E87E8D", "CYAN": "#7BD2E8",
    },
    "Белый неон": {
        "BG": "#F7F8FC", "SIDE": "#EFF1F8", "SURFACE": "#FFFFFF",
        "SURFACE_HI": "#F1F3FA", "BORDER": "#D7DBEA", "TEXT": "#16182A",
        "MUTED": "#5D6478", "FAINT": "#959BAD", "ACCENT": "#4F46E5",
        "ACCENT_SOFT": "#DCD9FA", "SUCCESS": "#128A67", "WARN": "#B27608",
        "DANGER": "#C83A55", "CYAN": "#167C9E",
    },
}

_HEX = re.compile(r"^#[0-9a-fA-F]{6}$")
_COLOR_OPTIONS = (
    "fg_color", "bg_color", "border_color", "text_color", "hover_color",
    "button_color", "button_hover_color", "progress_color", "selected_color",
    "unselected_color", "placeholder_text_color", "checkmark_color",
    "scrollbar_button_color", "scrollbar_button_hover_color",
    "label_text_color", "text_color_disabled",
)


def theme_names() -> list[str]:
    return list(THEMES)


def normalize_palette(name: str, custom: dict | None = None) -> dict[str, str]:
    """Return a verified palette; unknown names/values fall back safely."""
    palette = dict(THEMES.get(name, THEMES[DEFAULT_THEME]))
    if isinstance(custom, dict):
        for key in PALETTE_KEYS:
            value = custom.get(key)
            if isinstance(value, str) and _HEX.match(value.strip()):
                palette[key] = value.strip()
    return palette


def color_mapping(old: dict[str, str], new: dict[str, str]) -> dict[str, str]:
    """Map every changed old color literal to its new value."""
    return {
        old[key].lower(): new[key]
        for key in PALETTE_KEYS
        if old.get(key, "").lower() != new.get(key, "").lower()
    }


def remap_color(value, mapping: dict[str, str]):
    """Public remapper, also used for Canvas item colors."""
    if isinstance(value, (tuple, list)):
        return tuple(remap_color(item, mapping) for item in value)
    if isinstance(value, str):
        return mapping.get(value.lower(), value)
    return value


def _walk(widget) -> Iterable:
    """Yield a widget and all its Tk/CTk descendants, tolerating destruction."""
    try:
        yield widget
        for child in widget.winfo_children():
            yield from _walk(child)
    except Exception:
        return


def recolor_widgets(root, mapping: dict[str, str]) -> int:
    """Recolor every widget option that still holds an old palette literal."""
    changed = 0
    for widget in _walk(root):
        # SoftButton keeps its base color outside Tk options.
        base = getattr(widget, "_color", None)
        if isinstance(base, str) and base.lower() in mapping:
            new_base = mapping[base.lower()]
            widget._color = new_base
            try:
                widget.retint(new_base)
            except Exception:
                pass
            changed += 1
        for option in _COLOR_OPTIONS:
            try:
                value = widget.cget(option)
            except Exception:
                continue
            if not isinstance(value, (str, tuple, list)):
                continue
            updated = remap_color(value, mapping)
            if updated == value:
                continue
            try:
                widget.configure(**{option: updated})
                changed += 1
            except Exception:
                pass
    return changed


def apply_appearance(mode: str) -> None:
    """Set CTk light/dark/system mode without ever raising to the UI."""
    wanted = str(mode or "System").capitalize()
    if wanted not in ("Dark", "Light", "System"):
        wanted = "System"
    try:
        ctk.set_appearance_mode(wanted)
    except Exception:
        pass


def palette_contrast(palette: dict[str, str]) -> float:
    """Cheap luminance estimate, used by the high-contrast helper."""
    total = 0.0
    for key in ("TEXT", "BG", "SURFACE"):
        value = palette.get(key, "#000000").lstrip("#")
        try:
            r, g, b = (int(value[i:i + 2], 16) for i in (0, 2, 4))
        except Exception:
            continue
        total += (0.299 * r + 0.587 * g + 0.114 * b) / 255
    return total / 3
