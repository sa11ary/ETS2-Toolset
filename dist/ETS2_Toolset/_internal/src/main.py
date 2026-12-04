"""
ETS2 Manager - minimal desktop launcher-style UI.

Features:
  - per-vehicle repair (truck and each trailer separately) + refuel
  - trailers section
  - launch game / quick folders / game.log diagnostics
  - animation layer: glow background, sliding indicator, ring gauge,
    staggered cards, smooth hover/press, toasts with progress
"""

import os
import queue
import re
import sys
import json
import math
import multiprocessing
import time
import random
import hashlib
import shutil
import platform
import threading
import traceback
import subprocess
from pathlib import Path
import tkinter as tk
from tkinter import filedialog, messagebox, colorchooser

import customtkinter as ctk
from PIL import Image, ImageDraw, ImageFilter

from mod_manager import ModManager, ModCategory, inspect_game_install
from save_manager import SaveManager, VehicleState
from sii_decode import invalidate_sii_file, set_sii_cache_enabled
from truck_shop import set_catalog_cache_enabled
from order_import import read_photo_order, read_profile_order, match_order
import save_tools
import game_features
from plugin_manager import PluginManager
from route_overlay import RouteOverlay
from history_store import OrderHistory, add_recent_save, recent_save_paths
from version_check import game_version, version_status
from theme import (
    DEFAULT_THEME, PALETTE_KEYS, THEMES, apply_appearance, color_mapping,
    normalize_palette, recolor_widgets, remap_color, theme_names,
)
from preferences import CHOICES, DEFAULTS, GROUPS, normalize_preferences

# ─── Design system ────────────────────────────────────────────────────────────
BG          = "#0B0B0F"
SIDE        = "#0F0F14"
SURFACE     = "#141419"
SURFACE_HI  = "#1B1B22"
BORDER      = "#24242E"
TEXT        = "#F4F4F7"
MUTED       = "#8A8A99"
FAINT       = "#5C5C69"
ACCENT      = "#7C6CF6"
ACCENT_SOFT = "#3B346E"
SUCCESS     = "#2DD4A0"
WARN        = "#F5B942"
DANGER      = "#FB7185"
CYAN        = "#38BDF8"

APP_NAME = "ETS2 Toolset"
APP_VERSION = "1.1.0"
TAB_ORDER = ("mods", "repair", "trailers", "plugins", "tuner",
             "alt", "graphics", "features", "easter", "settings")

# Level / skills / ADR targets for character presets.  Actual values are always
# merged with the save by save_tools.character_preset_values (never lowered).
CHARACTER_PRESETS = {
    "Новичок": (1, {}, 0),
    "Дальнобойщик": (30, {key: save_tools.MAX_SKILL
                          for key in save_tools.SKILL_KEYS}, 0),
    "ADR 7": (1, {}, 7),
    "Максимум": (100, {key: save_tools.MAX_SKILL
                       for key in save_tools.SKILL_KEYS}, 7),
}

ctk.set_appearance_mode("Dark")
ctk.set_default_color_theme("blue")


def settings_file() -> Path:
    if getattr(sys, "frozen", False):
        return Path(sys.executable).parent / "app_settings.json"
    return Path(__file__).with_name("app_settings.json")


def assets_dir() -> Path:
    """Bundled assets live next to the EXE; in dev they are one level up."""
    if getattr(sys, "frozen", False):
        return Path(getattr(sys, "_MEIPASS", Path(sys.executable).parent)) / "assets"
    return Path(__file__).resolve().parent.parent / "assets"


def load_app_settings() -> dict:
    try:
        return json.loads(settings_file().read_text(encoding="utf-8-sig"))
    except Exception:
        return {}


def save_app_settings(data: dict) -> bool:
    """Atomic settings write: a crash can never leave a half-written JSON."""
    path = settings_file()
    temp = path.with_suffix(".json.tmp")
    try:
        temp.write_text(
            json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(temp, path)
        return True
    except Exception:
        try:
            if temp.exists():
                temp.unlink()
        except Exception:
            pass
        return False


def set_global_palette(palette: dict[str, str]):
    """Publish a palette as the design-system constants used by widgets."""
    glob = globals()
    for key in PALETTE_KEYS:
        if key in palette:
            glob[key] = palette[key]


def color_chooser(initial: str) -> str:
    """Modal color picker that never raises into the UI loop."""
    try:
        result = colorchooser.askcolor(color=initial, title="Выберите цвет")
    except Exception:
        return ""
    return (result[1] or "") if result else ""


def f(size: int, weight: str = "normal") -> ctk.CTkFont:
    return ctk.CTkFont(family="Segoe UI", size=size, weight=weight)


def rgb(color: str) -> tuple[int, int, int]:
    color = color.lstrip("#")
    return tuple(int(color[i:i + 2], 16) for i in (0, 2, 4))


def mix(a: str, b: str, t: float) -> str:
    ra, ga, ba = rgb(a)
    rb, gb, bb = rgb(b)
    return "#%02x%02x%02x" % (
        round(ra + (rb - ra) * t),
        round(ga + (gb - ga) * t),
        round(ba + (bb - ba) * t),
    )


def format_map_info(info: dict) -> str:
    """Render the map label from pure counts (safe on a worker thread)."""
    return (f"Базовая карта: {info['base']} · "
            f"Моды/локальные сохранения: {info['mods']} · "
            f"Итого после объединения: {info['total']}\n"
            f"Источник: {info['source'] or '—'}")


def ease(t: float) -> float:
    return 1 - (1 - t) ** 3


def ease_out_back(t: float) -> float:
    """Slight overshoot for nav/accent motion; settles exactly on target."""
    if t >= 1.0:
        return 1.0
    c1 = 1.25
    return 1.0 + (c1 + 1.0) * (t - 1.0) ** 3 + c1 * (t - 1.0) ** 2


def ease_in_cubic(t: float) -> float:
    return t * t * t


ANIMATIONS_ENABLED = True
INSTANT_BUTTONS = False
# Cheap canvas/place tweens run at 60 fps now.  CTk fg_color tweens still use
# a slower interval below: they redraw rounded rectangles and would otherwise
# cost far more than the visual improvement is worth.
ANIMATION_STEP_MS = 16
BG_ANIMATION_STEP_MS = 33
_SCROLL_UNTIL = 0.0     # hover tweens stay quiet while a scroll animation runs
_ACTIVE_TWEENS: dict[tuple[int, str], tuple[object, object, str]] = {}


def scrolling_now() -> bool:
    """True for a short moment after a wheel notch (used to stop hover flicker)."""
    return time.perf_counter() < _SCROLL_UNTIL


def mark_scrolling(seconds: float = 0.26):
    global _SCROLL_UNTIL
    _SCROLL_UNTIL = max(_SCROLL_UNTIL, time.perf_counter() + seconds)


def set_animations_enabled(enabled: bool):
    global ANIMATIONS_ENABLED
    ANIMATIONS_ENABLED = bool(enabled)


def set_instant_buttons(enabled: bool):
    global INSTANT_BUTTONS
    INSTANT_BUTTONS = bool(enabled)


def tween(widget, tag: str, apply, duration: int = 220,
          delay: int = 0, done=None, interval: int | None = None,
          easing=ease):
    """Animate apply(eased progress); same tag cancels the previous tween."""
    if not hasattr(widget, "_tweens"):
        widget._tweens = {}
    key = (id(widget), tag)
    old = widget._tweens.pop(tag, None)
    _ACTIVE_TWEENS.pop(key, None)
    if old is not None:
        try:
            widget.after_cancel(old)
        except Exception:
            pass
    if not ANIMATIONS_ENABLED or (tag == "bg" and INSTANT_BUTTONS):
        apply(1.0)
        if done:
            done()
        return
    if interval is None:
        interval = BG_ANIMATION_STEP_MS if tag == "bg" else ANIMATION_STEP_MS
    start = time.perf_counter()

    def finish():
        widget._tweens.pop(tag, None)
        _ACTIVE_TWEENS.pop(key, None)

    def step():
        if not widget.winfo_exists():
            finish()
            return
        t = min(1.0, (time.perf_counter() - start) * 1000 / max(duration, 1))
        apply(easing(t))
        if t < 1.0:
            job = widget.after(interval, step)
            widget._tweens[tag] = job
            _ACTIVE_TWEENS[key] = (widget, job, tag)
        else:
            finish()
            if done:
                done()

    if delay:
        job = widget.after(delay, step)
        widget._tweens[tag] = job
        _ACTIVE_TWEENS[key] = (widget, job, tag)
    else:
        step()


def cancel_tweens(tag: str | None = None, *tags: str):
    """Stop running tweens (used on wheel scroll and window close)."""
    wanted = {tag, *tags} if tag is not None else None
    for key in list(_ACTIVE_TWEENS):
        widget, job, old_tag = _ACTIVE_TWEENS[key]
        if wanted is not None and old_tag not in wanted:
            continue
        _ACTIVE_TWEENS.pop(key, None)
        try:
            widget.after_cancel(job)
        except Exception:
            pass
        try:
            widget._tweens.pop(old_tag, None)
        except Exception:
            pass


def glow_image(hex_color: str, size: int = 460, alpha: int = 70) -> ctk.CTkImage:
    """Soft radial glow used as a decorative background layer."""
    r, g, b = rgb(hex_color)
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)
    pad = size // 2
    draw.ellipse((pad // 2, pad // 2, size - pad // 2, size - pad // 2),
                 fill=(r, g, b, alpha))
    img = img.filter(ImageFilter.GaussianBlur(size // 5))
    return ctk.CTkImage(light_image=img, dark_image=img, size=(size, size))


class SoftButton(ctk.CTkFrame):
    """Fully custom animated button (no CTk hover handler fighting the tween)."""

    def __init__(self, master, text: str = "", color: str = ACCENT,
                 hover: str | None = None, command=None, width: int = 100,
                 height: int = 32, corner_radius: int = 8,
                 font=None, text_color: str = TEXT):
        needed = int(len(text) * 8.2) + 36
        width = max(width, needed)
        height = max(height, 32)
        super().__init__(master, fg_color=color, corner_radius=corner_radius,
                         width=width, height=height)
        self._color = color
        self._win_hover = hover or mix(color, "#FFFFFF", 0.15)
        self._command = command
        self._enabled = True
        self._enabled_applied = True
        self.pack_propagate(False)

        self.label = ctk.CTkLabel(self, text=text, font=font or f(11, "bold"),
                                  text_color=text_color)
        self.label.place(relx=0.5, rely=0.5, anchor="center")
        for widget in (self, self.label):
            widget.bind("<Enter>", self._enter)
            widget.bind("<Leave>", self._leave)
            widget.bind("<Button-1>", self._click)
            widget.bind("<ButtonPress-1>", self._press)
            widget.bind("<ButtonRelease-1>", self._release)

    def _enter(self, _e=None):
        if scrolling_now():
            return
        if self._enabled:
            tween(self, "bg", lambda v: self._set_bg(
                mix(self._color, self._win_hover, v)), 170)

    def _leave(self, _e=None):
        if scrolling_now():
            return
        tween(self, "bg", lambda v: self._set_bg(
            mix(self._win_hover if self._enabled else self._color,
                self._color, v)), 220)

    def _press(self, _e=None):
        if self._enabled and not scrolling_now():
            tween(self, "bg", lambda v: self._set_bg(
                mix(self._win_hover, mix(self._color, "#000000", 0.4), v)), 100)

    def _release(self, _e=None):
        if self._enabled and not scrolling_now():
            tween(self, "bg", lambda v: self._set_bg(
                mix(mix(self._color, "#000000", 0.4), self._win_hover, v)), 180)

    def _set_bg(self, color: str):
        if self.cget("fg_color") != color:
            self.configure(fg_color=color)

    def _click(self, _e=None):
        if self._enabled and self._command:
            self._command()

    def set_text(self, text: str):
        if self.label.cget("text") != text:
            self.label.configure(text=text)

    def set_enabled(self, enabled: bool):
        enabled = bool(enabled)
        if enabled == self._enabled and getattr(self, "_enabled_applied", False):
            return
        self._enabled = enabled
        self._enabled_applied = True
        text_color = TEXT if enabled else FAINT
        bg = self._color if enabled else mix(self._color, BG, 0.7)
        if self.label.cget("text_color") != text_color:
            self.label.configure(text_color=text_color)
        if self.cget("fg_color") != bg:
            self.configure(fg_color=bg)

    def retint(self, color: str):
        if color == self._color and self.cget("fg_color") == color:
            return
        self._color = color
        self._win_hover = mix(color, "#FFFFFF", 0.15)
        self.configure(fg_color=color)


class NumberEntry(ctk.CTkEntry):
    """Numeric field with nice thousand separators and a clean raw value."""

    def __init__(self, master, integer: bool = True,
                 allow_suffix: bool = False, **kwargs):
        super().__init__(master, **kwargs)
        self.integer = integer
        self.allow_suffix = allow_suffix
        self.bind("<KeyRelease>", self._format_live)
        self.bind("<FocusOut>", self._format)
        self.bind("<Return>", self._format)

    def _has_suffix(self) -> bool:
        return self.allow_suffix and bool(
            re.search(r"[kкmм]", self.get(), re.IGNORECASE))

    def raw(self) -> str:
        text = self.get().strip().replace("\u00a0", "").replace(" ", "")
        text = text.replace("'", "")
        if self.integer:
            return re.sub(r"[^\d-]", "", text) or "0"
        text = text.replace(",", ".")
        return text if re.fullmatch(r"-?\d*\.?\d*", text) and text not in ("", "-") else "0"

    def _format(self, _event=None):
        if self._has_suffix():
            return
        raw = self.raw()
        if self.integer and re.fullmatch(r"-?\d+", raw):
            self.delete(0, "end")
            self.insert(0, save_tools.format_grouped_spaces(raw))
        elif not self.integer:
            self.delete(0, "end")
            self.insert(0, raw)

    def _format_live(self, _event=None):
        if not self.integer or not self.get().strip() or self._has_suffix():
            return
        raw = self.raw()
        if not re.fullmatch(r"-?\d+", raw):
            return
        formatted = save_tools.format_grouped_spaces(raw)
        if self.get() != formatted:
            self.delete(0, "end")
            self.insert(0, formatted)
            self.icursor("end")


class NavRow(ctk.CTkFrame):
    def __init__(self, master, glyph: str, label: str, key: str, command):
        super().__init__(master, fg_color="transparent", corner_radius=9, height=42)
        self._key, self._command, self._active = key, command, False
        # The constructor already applied the inactive colors, so the first
        # select_tab() only needs to repaint the newly active row.
        self._active_applied = True
        self.glyph = ctk.CTkLabel(self, text=glyph, font=f(16), text_color=MUTED,
                                  width=26, anchor="w")
        self.glyph.pack(side="left", padx=(16, 4))
        self.text = ctk.CTkLabel(self, text=label, font=f(13, "bold"),
                                 text_color=MUTED, anchor="w")
        self.text.pack(side="left", padx=(2, 8))
        for w in (self, self.glyph, self.text):
            w.bind("<Button-1>", self._click)
        self.bind("<Enter>", self._enter)
        self.bind("<Leave>", self._leave)

    def _click(self, _e=None):
        self._command(self._key)

    def _enter(self, _e=None):
        if scrolling_now():
            return
        start = ACCENT_SOFT if self._active else SIDE
        end = SURFACE_HI if self._active else mix(SURFACE_HI, ACCENT_SOFT, 0.3)
        tween(self, "bg", lambda v: self._set_bg(mix(start, end, v)), 160)

    def _leave(self, _e=None):
        if scrolling_now():
            return
        start = SURFACE_HI if self._active else mix(SURFACE_HI, ACCENT_SOFT, 0.3)
        end = ACCENT_SOFT if self._active else SIDE
        tween(self, "bg", lambda v: self._set_bg(mix(start, end, v)), 220)

    def _set_bg(self, color: str):
        if self.cget("fg_color") != color:
            self.configure(fg_color=color)

    def set_active(self, active: bool):
        active = bool(active)
        # CTkFrame/CTkLabel.configure() redraws rounded rectangles with regex
        # shape parsing.  Re-applying the same color to eleven nav rows on
        # every tab switch cost over a second, so only touch what changed.
        if active == self._active and self._active_applied:
            return
        self._active = active
        self._active_applied = True
        fg = ACCENT_SOFT if active else "transparent"
        glyph_color = ACCENT if active else MUTED
        text_color = TEXT if active else MUTED
        if self.cget("fg_color") != fg:
            self.configure(fg_color=fg)
        if self.glyph.cget("text_color") != glyph_color:
            self.glyph.configure(text_color=glyph_color)
        if self.text.cget("text_color") != text_color:
            self.text.configure(text_color=text_color)


class RingGauge(ctk.CTkCanvas):
    """Animated circular health gauge."""

    def __init__(self, master, size: int = 116):
        super().__init__(master, width=size, height=size, bg=BG,
                         highlightthickness=0)
        self._value = 0.0
        self._size = size
        pad = 12
        box = (pad, pad, size - pad, size - pad)
        self.create_arc(box, start=90, extent=-360, style="arc",
                        outline=BORDER, width=9)
        self.arc = self.create_arc(box, start=90, extent=0, style="arc",
                                   outline=SUCCESS, width=9, tags="value")
        self.number = self.create_text(size / 2, size / 2 - 6, text="—",
                                       font=("Segoe UI", 24, "bold"), fill=TEXT)
        self.caption = self.create_text(size / 2, size / 2 + 20, text="СОСТОЯНИЕ",
                                        font=("Segoe UI", 8), fill=FAINT)

    def set_value(self, pct: int):
        color = SUCCESS if pct > 80 else (WARN if pct > 50 else DANGER)
        self.itemconfigure(self.arc, outline=color)
        target = pct / 100
        start = self._value

        def apply(progress: float):
            current = start + (target - start) * progress
            self.itemconfigure(self.arc, extent=-360 * current)
            self.itemconfigure(self.number, text=f"{int(current * 100)}%")

        tween(self, "ring", apply, 650)
        self._value = target


class SnowOverlay(tk.Toplevel):
    """Lightweight transparent layer with falling snow (no garland)."""

    MAGIC = "#010203"          # rendered fully transparent by Windows

    def __init__(self, master, flakes: int = 26):
        super().__init__(master)
        self.master_win = master
        self.overrideredirect(True)
        self.attributes("-topmost", True)    # только над активным окном приложения;
                                             # при потере фокуса слой скрывается
        self.attributes("-transparentcolor", self.MAGIC)
        self.configure(bg=self.MAGIC)
        self.canvas = tk.Canvas(self, bg=self.MAGIC, highlightthickness=0, bd=0)
        self.canvas.pack(fill="both", expand=True)
        self.canvas.bind("<MouseWheel>", self._on_wheel)
        master.bind("<FocusIn>", lambda _e: self._set_focus(True))
        master.bind("<FocusOut>", lambda _e: self._set_focus(False))

        self._focused = True
        self.snow_on = True
        self._hidden = False
        self._win_w = 1180
        self._win_h = 750
        self._flakes: list[dict] = []

        for _ in range(flakes):
            depth = random.random()
            radius = 1.0 + depth * 2.3
            shade = random.choice(("#ffffff", "#dbeafe", "#bfdbfe", "#93c5fd"))
            item = self.canvas.create_oval(
                0, 0, radius * 2, radius * 2, fill=shade, outline="")
            self._flakes.append({
                "item": item,
                "x": random.uniform(0, self._win_w),
                "y": random.uniform(-self._win_h, self._win_h),
                "r": radius,
                "speed": 0.5 + depth * 2.1,
                "sway": 0.3 + depth * 1.1,
                "phase": random.uniform(0, 6.28),
                "shade": shade,
            })

        self.follow()
        self._tick()

    def _set_focus(self, focused: bool):
        self._focused = focused

    def _on_wheel(self, event):
        """Forward the wheel to the active view's scrollable frame."""
        app = self.master_win
        tab = getattr(app, "current_tab", "")
        frames = {
            "mods": getattr(app, "mod_scroll", None),
            "trailers": getattr(app, "trailer_scroll", None),
            "settings": getattr(app, "settings_scroll", None),
            "tuner": getattr(app, "tuner_scroll", None),
        }
        frame = frames.get(tab)
        if frame is not None and hasattr(frame, "_parent_canvas"):
            step = -1 if event.delta > 0 else 1
            frame._parent_canvas.yview_scroll(step * 3, "units")

    def follow(self):
        x, y = self.master_win.winfo_x(), self.master_win.winfo_y()
        w, h = self.master_win.winfo_width(), self.master_win.winfo_height()
        if w < 10 or h < 10:
            return
        self._win_w, self._win_h = w, h
        self.geometry(f"{w}x{h}+{x}+{y}")

    def _tick(self):
        try:
            if not self.winfo_exists() or not self.master_win.winfo_exists():
                return
            iconic = self.master_win.state() == "iconic"
            visible = self._focused and not iconic
            if self._hidden == visible:
                self._hidden = not visible
                self.deiconify() if visible else self.withdraw()
            if visible:
                x, y = self.master_win.winfo_x(), self.master_win.winfo_y()
                w, h = self.master_win.winfo_width(), self.master_win.winfo_height()
                if (w, h) != (self._win_w, self._win_h) or self.winfo_x() != x or self.winfo_y() != y:
                    self._win_w, self._win_h = w, h
                    self.geometry(f"{w}x{h}+{x}+{y}")

                for f in self._flakes:
                    if not self.snow_on:
                        self.canvas.itemconfigure(f["item"], state="hidden")
                        continue
                    f["y"] += f["speed"]
                    f["phase"] += 0.02
                    drift = math.sin(f["phase"]) * f["sway"]
                    f["x"] += drift
                    if f["y"] > self._win_h + 8:
                        f["y"] = random.uniform(-30, -5)
                        f["x"] = random.uniform(0, self._win_w)
                    if f["x"] < -8:
                        f["x"] = self._win_w + 5
                    elif f["x"] > self._win_w + 8:
                        f["x"] = -5
                    self.canvas.coords(f["item"], f["x"] - f["r"], f["y"] - f["r"],
                                       f["x"] + f["r"], f["y"] + f["r"])
                    self.canvas.itemconfigure(f["item"], state="normal")
            self.after(50, self._tick)
        except Exception:
            pass

    def set_snow(self, enabled: bool):
        self.snow_on = enabled


class OrderPreviewDialog(ctk.CTkToplevel):
    """Preview of an imported order, with a direction switch for photos."""

    def __init__(self, master, matches, unmatched, source: str, on_apply,
                 allow_reverse: bool = False):
        super().__init__(master)
        self.title("Импорт порядка модов")
        self.geometry("700x560")
        self.transient(master)
        self.configure(fg_color=BG)
        self.after(120, self.grab_set)

        self.matches = list(matches)
        self.unmatched = unmatched
        self.on_apply = on_apply
        # Photos are read bottom-to-top by default (ETS2 load direction)
        self.reverse = bool(allow_reverse)
        if self.reverse:
            self.matches.reverse()

        head = ctk.CTkFrame(self, fg_color=SURFACE, corner_radius=12)
        head.pack(fill="x", padx=18, pady=(18, 10))
        ctk.CTkLabel(head, text=f"Распознано: {source}", font=f(15, "bold"),
                     text_color=TEXT, anchor="w").pack(anchor="w", padx=18, pady=(12, 2))
        self.lbl_count = ctk.CTkLabel(head, text="", font=f(11),
                                      text_color=MUTED, anchor="w")
        self.lbl_count.pack(anchor="w", padx=18, pady=(0, 12))

        if allow_reverse:
            ctk.CTkLabel(head, text="НАПРАВЛЕНИЕ ЧТЕНИЯ", font=f(9),
                         text_color=FAINT).pack(anchor="w", padx=18, pady=(0, 4))
            self.btn_direction = SoftButton(
                head, color=ACCENT_SOFT,
                text="⇅  снизу вверх" if self.reverse else "⇅  сверху вниз",
                width=160, height=28, corner_radius=7, font=f(9),
                command=self._toggle_direction)
            self.btn_direction.pack(anchor="w", padx=18, pady=(0, 10))

        self.scroll = ctk.CTkScrollableFrame(self, fg_color=SURFACE, corner_radius=12)
        self.scroll.pack(fill="both", expand=True, padx=18, pady=(0, 10))
        self._render_rows()

        if unmatched:
            ctk.CTkLabel(
                self,
                text=f"Остальные {len(unmatched)} активных модов останутся внизу списка.",
                font=f(10), text_color=FAINT).pack(anchor="w", padx=24, pady=(0, 6))

        buttons = ctk.CTkFrame(self, fg_color="transparent")
        buttons.pack(fill="x", padx=18, pady=(0, 18))
        SoftButton(buttons, color=SUCCESS, text="✓  Применить", width=140, height=36,
                   corner_radius=9, font=f(11, "bold"),
                   command=lambda: (self.on_apply(self.matches, self.unmatched),
                                    self.destroy())).pack(side="right", padx=6)
        SoftButton(buttons, color=SURFACE_HI, text="Отмена", width=100, height=36,
                   corner_radius=9, font=f(11), command=self.destroy).pack(side="right")
        self._update_count()

    def _update_count(self):
        found = sum(1 for _n, m, _s in self.matches if m is not None)
        self.lbl_count.configure(
            text=f"Найдено модов: {found} из {len(self.matches)}. "
                 f"Порядок: {'снизу вверх' if self.reverse else 'сверху вниз'}.")

    def _toggle_direction(self):
        self.reverse = not self.reverse
        self.matches.reverse()
        self.btn_direction.set_text(
            "⇅  снизу вверх" if self.reverse else "⇅  сверху вниз")
        self._update_count()
        self._render_rows()

    def _render_rows(self):
        for w in self.scroll.winfo_children():
            w.destroy()
        for idx, (name, mod, score) in enumerate(self.matches, 1):
            row = ctk.CTkFrame(self.scroll, fg_color=mix(BG, SURFACE_HI, 0.5),
                               corner_radius=8)
            row.pack(fill="x", padx=8, pady=3)
            ctk.CTkLabel(row, text=f"{idx:02d}",
                         font=ctk.CTkFont(family="Consolas", size=11),
                         text_color=FAINT, width=30).pack(side="left", padx=(10, 4))
            ctk.CTkLabel(row, text=name[:62], font=f(11), text_color=TEXT,
                         anchor="w", width=290).pack(side="left", padx=4)
            ctk.CTkLabel(row, text="→", font=f(12), text_color=FAINT).pack(
                side="left", padx=6)
            if mod is not None:
                text = mod.name[:52] + f"  ({int(score * 100)}%)"
                color = SUCCESS if score > 0.75 else WARN
            else:
                text = "не найден среди установленных"
                color = DANGER
            ctk.CTkLabel(row, text=text, font=f(10), text_color=color,
                         anchor="w").pack(side="left", fill="x", expand=True, padx=4)


class ProfileManagerDialog(ctk.CTkToplevel):
    """Browse detected profiles without changing how saves are loaded."""

    def __init__(self, app):
        super().__init__(app)
        self.app = app
        self.title(f"Профили · {'ATS' if app.game == 'ats' else 'ETS2'}")
        self.geometry("920x560")
        self.minsize(720, 420)
        self.transient(app)
        self.configure(fg_color=BG)
        self.after(120, self.grab_set)

        head = ctk.CTkFrame(self, fg_color=SURFACE, corner_radius=12)
        head.pack(fill="x", padx=18, pady=(18, 10))
        self.lbl_count = ctk.CTkLabel(head, text="Обнаружено профилей: …",
                                      font=f(15, "bold"), text_color=TEXT,
                                      anchor="w")
        self.lbl_count.pack(anchor="w", padx=18, pady=(12, 2))
        ctk.CTkLabel(head, text="Идентификатор папки · сохранения · время последнего",
                     font=f(10), text_color=MUTED,
                     anchor="w").pack(anchor="w", padx=18, pady=(0, 12))

        self.scroll = ctk.CTkScrollableFrame(
            self, fg_color=SURFACE, corner_radius=12,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.scroll.pack(fill="both", expand=True, padx=18, pady=(0, 10))
        ctk.CTkLabel(self.scroll, text="Читаю профили…",
                     font=f(11), text_color=MUTED).pack(padx=18, pady=24)
        if hasattr(app, "_run_heavy"):
            self.after(60, lambda: app._run_heavy(
                "Профили", self._collect_rows, self._populate_rows))

        footer = ctk.CTkFrame(self, fg_color="transparent")
        footer.pack(fill="x", padx=18, pady=(0, 18))
        SoftButton(footer, color=SURFACE_HI, text="Закрыть", width=110, height=32,
                   corner_radius=8, font=f(10), command=self.destroy).pack(side="right")

    def _collect_rows(self):
        """Disk work for the profile browser; runs on the heavy-work thread."""
        rows = []
        manager = self.app.save_mgr
        for pid, name in manager.get_profiles():
            saves = manager.get_saves(pid)
            mtimes = []
            for save_path, _display in saves:
                try:
                    mtimes.append(Path(save_path).stat().st_mtime)
                except OSError:
                    pass
            latest = (time.strftime("%Y-%m-%d %H:%M", time.localtime(max(mtimes)))
                      if mtimes else "—")
            path = manager.profile_roots.get(pid)
            if path is None and manager.ets2_docs_path:
                path = manager.ets2_docs_path / "profiles" / pid
            rows.append((pid, name, len(saves), latest, str(path) if path else "—"))
        return rows

    def _populate_rows(self, rows):
        if not self.winfo_exists():
            return
        for widget in self.scroll.winfo_children():
            widget.destroy()
        self.lbl_count.configure(text=f"Обнаружено профилей: {len(rows)}")
        if not rows:
            ctk.CTkLabel(self.scroll, text="Для этой игры профили не найдены",
                         font=f(11), text_color=MUTED).pack(padx=18, pady=24)
            return
        for row in rows:
            self._add_row(*row)

    def _add_row(self, pid: str, name: str, save_count: int = 0,
                 latest: str = "—", path_text: str = "—"):
        row = ctk.CTkFrame(self.scroll, fg_color=mix(BG, SURFACE_HI, 0.5),
                           corner_radius=9)
        row.pack(fill="x", padx=8, pady=4)
        row.grid_columnconfigure(0, weight=1)
        info = ctk.CTkFrame(row, fg_color="transparent")
        info.grid(row=0, column=0, sticky="ew", padx=(14, 6), pady=(9, 4))
        ctk.CTkLabel(info, text=f"{name} · {pid}", font=f(12, "bold"),
                     text_color=TEXT, anchor="w").pack(anchor="w")
        ctk.CTkLabel(info,
                     text=f"Сохранений: {save_count} · Последнее: {latest}",
                     font=f(10), text_color=MUTED, anchor="w").pack(anchor="w")
        ctk.CTkLabel(info, text=f"Путь: {path_text}", font=f(9),
                     text_color=FAINT, anchor="w", wraplength=560,
                     justify="left").pack(anchor="w")
        buttons = ctk.CTkFrame(row, fg_color="transparent")
        buttons.grid(row=0, column=1, sticky="ns", padx=(6, 12))
        SoftButton(buttons, color=ACCENT, text="Выбрать", width=78, height=28,
                   corner_radius=7, font=f(9),
                   command=lambda p=pid: self._choose(p)).pack(pady=(8, 2))
        SoftButton(buttons, color=SURFACE_HI, text="Папка", width=78, height=28,
                   corner_radius=7, font=f(9),
                   command=lambda p=path_text: self._open_folder(p)).pack(pady=2)
        SoftButton(buttons, color=SURFACE_HI, text="Путь", width=78, height=28,
                   corner_radius=7, font=f(9),
                   command=lambda p=path_text: self._copy_path(p)).pack(pady=(2, 8))

    def _choose(self, pid: str):
        self.app._select_profile_by_id(pid)
        self.destroy()

    def _open_folder(self, path: str):
        if path == "—" or not Path(path).is_dir():
            self.app.toast("Папка не найдена", path, "warn")
            return
        if not self.app.mod_mgr.open_folder(Path(path)):
            try:
                subprocess.Popen(["explorer", path])
            except Exception as exc:
                self.app.toast("Не удалось открыть", str(exc), "error")

    def _copy_path(self, path: str):
        try:
            self.clipboard_clear()
            self.clipboard_append(path)
            self.update_idletasks()
            self.app.toast("Путь скопирован", path, "success")
        except Exception as exc:
            self.app.toast("Не удалось скопировать", str(exc), "error")


class ETS2ManagerApp(ctk.CTk):
    def __init__(self):
        super().__init__()
        self.title(APP_NAME)
        try:
            self.iconbitmap(str(assets_dir() / "app_icon.ico"))
        except Exception:
            pass
        self.geometry("1360x880")
        self.minsize(1150, 740)
        self.configure(fg_color=BG)

        self.app_settings = load_app_settings()
        # Theme must be resolved before any widget is created so captured
        # colors and CTk's light/dark mode match the saved palette.
        self.theme_name = self.app_settings.get("theme_name", DEFAULT_THEME)
        self.theme_custom = dict(self.app_settings.get("theme_custom", {}) or {})
        self.theme_mode = self.app_settings.get("theme_mode", "System")
        self._palette = normalize_palette(self.theme_name, self.theme_custom)
        set_global_palette(self._palette)
        apply_appearance(self.theme_mode)
        self.configure(fg_color=BG)
        self.prefs = normalize_preferences(self.app_settings.get("prefs", {}))
        self.animations_enabled = bool(self.app_settings.get("animations", True))
        self._tooltip_handlers: list = []
        set_animations_enabled(self.animations_enabled
                               and not self.prefs["reduce_motion"])
        set_instant_buttons(bool(self.prefs["instant_buttons"])
                            or bool(self.prefs["low_memory"]))
        set_sii_cache_enabled(bool(self.prefs["save_cache"]))
        set_catalog_cache_enabled(bool(self.prefs["catalog_cache"]))
        try:
            ctk.set_widget_scaling(float(self.prefs["ui_scale"]))
            self.attributes("-topmost", bool(self.prefs["always_on_top"]))
        except Exception:
            pass
        saved_geometry = self.app_settings.get("window_geometry")
        if self.prefs["remember_geometry"] and isinstance(saved_geometry, str) \
                and re.fullmatch(r"\d+x\d+\+\d+\+\d+", saved_geometry):
            try:
                self.geometry(saved_geometry)
            except Exception:
                pass
        self.game = self.app_settings.get("game", "ets2")
        if self.game not in ("ets2", "ats"):
            self.game = "ets2"
        self.game_availability = self._detect_game_availability()
        # A remembered game that is no longer installed should not trap the
        # user in a dead view.  Fall back once to the other game when it is
        # actually present; never switch away from a valid selection.
        if self.game_availability[self.game].state == "missing":
            other = "ats" if self.game == "ets2" else "ets2"
            if self.game_availability[other].state != "missing":
                self.game = other
                self.app_settings["game"] = other
        self.mod_mgr = ModManager(self.game)
        self.plugin_mgr = PluginManager(self.game)
        saved_hidden = self.app_settings.get("plugins_hidden", {}).get(self.game, [])
        self.plugin_mgr.hidden = set(saved_hidden)
        saved_docs = self.app_settings.get("docs", {}).get(self.game)
        if saved_docs and Path(saved_docs).exists():
            self.mod_mgr.set_docs_path(saved_docs)
        saved_steam = self.app_settings.get("steam_workshop")
        if saved_steam and Path(saved_steam).exists():
            self.mod_mgr.set_steam_path(saved_steam)
        self.save_mgr = SaveManager(self.mod_mgr.ets2_docs_path, self.game)
        self.save_mgr.backup_retention = max(
            1, min(50, int(self.prefs["backup_retention"])))

        self.current_tab = "mods"
        self._toast = None
        self._pulse_on = False
        self._saves_map = {}
        self._repair_profiles_map = {}
        self._map_reference_cache = {}
        self._map_details_cache = {}
        self._map_details_toast = False
        self._order_history = None
        self._order_history_key = ""
        self._mod_filter = ""
        self._mod_search_after = None
        self._mod_index_map = []
        self._recent_saves_map = {}
        self._easter_choice = None
        self._part_bars = {}
        self._part_labels = {}
        self.vehicles: list[VehicleState] = []
        self.selected_unit_id: str = ""
        self.launch_args = self.app_settings.get("launch_args", "")

        # Heavy save/profile work runs off the Tk thread.  Results are queued
        # and applied here on the next UI tick, so the window never freezes.
        self._persist_job = None
        self._mod_render_job = None
        self._plugins_cache = None
        self._heavy_queue: queue.Queue = queue.Queue()
        self._heavy_token = 0
        self._heavy_label = ""
        self._heavy_lock = threading.Lock()

        self._build_shell()
        self._build_mods_view()
        self._build_repair_view()
        self._build_trailers_view()
        self._build_plugins_view()
        self._build_tuner_view()
        self._build_alt_view()
        self._build_graphics_view()
        self._build_features_view()
        self._build_easter_view()
        self._build_settings_view()

        self.grid_columnconfigure(1, weight=1)
        self.grid_rowconfigure(0, weight=1)
        self.snow = None  # snow effect removed
        self.route_overlay = RouteOverlay(self, self.game)
        self.protocol("WM_DELETE_WINDOW", self._on_close)
        self._install_wheel_activity()
        self.select_tab("mods")
        self._install_shortcuts()
        self._update_clock()
        self._load_custom_cities()
        self.route_overlay.set_history_enabled(bool(self.prefs["overlay_history"]))
        self._install_auto_refresh()
        self.after(120, self._startup_extras)
        # Let the window appear first; profile/mod/save discovery follows.
        self.after(80, self._drain_heavy)
        self.after(50, self._initial_load)
        # Fill the expensive truck catalog cache only after the first paint,
        # so the window opens immediately and the shop opens instantly later.
        self.after(160, self._warm_startup_caches)

    def _warm_startup_caches(self):
        """Build read-only catalogs in a daemon thread after the UI is visible.

        This deliberately uses more background CPU during the first seconds,
        but removes the long pause the first time "Покупка Фур" is opened.
        It never touches Tk widgets or game files.
        """
        if not self.prefs.get("catalog_cache", True):
            return

        def work():
            try:
                from truck_shop import TruckCatalog
                exe = self.mod_mgr.game_exe_path()
                if exe and Path(exe).is_file():
                    TruckCatalog.from_install(self.game, exe)
            except Exception:
                pass  # cache warming is best-effort; normal load still works

        threading.Thread(target=work, daemon=True,
                         name="ets2-manager-warm").start()

    def _custom_cities_file(self) -> Path:
        return Path.home() / "Documents" / ".ets2_toolset" / "route_cities.json"

    def _load_custom_cities(self):
        if not self.prefs["overlay_custom_cities"]:
            return
        try:
            data = json.loads(self._custom_cities_file().read_text(encoding="utf-8-sig"))
            cities = data if isinstance(data, list) else data.get("cities", [])
            self.route_overlay.set_cities(cities)
        except Exception:
            pass

    def _startup_extras(self):
        """Optional startup actions, all deferred until the UI is idle."""
        if self.prefs["remember_tab"]:
            saved_tab = self.app_settings.get("remembered_tab")
            if saved_tab in TAB_ORDER and saved_tab != self.current_tab:
                self.select_tab(saved_tab)
        if self.prefs["log_on_start"]:
            self.after(200, self._check_log)
        if self.prefs["version_on_start"]:
            self.after(300, self._t_version)
        if self.prefs["auto_load_save"]:
            paths = recent_save_paths(self.app_settings, self.game)
            if paths:
                self.after(400, lambda p=paths[0]: self._load_selected_save(p))

    def _on_close(self):
        try:
            for cancel in self._tooltip_handlers:
                cancel()
            self._tooltip_handlers = []
        except Exception:
            pass
        try:
            if getattr(self, "_auto_refresh_job", None):
                self.after_cancel(self._auto_refresh_job)
                self._auto_refresh_job = None
        except Exception:
            pass
        try:
            if getattr(self, "_heavy_job", None):
                self.after_cancel(self._heavy_job)
                self._heavy_job = None
        except Exception:
            pass
        try:
            if getattr(self, "_persist_job", None):
                self.after_cancel(self._persist_job)
                self._persist_job = None
        except Exception:
            pass
        try:
            if getattr(self, "_mod_render_job", None):
                self.after_cancel(self._mod_render_job)
                self._mod_render_job = None
        except Exception:
            pass
        cancel_tweens()
        if self.prefs["remember_geometry"]:
            try:
                self.app_settings["window_geometry"] = self.geometry()
            except Exception:
                pass
            self._persist_settings()
        try:
            if getattr(self, "_clock_job", None):
                self.after_cancel(self._clock_job)
        except Exception:
            pass
        try:
            self.route_overlay.shutdown()
        except Exception:
            pass
        self.destroy()

    # ─── Wheel handling ──────────────────────────────────────────────────────

    def _install_wheel_activity(self):
        """Mark wheel activity without touching CTk's own wheel bindings.

        CTkScrollableFrame registers one ``bind_all("<MouseWheel>", ..., add=True)``
        handler per scroll frame.  Replacing that script (the old smoother did)
        removed every native handler and broke scrolling in tabs and dialogs.
        This handler is additive and never returns ``break``, so the native
        scroll path stays exactly as CTk implemented it.
        """
        try:
            self.bind_all("<MouseWheel>", self._wheel_activity, add=True)
        except Exception:
            pass

    @staticmethod
    def _wheel_activity(_event=None):
        # Hover highlights firing during CTk's native wheel steps are what
        # looked like scroll artifacts.  Stop them immediately, not just
        # suppress new ones; scrolling itself stays fully native.
        cancel_tweens("bg", "bar")
        mark_scrolling(0.3)

    def _detect_game_availability(self) -> dict:
        """Check both games once; a custom documents path counts as present."""
        saved_docs = self.app_settings.get("docs", {})
        result = {}
        for key in ("ets2", "ats"):
            override = saved_docs.get(key)
            path = Path(override) if override and Path(override).exists() else None
            result[key] = inspect_game_install(key, docs_path=path)
        return result

    def _refresh_game_availability(self):
        self.game_availability = self._detect_game_availability()
        return self.game_availability

    def _persist_settings(self):
        docs = self.app_settings.setdefault("docs", {})
        if self.mod_mgr.ets2_docs_path:
            docs[self.game] = str(self.mod_mgr.ets2_docs_path)
        if self.mod_mgr.steam_workshop_path:
            self.app_settings["steam_workshop"] = str(self.mod_mgr.steam_workshop_path)
        self.app_settings["game"] = self.game
        self.app_settings["animations"] = self.animations_enabled
        self.app_settings["theme_name"] = self.theme_name
        self.app_settings["theme_custom"] = dict(self.theme_custom)
        self.app_settings["theme_mode"] = self.theme_mode
        self.app_settings["prefs"] = dict(self.prefs)
        if self.prefs["remember_profile"] and hasattr(self, "combo_profiles"):
            try:
                self.app_settings["remembered_profile"] = self.combo_profiles.get()
            except Exception:
                pass
        hidden = self.app_settings.setdefault("plugins_hidden", {})
        hidden[self.game] = sorted(self.plugin_mgr.hidden)
        save_app_settings(self.app_settings)

    def _schedule_persist_settings(self):
        """Coalesce rapid preference toggles into one disk write."""
        try:
            if getattr(self, "_persist_job", None):
                return
            self._persist_job = self.after(250, self._flush_persist_settings)
        except Exception:
            self._persist_settings()

    def _flush_persist_settings(self):
        self._persist_job = None
        self._persist_settings()

    # ─── Preferences ───────────────────────────────────────────────────────────

    def pref(self, key: str, default=None):
        """Safe preference read; never raises for an unknown key."""
        return self.prefs.get(key, DEFAULTS.get(key, default))

    def _set_pref(self, key: str, value):
        """Validate, store, apply and persist one preference."""
        if getattr(self, "_pref_updating", False):
            return
        proposed = dict(self.prefs)
        proposed[key] = value
        self.prefs = normalize_preferences(proposed)
        self._apply_preferences(key)
        self._schedule_persist_settings()

    def _apply_preferences(self, changed: str | None = None):
        """Apply global preference side effects without rebuilding the app."""
        set_animations_enabled(self.animations_enabled
                               and not self.prefs["reduce_motion"])
        set_instant_buttons(bool(self.prefs["instant_buttons"])
                            or bool(self.prefs["low_memory"]))
        set_sii_cache_enabled(bool(self.prefs["save_cache"]))
        set_catalog_cache_enabled(bool(self.prefs["catalog_cache"]))
        try:
            self.save_mgr.backup_retention = max(
                1, min(50, int(self.prefs["backup_retention"])))
        except Exception:
            pass
        try:
            ctk.set_widget_scaling(float(self.prefs["ui_scale"]))
            self.attributes("-topmost", bool(self.prefs["always_on_top"]))
        except Exception:
            pass
        try:
            if self.prefs["hide_glows"]:
                for key in ("glow_a", "glow_b"):
                    widget = getattr(self, key, None)
                    if widget is not None:
                        widget.place_forget()
            elif getattr(self, "glow_a", None) is not None:
                self.glow_a.place(relx=1.0, rely=0.0, x=-80, y=-180)
                self.glow_b.place(x=-140, rely=1.0, y=-160)
        except Exception:
            pass
        if changed in ("keyboard_shortcuts", "overlay_hotkey"):
            self._install_shortcuts()
        if changed in ("accent_nav", "show_tips"):
            self.select_tab(self.current_tab)
        if changed == "status_clock":
            self._update_clock()
        if changed == "overlay_custom_cities":
            self._load_custom_cities()
        if changed in ("mod_sort", "mod_active_only", "mod_conflicts_only",
                       "mod_show_version", "compact_cards"):
            if self.current_tab == "mods":
                self._render_mod_list()
        if changed in ("plugin_sort", "plugin_enabled_first", "plugin_show_size",
                       "compact_cards"):
            if self.current_tab == "plugins":
                self._render_plugins()
        if changed in ("trailer_damaged_only", "compact_cards"):
            if self.current_tab == "trailers":
                self._render_trailers()
        if changed == "money_quick":
            self._refresh_money_quick()
        if changed == "money_format":
            self._refresh_money_display()
        if changed in ("skill_presets", "graphics_custom"):
            self._refresh_optional_panels()
        if changed == "order_history_limit" and self.current_tab == "mods":
            self._refresh_order_history()
        if changed == "overlay_history":
            self.route_overlay.set_history_enabled(bool(self.prefs["overlay_history"]))
        if changed in ("auto_refresh", "refresh_interval_s"):
            self._install_auto_refresh()
        self._refresh_pref_widgets()

    def _money_display(self, value) -> str:
        """Format money for the entry according to the chosen preference."""
        try:
            amount = int(value)
        except Exception:
            return str(value)
        if self.pref("money_format", "space") == "raw":
            return str(amount)
        return save_tools.format_grouped_spaces(amount)

    def _refresh_money_quick(self):
        row = getattr(self, "money_row", None)
        if row is None:
            return
        if self.pref("money_quick", True):
            row.grid()
        else:
            row.grid_remove()

    def _refresh_money_display(self):
        entry = getattr(self, "entry_money", None)
        if entry is None:
            return
        amount = save_tools.parse_money_input(entry.get())
        if amount is None:
            return
        entry.delete(0, "end")
        entry.insert(0, self._money_display(amount))

    def _refresh_optional_panels(self):
        presets = getattr(self, "presets_row", None)
        if presets is not None:
            if self.pref("skill_presets", True):
                presets.grid()
            else:
                presets.grid_remove()
        custom = getattr(self, "gfx_custom_card", None)
        if custom is not None:
            if self.pref("graphics_custom", True):
                custom.grid()
            else:
                custom.grid_remove()

    def _install_auto_refresh(self):
        try:
            if getattr(self, "_auto_refresh_job", None):
                self.after_cancel(self._auto_refresh_job)
        except Exception:
            pass
        self._auto_refresh_job = None
        if not self.pref("auto_refresh", False):
            return
        seconds = max(15, min(900, int(self.pref("refresh_interval_s", 60))))
        self._auto_refresh_job = self.after(seconds * 1000, self._auto_refresh_tick)

    def _auto_refresh_tick(self):
        self._auto_refresh_job = None
        if self.pref("auto_refresh", False):
            self._load_game_snapshot("Автообновление")
        self._install_auto_refresh()

    def _attach_tooltip(self, widget, text: str):
        """Small opt-out tooltip driven by the tooltip_delay preference."""
        if not text:
            return
        holder: dict = {}

        def cancel():
            job = holder.pop("job", None)
            if job is not None:
                try:
                    self.after_cancel(job)
                except Exception:
                    pass
            tip = holder.pop("tip", None)
            if tip is not None:
                try:
                    tip.destroy()
                except Exception:
                    pass

        def show():
            holder.pop("job", None)
            try:
                if not widget.winfo_exists():
                    return
                tip = tk.Toplevel(self)
                tip.wm_overrideredirect(True)
                tip.attributes("-topmost", True)
                tip.configure(bg=BORDER)
                ctk.CTkLabel(tip, text=text, font=f(9), fg_color=BORDER,
                             text_color=TEXT, corner_radius=6,
                             justify="left").pack(padx=8, pady=5)
                tip.wm_geometry(f"+{widget.winfo_pointerx() + 16}"
                                f"+{widget.winfo_pointery() + 16}")
                holder["tip"] = tip
            except Exception:
                pass

        def enter(_event=None):
            cancel()
            delay = max(0, min(2000, int(self.pref("tooltip_delay", 400))))
            holder["job"] = self.after(delay, show)

        widget.bind("<Enter>", enter)
        widget.bind("<Leave>", lambda _event: cancel())
        self._tooltip_handlers.append(cancel)

    def _refresh_pref_widgets(self):
        self._pref_updating = True
        for key, widget in getattr(self, "pref_widgets", {}).items():
            try:
                if isinstance(widget, ctk.CTkSwitch):
                    widget.select() if self.prefs[key] else widget.deselect()
                elif isinstance(widget, ctk.CTkComboBox):
                    widget.set(str(self.prefs[key]))
                elif isinstance(widget, ctk.CTkEntry):
                    widget.delete(0, "end")
                    widget.insert(0, str(self.prefs[key]))
                elif isinstance(widget, ctk.CTkSlider):
                    widget.set(float(self.prefs[key]))
            except Exception:
                continue
        self._pref_updating = False

    def _install_shortcuts(self):
        """Ctrl+1..9/0 switch tabs; Ctrl+R reloads when enabled."""
        for index, key in enumerate(TAB_ORDER[:10], start=1):
            sequence = f"<Control-Key-{index if index < 10 else 0}>"
            try:
                self.unbind(sequence)
                if self.prefs["keyboard_shortcuts"]:
                    self.bind(sequence,
                              lambda _e, tab=key: self.select_tab(tab))
            except Exception:
                pass

    def _update_clock(self):
        label = getattr(self, "lbl_clock", None)
        if label is None:
            return
        if self.prefs["status_clock"]:
            label.pack(fill="x", padx=14, pady=(0, 6))
            label.configure(text=time.strftime("%H:%M:%S  %d.%m"))
            if not getattr(self, "_clock_job", None):
                self._clock_job = self.after(1000, self._clock_tick)
        else:
            label.pack_forget()

    def _clock_tick(self):
        self._clock_job = None
        if not self.prefs["status_clock"]:
            return
        label = getattr(self, "lbl_clock", None)
        if label is not None and label.winfo_exists():
            try:
                label.configure(text=time.strftime("%H:%M:%S  %d.%m"))
            except Exception:
                return
        self._clock_job = self.after(1000, self._clock_tick)

    def _get_order_history(self) -> OrderHistory:
        """One tiny history object per game/docs path; never re-read on render."""
        key = f"{self.game}|{self.mod_mgr.ets2_docs_path}"
        if self._order_history is None or self._order_history_key != key:
            self._order_history = OrderHistory(self.mod_mgr.ets2_docs_path, self.game)
            self._order_history_key = key
        return self._order_history

    def _current_game_version(self) -> str:
        """Cached Win32 version of the selected game's executable."""
        availability = self.game_availability.get(self.game)
        exe = availability.exe if availability else None
        return game_version(str(exe) if exe else "")

    # ─── Background work ──────────────────────────────────────────────────────

    def _set_heavy_busy(self, text: str):
        """Show progress on the Tk thread only."""
        self._heavy_label = text
        try:
            if text:
                self.title(f"{APP_NAME} — {text}")
                if hasattr(self, "lbl_status"):
                    self.lbl_status.configure(text=f"Работаю\n{text}", text_color=WARN)
            else:
                self._update_game_labels()
        except Exception:
            pass

    def _run_heavy(self, label: str, worker, done):
        """Run slow disk work in a thread and apply its result on the UI tick."""
        with self._heavy_lock:
            self._heavy_token += 1
            token = self._heavy_token
        self._set_heavy_busy(label)

        def runner():
            try:
                payload = worker()
            except Exception as exc:  # never lose the result to a dead worker
                payload = exc
            self._heavy_queue.put((token, done, payload))

        threading.Thread(target=runner, daemon=True,
                         name=f"ets2-manager-{token}").start()

    def _drain_heavy(self):
        # Applying every queued result in one tick is exactly what makes a
        # backlog freeze the UI.  Take at most two real callbacks per tick and
        # discard stale tokens in the same bounded loop.
        applied = 0
        popped = 0
        while popped < 16 and applied < 2:
            try:
                token, done, payload = self._heavy_queue.get_nowait()
            except queue.Empty:
                break
            popped += 1
            with self._heavy_lock:
                current = self._heavy_token
            if token != current:
                continue  # a newer action superseded this result
            applied += 1
            self._set_heavy_busy("")
            try:
                if isinstance(payload, Exception):
                    self.toast("Ошибка", str(payload), "error")
                elif done is not None:
                    done(payload)
            except Exception:
                # A bad callback must never kill the poller and freeze the UI.
                traceback.print_exc()
                try:
                    self.toast("Ошибка", "Операция завершилась с ошибкой", "error")
                except Exception:
                    pass
        try:
            self._heavy_job = self.after(30, self._drain_heavy)
        except Exception:
            pass

    def _clone_save_manager(self) -> SaveManager:
        """Isolated copy for background reads; UI state is applied afterwards."""
        clone = SaveManager.__new__(SaveManager)
        source = self.save_mgr
        clone.game = source.game
        clone.ets2_docs_path = source.ets2_docs_path
        clone.current_save_path = source.current_save_path
        clone.current_content = source.current_content
        clone.is_encrypted = source.is_encrypted
        clone.save_format = source.save_format
        clone.last_error = source.last_error
        clone.profile_roots = dict(source.profile_roots)
        clone._parsed = None
        clone._vehicles_content = None
        clone._vehicles_cache = None
        clone._backup_name = getattr(source, "_backup_name", "")
        clone.backup_retention = getattr(source, "backup_retention", 10)
        clone.last_repair = dict(getattr(source, "last_repair", {}))
        clone._map_reference_cache = {}
        clone._map_reference_lock = threading.Lock()
        return clone

    def _clone_mod_manager(self) -> ModManager:
        """Isolated mod scan so the visible list is only touched on the UI thread."""
        clone = ModManager.__new__(ModManager)
        source = self.mod_mgr
        for name in ("game", "ets2_docs_path", "steam_workshop_path", "steam_path",
                     "profile_path", "profile_encrypted", "profile_error", "user_rules"):
            setattr(clone, name, getattr(source, name))
        clone.profile_roots = dict(source.profile_roots)
        clone.profile_active_mods = list(source.profile_active_mods)
        clone.mods = []
        return clone

    def _apply_save_payload(self, payload: dict) -> bool:
        """Publish a save decoded in the background into the visible widgets."""
        if hasattr(self, "_reset_buy_plan"):
            self._reset_buy_plan()
            self._reset_single_buy_plan()
        if not payload.get("ok"):
            self.vehicles = []
            self.selected_unit_id = ""
            self._render_vehicle_selector()
            self._render_trailers()
            message = payload.get("error") or "Не удалось прочитать сохранение"
            if hasattr(self, "lbl_truck_model"):
                self.lbl_truck_model.configure(text="Сохранение не прочитано")
            if hasattr(self, "lbl_fuel"):
                self.lbl_fuel.configure(text=message[:90])
            self.toast("Ошибка сохранения", message, "error")
            return False
        clone = payload["clone"]
        manager = self.save_mgr
        manager.current_save_path = clone.current_save_path
        manager.current_content = clone.current_content
        if payload.get("map_details"):
            self._map_details_cache[self._map_details_key()] = payload["map_details"]
        manager.is_encrypted = clone.is_encrypted
        manager.save_format = clone.save_format
        manager.last_error = clone.last_error
        manager.profile_roots = dict(clone.profile_roots)
        manager._parsed = clone._parsed
        manager._vehicles_content = clone._vehicles_content
        manager._vehicles_cache = clone._vehicles_cache
        manager.last_repair = dict(getattr(clone, "last_repair", {}))
        limit_days = max(0, min(365, int(self.pref("save_age_days", 0))))
        if limit_days:
            try:
                source = Path(str(manager.current_save_path))
                age_days = (time.time() - source.stat().st_mtime) / 86400
                if age_days > limit_days:
                    self.toast("Старое сохранение",
                               f"Файлу {age_days:.0f} дней. Сделайте копию перед правками.",
                               "warn")
            except Exception:
                pass
        repair = manager.last_repair
        if any(repair.values()):
            self.toast(
                "Сохранение починено",
                f"Путей: {repair.get('data_paths', 0)}, гаражей: "
                f"{repair.get('garages', 0)}. Резервная копия создана.",
                "info")
        if hasattr(self, "entry_money") and payload.get("money") is not None:
            self.entry_money.delete(0, "end")
            self.entry_money.insert(0, f"{payload['money']:,}")
        if hasattr(self, "entry_level") and payload.get("level") is not None:
            self.entry_level.delete(0, "end")
            self.entry_level.insert(0, str(payload["level"]))
        if hasattr(self, "alt_entry_money") and payload.get("money") is not None:
            self.alt_entry_money.delete(0, "end")
            self.alt_entry_money.insert(0, f"{payload['money']:,}")
        if hasattr(self, "alt_entry_level") and payload.get("level") is not None:
            self.alt_entry_level.delete(0, "end")
            self.alt_entry_level.insert(0, str(payload["level"]))
        self.vehicles = payload.get("vehicles", [])
        if self.vehicles and not any(
                v.unit_id == self.selected_unit_id for v in self.vehicles):
            self.selected_unit_id = self.vehicles[0].unit_id
        self._render_vehicle_selector()
        self._render_trailers()
        self._show_selected_vehicle()
        self._refresh_map_details()
        self._refresh_mode_hint()
        return True

    def _read_save_payload(self, save_path: str, clone: SaveManager | None = None) -> dict:
        """Pure worker: decode a save and everything the UI needs from it."""
        clone = clone or self._clone_save_manager()
        if not clone.load_save(save_path):
            return {"ok": False, "error": clone.last_error}
        money = level = None
        try:
            money = save_tools.read_money(clone.current_content or "")
        except Exception:
            pass
        try:
            level = save_tools.current_level(clone.current_content or "")
        except Exception:
            pass
        # Counting discovery hashes scans the whole 10-20 MB save.  Do it here
        # on the worker thread instead of on the UI tick when the label is
        # refreshed.  The mod-aware reference is built separately on demand.
        map_details = ""
        try:
            info = save_tools.map_breakdown(
                save_tools.full_discovered_ids(self.game),
                save_tools.read_discovered_items(clone.current_content or ""),
                [], "")
            map_details = format_map_info(info)
        except Exception:
            pass
        return {"ok": True, "clone": clone, "money": money, "level": level,
                "vehicles": clone.read_vehicles(),
                "map_details": map_details}

    def _game_snapshot_worker(self) -> dict:
        """Read profiles, mods and the first save without touching widgets."""
        mod_clone = self._clone_mod_manager()
        mod_profiles = mod_clone.get_profiles()
        if mod_profiles:
            mod_clone.set_profile(mod_profiles[0])
        mods = mod_clone.scan_mods()

        save_clone = self._clone_save_manager()
        repair_profiles = save_clone.get_profiles()
        labels = [f"{name} · {pid[:8]}" for pid, name in repair_profiles]
        repair_map = {
            label: folder_id
            for label, (folder_id, _name) in zip(labels, repair_profiles)
        }
        saves = []
        if repair_profiles:
            saves = save_clone.get_saves(repair_profiles[0][0])
        save_payload = None
        # Do not build the map template here: it decodes every save on the
        # machine and used to peg all cores during startup/game switch.  It is
        # now built only when the user opens map details or presses Карта 100%.
        reference, source = [], ""
        if saves:
            save_payload = self._read_save_payload(saves[0][0], save_clone)
        return {
            "mod_profiles": mod_profiles, "mod_roots": dict(mod_clone.profile_roots),
            "mod_profile_path": mod_clone.profile_path,
            "mods": mods, "mod_active": list(mod_clone.profile_active_mods),
            "mod_encrypted": mod_clone.profile_encrypted,
            "mod_error": mod_clone.profile_error,
            "labels": labels, "repair_map": repair_map,
            "saves": saves, "save_payload": save_payload,
            "reference": reference, "source": source,
            "short": "ATS" if self.game == "ats" else "ETS 2",
        }

    def _apply_game_snapshot(self, data: dict):
        """Publish a background snapshot on the Tk thread."""
        mm = self.mod_mgr
        mm.profile_roots = data["mod_roots"]
        mm.profile_path = data["mod_profile_path"]
        mm.mods = data["mods"]
        mm.profile_active_mods = data["mod_active"]
        mm.profile_encrypted = data["mod_encrypted"]
        mm.profile_error = data["mod_error"]
        self.combo_profiles.configure(values=data["mod_profiles"])
        if data["mod_profiles"]:
            self.combo_profiles.set(data["mod_profiles"][0])
        if self.prefs["remember_profile"]:
            saved_profile = self.app_settings.get("remembered_profile")
            if saved_profile in data["mod_profiles"] and \
                    saved_profile != self.combo_profiles.get():
                self.combo_profiles.set(saved_profile)
                self.after(80, lambda p=saved_profile: self._on_profile_changed(p))
        self._render_mod_list()

        self._repair_profiles_map = data["repair_map"]
        self.combo_repair_profile.configure(values=data["labels"] or ["Нет профилей"])
        if data["labels"]:
            self.combo_repair_profile.set(data["labels"][0])
        names = [s[1] for s in data["saves"]]
        self._saves_map = {s[1]: s[0] for s in data["saves"]}
        self.combo_saves.configure(values=names or ["Сохранений нет"])
        self.combo_saves.set(names[0] if names else "Сохранений нет")

        save_payload = data["save_payload"]
        if save_payload and save_payload.get("ok"):
            key = (self.game, str(save_payload["clone"].current_save_path))
            # Startup no longer scans every save; only cache a real reference
            # so map details can fall back to an explicit scan later.
            if data["reference"]:
                self._map_reference_cache[key] = (data["reference"], data["source"])
            if not self._apply_save_payload(save_payload):
                self._clear_save_state(f"Нет сохранения для {data['short']}")
        else:
            self._clear_save_state(f"Нет сохранения для {data['short']}")
        # Both branches above already refresh map details; doing it here as
        # well parsed the same multi-thousand-item discovery list twice.

    def _load_game_snapshot(self, label: str = "Загружаю данные"):
        self._run_heavy(label, self._game_snapshot_worker, self._apply_game_snapshot)

    def _update_status_badge(self):
        """Small always-visible game + Easter markers in the sidebar status."""
        if not hasattr(self, "status_game_badge"):
            return
        short = "ATS" if self.game == "ats" else "ETS2"
        tone = CYAN if self.game == "ats" else ACCENT
        self.status_game_badge.configure(text=short, fg_color=mix(SURFACE_HI, tone, 0.45))
        self.status_dot.configure(fg_color=tone)
        icons = getattr(self, "easter_status_icons", [])
        choice = getattr(self, "_easter_choice", None)
        if choice in (0, 1) and choice < len(icons):
            self.status_easter_icon.configure(image=icons[choice])
        else:
            self.status_easter_icon.configure(image=None)

    def _update_game_labels(self):
        short = "ATS" if self.game == "ats" else "ETS2"
        name = "American Truck Simulator" if self.game == "ats" else "Euro Truck Simulator 2"
        if hasattr(self, "brand_label"):
            self.brand_label.configure(text=short)
        self.title(f"{short} Toolset")

        # Keep the visible switcher in sync with the real backend game.  A
        # missing game stays clickable only when its documents folder exists.
        for key, btn in getattr(self, "game_buttons", {}).items():
            btn.retint(ACCENT if key == self.game else SURFACE_HI)
            availability = self.game_availability.get(key)
            btn.set_enabled(not availability or availability.state != "missing")

        alt = save_tools.alt_vehicle_mode(self.game)
        if hasattr(self, "nav_rows") and "alt" in self.nav_rows:
            self.nav_rows["alt"].text.configure(text=self._alt_label())
        if self.current_tab == "alt":
            self.page_title.configure(text=self._alt_label())
        if hasattr(self, "mode_buttons"):
            self.mode_buttons["truck"].set_text(
                save_tools.VEHICLE_MODE_LABELS["truck"])
            self.mode_buttons["alt"].set_text(
                save_tools.VEHICLE_MODE_LABELS.get(alt, "Недоступно"))
            self.mode_buttons["alt"].set_enabled(bool(alt))
        self._rebuild_alt_skills()
        self._refresh_mode_hint()
        if self.current_tab == "graphics":
            self._refresh_graphics_fields()

        if hasattr(self, "lbl_docs_title"):
            self.lbl_docs_title.configure(text=f"Документы {name}")
        current = self.game_availability.get(self.game)
        docs = self.mod_mgr.ets2_docs_path
        if current and current.state == "missing":
            self.lbl_status.configure(text="Игра не найдена\nПроверьте установку",
                                      text_color=DANGER)
        elif docs:
            suffix = " · игра не найдена" if current and current.state == "documents" else ""
            self.lbl_status.configure(text=f"Найдено\n{docs.name}{suffix}",
                                      text_color=SUCCESS if not suffix else WARN)
        else:
            self.lbl_status.configure(text="Путь не найден — укажите в настройках",
                                      text_color=WARN)
        self._update_status_badge()
        self.refresh_recent_saves()

    def _alt_label(self) -> str:
        mode = save_tools.alt_vehicle_mode(self.game)
        return save_tools.VEHICLE_MODE_LABELS.get(mode, "Альтернатива")

    def _refresh_mode_hint(self):
        if not hasattr(self, "lbl_mode_hint"):
            return
        content = self.save_mgr.current_content or ""
        mode = save_tools.read_vehicle_mode(content)
        label = save_tools.VEHICLE_MODE_LABELS.get(mode, "не задан")
        counts = []
        for key, name in (("cars", "легковых"), ("buses", "автобусов")):
            match = re.search(rf'^\s*{key}\s*:\s*(\d+)', content, re.M)
            counts.append(f"{name}: {match.group(1) if match else '—'}")
        self.lbl_mode_hint.configure(
            text=f"Сейчас: {label} · {' · '.join(counts)}. "
                 f"Закройте игру перед правкой; нужен транспорт нужного типа.")

    def _switch_game(self, game: str):
        if game not in ("ets2", "ats") or game == self.game:
            return
        # Cached detection is enough for a normal switch; only re-check the
        # disk when the cached game looked missing (slow disks stay responsive).
        availability = self.game_availability.get(game)
        if availability is None or availability.state == "missing":
            availability = self._refresh_game_availability().get(game)
        if availability and availability.state == "missing":
            self.toast("Игра не найдена", availability.note, "warn")
            self._update_game_labels()
            return
        self.game = game
        self.mod_mgr.set_game(game)
        self.save_mgr.set_game(game, self.mod_mgr.ets2_docs_path)
        self._map_reference_cache.clear()
        self._map_details_cache.clear()
        self._sync_plugin_dir()
        self.plugin_mgr.hidden = set(
            self.app_settings.get("plugins_hidden", {}).get(game, []))
        self.route_overlay.set_game(game)
        if self.mod_mgr.ets2_docs_path:
            self.entry_docs.delete(0, "end")
            self.entry_docs.insert(0, str(self.mod_mgr.ets2_docs_path))
        if self.mod_mgr.steam_workshop_path:
            self.entry_steam.delete(0, "end")
            self.entry_steam.insert(0, str(self.mod_mgr.steam_workshop_path))
        short = "ATS" if game == "ats" else "ETS 2"
        self._clear_save_state(f"Загрузка данных {short}...")
        self._plugins_cache = None
        self._render_plugins()
        self._update_game_labels()
        self._persist_settings()
        self.toast("Переключение", f"Загружаю данные {short}...", "info")

        def done(data):
            self._apply_game_snapshot(data)
            self.toast("Игра переключена",
                       f"{data['short']} — пути, профили и моды загружены", "success")

        self._run_heavy(f"Загружаю {short}", self._game_snapshot_worker, done)

    # ─── Shell ────────────────────────────────────────────────────────────────

    def _build_shell(self):
        # Decorative glows behind everything
        low = bool(self.pref("low_memory", False))
        self.glow_a = ctk.CTkLabel(
            self, image=glow_image(ACCENT, 320 if low else 520, 58), text="")
        self.glow_a.place(relx=1.0, rely=0.0, x=-80, y=-180)
        self.glow_b = ctk.CTkLabel(
            self, image=glow_image(CYAN, 260 if low else 420, 30), text="")
        self.glow_b.place(x=-140, rely=1.0, y=-160)

        self.sidebar = ctk.CTkFrame(self, fg_color=SIDE, corner_radius=0, width=232)
        self.sidebar.grid(row=0, column=0, sticky="nsew")
        self.sidebar.grid_propagate(False)
        self.sidebar.grid_rowconfigure(11, weight=0)
        self.sidebar.grid_rowconfigure(12, weight=1)  # spacer above bottom blocks

        brand = ctk.CTkFrame(self.sidebar, fg_color="transparent")
        brand.grid(row=0, column=0, sticky="ew", padx=14, pady=(24, 18))
        brand.grid_columnconfigure(0, weight=1)

        brand_top = ctk.CTkFrame(brand, fg_color="transparent")
        brand_top.grid(row=0, column=0, sticky="ew")
        mark = ctk.CTkFrame(brand_top, fg_color="transparent", corner_radius=9,
                            width=34, height=34)
        mark.pack(side="left")
        mark.pack_propagate(False)
        # Static photo instead of the E/A letter; it never changes on switch.
        try:
            photo = Image.open(assets_dir() / "app_icon.png")
            self.brand_photo = ctk.CTkImage(
                light_image=photo, dark_image=photo.copy(), size=(34, 34))
            self.brand_mark = ctk.CTkLabel(mark, image=self.brand_photo, text="")
        except Exception:
            self.brand_mark = ctk.CTkLabel(mark, text="E", font=f(16, "bold"),
                                           text_color="#FFFFFF")
        self.brand_mark.place(relx=0.5, rely=0.5, anchor="center")
        texts = ctk.CTkFrame(brand_top, fg_color="transparent")
        texts.pack(side="left", padx=(11, 0))
        self.brand_label = ctk.CTkLabel(texts, text="ETS2", font=f(16, "bold"),
                                        text_color=TEXT)
        self.brand_label.pack(anchor="w")
        ctk.CTkLabel(texts, text="TOOLSET", font=f(9), text_color=FAINT).pack(anchor="w")

        # The switcher gets its own full-width row: two 56px buttons used to
        # overhang the 232px sidebar and steal clicks from the nav below.
        game_box = ctk.CTkFrame(brand, fg_color=SURFACE, corner_radius=8)
        game_box.grid(row=1, column=0, sticky="ew", pady=(12, 0))
        game_box.grid_columnconfigure((0, 1), weight=1)
        self.game_buttons = {}
        for index, (key, label) in enumerate((("ets2", "ETS2"), ("ats", "ATS"))):
            btn = SoftButton(
                game_box, color=ACCENT if key == "ets2" else SURFACE_HI,
                text=label, width=56, height=26, corner_radius=7,
                font=f(9, "bold"), command=lambda gg=key: self._switch_game(gg))
            btn.grid(row=0, column=index, sticky="ew", padx=2, pady=2)
            self.game_buttons[key] = btn

        ctk.CTkLabel(self.sidebar, text="РАБОЧЕЕ ПРОСТРАНСТВО", font=f(9),
                     text_color=FAINT).grid(row=1, column=0, sticky="w", padx=23, pady=(0, 10))
        self.nav_rows = {}
        items = (("mods", "◫", "Моды"), ("repair", "✚", "Ремонт"),
                 ("trailers", "▤", "Прицепы"), ("plugins", "⧉", "Плагины"),
                 ("tuner", "✦", "Фуры"), ("alt", "▣", "Легковые"),
                 ("graphics", "◈", "Графика"),
                 ("features", "✧", "Фичи"),
                 ("easter", "♥", "Пасхалочка"),
                 ("settings", "⚙", "Настройки"))
        for i, (key, glyph, label) in enumerate(items):
            row = NavRow(self.sidebar, glyph, label, key, self.select_tab)
            row.grid(row=1 + i, column=0, sticky="ew", padx=12, pady=3)
            self.nav_rows[key] = row

        self.indicator = ctk.CTkFrame(self.sidebar, fg_color=ACCENT, corner_radius=2,
                                      width=3, height=26)
        self.indicator.place(x=0, y=100)

        status = ctk.CTkFrame(self.sidebar, fg_color=SURFACE, corner_radius=12)
        status.grid(row=13, column=0, sticky="sew", padx=14, pady=(0, 8))
        status_row = ctk.CTkFrame(status, fg_color="transparent")
        status_row.pack(fill="x", padx=14, pady=(12, 4))
        self.status_dot = ctk.CTkFrame(status_row, fg_color=ACCENT, corner_radius=4,
                                       width=8, height=8)
        self.status_dot.pack(side="left", pady=(4, 0))
        ctk.CTkLabel(status_row, text="СТАТУС", font=f(9), text_color=FAINT).pack(
            side="left", padx=(8, 0))
        self.status_game_badge = ctk.CTkLabel(
            status_row, text="ETS2", font=f(9, "bold"), text_color=TEXT,
            fg_color=ACCENT_SOFT, corner_radius=5)
        self.status_game_badge.pack(side="left", padx=(8, 0))
        self.status_easter_icon = ctk.CTkLabel(status_row, text="", fg_color="transparent")
        self.status_easter_icon.pack(side="right")
        self.lbl_status = ctk.CTkLabel(status, text="Определение пути...",
                                       font=f(11), text_color=MUTED,
                                       wraplength=180, justify="left", anchor="w")
        self.lbl_status.pack(fill="x", padx=14, pady=(0, 12))
        self.lbl_clock = ctk.CTkLabel(status, text="", font=f(9),
                                      text_color=FAINT, anchor="w")
        self.lbl_clock.pack_forget()
        ctk.CTkLabel(self.sidebar, text="by sa11ary&sofltx", font=f(6),
                     text_color="#3A3A44", anchor="w").grid(
            row=14, column=0, sticky="sw", padx=23, pady=(0, 10))

        self.content = ctk.CTkFrame(self, fg_color="transparent")
        self.content.grid(row=0, column=1, sticky="nsew")
        self.content.grid_rowconfigure(1, weight=1)
        self.content.grid_columnconfigure(0, weight=1)

        header = ctk.CTkFrame(self.content, fg_color="transparent")
        header.grid(row=0, column=0, sticky="ew", padx=36, pady=(28, 18))
        self.page_title = ctk.CTkLabel(header, text="", font=f(26, "bold"),
                                       text_color=TEXT, anchor="w")
        self.page_title.pack(anchor="w")
        self.page_subtitle = ctk.CTkLabel(header, text="", font=f(12),
                                          text_color=MUTED, anchor="w")
        self.page_subtitle.pack(anchor="w", pady=(5, 0))
        # Plain tk.Frame: animating a CTkFrame width re-ran the rounded-rect
        # draw engine every frame.  This is visually identical at height 2.
        self.accent_line = tk.Frame(header, bg=ACCENT, height=2)
        self.accent_line.place(x=0, rely=1.0, y=4, width=0)

        self.btn_launch = SoftButton(
            header, text="▶  ЗАПУСТИТЬ ИГРУ", color=ACCENT, command=self._launch_game,
            width=170, height=36, corner_radius=9, font=f(10, "bold"))
        self.btn_launch.pack(side="right", pady=(4, 0))

        self.views = ctk.CTkFrame(self.content, fg_color="transparent")
        self.views.grid(row=1, column=0, sticky="nsew", padx=36, pady=(0, 26))
        self.views.grid_rowconfigure(0, weight=1)
        self.views.grid_columnconfigure(0, weight=1)
        self.frame_mods = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_repair = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_trailers = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_plugins = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_tuner = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_alt = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_graphics = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_features = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_easter = ctk.CTkFrame(self.views, fg_color="transparent")
        self.frame_settings = ctk.CTkFrame(self.views, fg_color="transparent")

    def select_tab(self, name: str):
        if name not in TAB_ORDER:
            name = "mods"
        self.current_tab = name
        if self.prefs["remember_tab"] and \
                self.app_settings.get("remembered_tab") != name:
            self.app_settings["remembered_tab"] = name
            self._persist_settings()
        for key, row in self.nav_rows.items():
            row.set_active(key == name)
        for frame in (self.frame_mods, self.frame_repair, self.frame_trailers,
                      self.frame_plugins, self.frame_tuner, self.frame_alt,
                      self.frame_graphics, self.frame_features,
                      self.frame_easter, self.frame_settings):
            frame.grid_forget()

        titles = {
            "mods": ("Менеджер модов", "Порядок по правилам SCS / Promods — сверху наивысший приоритет"),
            "repair": ("Ремонт транспорта", "Выберите машину и почините только её"),
            "trailers": ("Прицепы", "Состояние и ремонт каждого прицепа отдельно"),
            "plugins": ("Плагины", "DLL-плагины игры: включить, выключить или скрыть из списка"),
            "tuner": ("Фуры", "Деньги, навыки, города и обслуживание грузовиков"),
            "alt": (self._alt_label(), "Свои деньги, уровень, ремонт, заправка и навыки этого режима"),
            "graphics": ("Графика", "Стоковые пресеты качества и настройки FPS"),
            "features": ("Игровые фичи", f"{len(game_features.FEATURES)} реальных функций: карьера, карта, автопарк, конфиг и отчёты"),
            "easter": ("Пасхалочка", "Выбери своего чемпиона"),
            "settings": ("Настройки", "Пути, запуск игры и диагностика"),
        }
        title, subtitle = titles[name]
        self.page_title.configure(text=title)
        self.page_subtitle.configure(text=subtitle if self.pref("show_tips", True) else "")
        indicator_color = ACCENT if self.pref("accent_nav", True) else MUTED
        try:
            if self.indicator.cget("fg_color") != indicator_color:
                self.indicator.configure(fg_color=indicator_color)
        except Exception:
            pass
        # The title labels already use their final colors.  Animating a
        # text_color on a CTkLabel re-runs the rounded-rectangle draw engine
        # every frame and made a plain tab switch feel like a freeze.  The
        # underline is a plain tk.Frame, so a 60 fps spring-cost tween is cheap.
        self.accent_line.place_configure(width=0)
        tween(self.accent_line, "accent",
              lambda v: self.accent_line.place_configure(width=int(72 * v)),
              240, easing=ease_out_back)

        frame = {"mods": self.frame_mods, "repair": self.frame_repair,
                 "trailers": self.frame_trailers, "plugins": self.frame_plugins,
                 "tuner": self.frame_tuner, "alt": self.frame_alt,
                 "graphics": self.frame_graphics,
                 "features": self.frame_features,
                 "easter": self.frame_easter,
                 "settings": self.frame_settings}[name]
        frame.grid(row=0, column=0, sticky="nsew")
        if name == "graphics":
            self._refresh_graphics_fields()
        target = self.nav_rows[name].winfo_y() + 8
        try:
            start = float(self.indicator.place_info().get("y", target))
        except (TypeError, ValueError):
            start = target
        tween(self.indicator, "slide",
              lambda v: self.indicator.place(
                  x=0, y=int(start + (target - start) * v)), 220,
              easing=ease_out_back)
        if name == "trailers":
            self._render_trailers()
        elif name == "plugins":
            self._render_plugins()

    def _build_features_view(self):
        """One card per real game/file feature, built once and filtered in place."""
        self.frame_features.grid_rowconfigure(2, weight=1)
        self.frame_features.grid_columnconfigure(0, weight=1)
        bar = ctk.CTkFrame(self.frame_features, fg_color=SURFACE, corner_radius=14)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 10))
        bar.grid_columnconfigure(1, weight=1)
        ctk.CTkLabel(bar, text="ПОИСК ФУНКЦИЙ", font=f(9),
                     text_color=FAINT).grid(row=0, column=0, sticky="w", padx=16, pady=(10, 0))
        self.feature_search = ctk.CTkEntry(
            bar, placeholder_text="Например: ADR, гаражи, консоль...",
            font=f(11), height=30)
        self.feature_search.grid(row=1, column=0, columnspan=2, sticky="ew",
                                 padx=16, pady=(4, 6))
        self.feature_search.bind("<KeyRelease>", lambda _event: self._filter_features())
        ctk.CTkLabel(bar, text=f"{len(game_features.FEATURES)} функций · запись только с бэкапом",
                     font=f(9), text_color=FAINT).grid(
            row=2, column=0, columnspan=2, sticky="w", padx=16, pady=(0, 10))

        selected = ctk.CTkFrame(self.frame_features, fg_color=SURFACE, corner_radius=14)
        selected.grid(row=1, column=0, sticky="ew", pady=(0, 10))
        ctk.CTkLabel(selected, text="ВЫБРАННАЯ МАШИНА", font=f(9),
                     text_color=FAINT).pack(anchor="w", padx=14, pady=(9, 0))
        for text, command in (
                ("Починить", lambda: self._feature_selected("repair")),
                ("Заправить", lambda: self._feature_selected("refuel")),
                ("Пробег 0", lambda: self._feature_selected("odometer")),
                ("Статистика 0", lambda: self._feature_selected("profit"))):
            SoftButton(selected, text=text, color=SURFACE_HI, width=110, height=28,
                       corner_radius=8, font=f(10), command=command).pack(
                side="left", padx=(12, 0), pady=8)

        self.features_scroll = ctk.CTkScrollableFrame(
            self.frame_features, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.features_scroll.grid(row=2, column=0, sticky="nsew")
        self.features_scroll.grid_columnconfigure(0, weight=1)

        self._feature_rows: dict[str, list[tuple]] = {}
        self._feature_headers: dict[str, object] = {}
        row = 0
        for group in game_features.feature_groups():
            header = ctk.CTkLabel(self.features_scroll, text=group.upper(),
                                  font=f(10, "bold"), text_color=ACCENT, anchor="w")
            header.grid(row=row, column=0, sticky="w", padx=10, pady=(12, 2))
            self._feature_headers[group] = header
            row += 1
            rows = []
            for feature in game_features.FEATURES:
                if feature.group != group:
                    continue
                card = ctk.CTkFrame(self.features_scroll, fg_color=SURFACE_HI,
                                    corner_radius=10)
                card.grid(row=row, column=0, sticky="ew", padx=6, pady=3)
                ctk.CTkLabel(card, text=feature.name, font=f(11),
                             text_color=TEXT, anchor="w", justify="left").pack(
                    side="left", fill="x", expand=True, padx=(12, 6), pady=7)
                SoftButton(
                    card, text="▶", color=SURFACE if feature.kind == "report" else ACCENT,
                    width=42, height=28, corner_radius=8, font=f(10, "bold"),
                    command=lambda key=feature.key: self._feature_run(key)).pack(
                    side="right", padx=8, pady=5)
                rows.append((card, f"{feature.name} {feature.group} {feature.hint}".casefold()))
                row += 1
            self._feature_rows[group] = rows

    def _filter_features(self):
        query = self.feature_search.get().strip().casefold() \
            if hasattr(self, "feature_search") else ""
        for group, rows in getattr(self, "_feature_rows", {}).items():
            visible = 0
            for widget, search_text in rows:
                show = not query or query in search_text
                if show:
                    widget.grid()
                    visible += 1
                else:
                    widget.grid_forget()
            header = self._feature_headers.get(group)
            if header is not None:
                if visible:
                    header.grid()
                else:
                    header.grid_forget()

    def _feature_selected(self, action: str):
        unit_id = self.selected_unit_id
        if not unit_id:
            self.toast("Нет выбора", "Выберите машину во вкладке «Ремонт»", "warn")
            return
        functions = {
            "repair": game_features.repair_one,
            "refuel": game_features.refuel_one,
            "odometer": game_features.odometer_one,
            "profit": game_features.profit_log_reset_one,
        }
        self._t_edit(lambda content, fn=functions[action]: fn(content, unit_id),
                     f"Выбранная машина: {action}")

    def _feature_run(self, key: str):
        feature = game_features.FEATURE_BY_KEY.get(key)
        if feature is None:
            return
        if feature.kind == "report":
            def report_worker():
                try:
                    if key == "report_config":
                        docs = self.mod_mgr.ets2_docs_path
                        cfg = docs / "config.cfg" if docs else None
                        text = cfg.read_text(encoding="utf-8", errors="ignore") \
                            if cfg and cfg.exists() else ""
                    elif key == "report_mods":
                        path = self.mod_mgr.profile_path / "profile.sii"
                        text = path.read_text(encoding="utf-8", errors="ignore") \
                            if path.exists() else ""
                    else:
                        text = self.save_mgr.current_content or ""
                    return feature.fn(text)
                except Exception as exc:
                    return f"Ошибка: {exc}"

            def report_done(result):
                messagebox.showinfo(feature.name, str(result), parent=self)

            self._run_heavy("Отчёт", report_worker, report_done)
            return

        if feature.kind == "save":
            fn = feature.fn
            if key == "career_alt":
                fn = lambda content: game_features.career_mode_alt(content, self.game)
            elif key == "career_truck":
                fn = lambda content: game_features.career_mode_truck(content, self.game)
            self._t_edit(fn, feature.name)
            return

        if feature.kind == "config":
            path = self._config_file()
            kind = "cfg"
        else:
            path = self.mod_mgr.profile_path / "profile.sii" \
                if getattr(self.mod_mgr, "profile_path", None) else None
            kind = "sii"
        if path is None or not path.exists():
            self.toast("Файл не найден", "Проверьте путь к игре/профилю", "warn")
            return

        def edit_worker():
            original = path.read_text(encoding="utf-8", errors="ignore")
            edited, count = feature.fn(original)
            return path, original, edited, int(count), kind

        def edit_done(data):
            target, original, edited, count, file_kind = data
            if not count:
                self.toast(feature.name, "Уже настроено — запись не нужна", "info")
                return
            if self._write_text_backed_up(target, edited, original, file_kind):
                self.toast(feature.name,
                           f"Изменено полей: {count}. Бэкап создан.", "success")
                if file_kind == "cfg":
                    self._refresh_graphics_fields()

        self._run_heavy("Правка файла", edit_worker, edit_done)

    def _build_easter_view(self):
        """Dedicated nav panel: both photos are visible immediately."""
        scroll = ctk.CTkScrollableFrame(
            self.frame_easter, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        scroll.pack(fill="both", expand=True)
        scroll.grid_columnconfigure(0, weight=1)

        box = ctk.CTkFrame(scroll, fg_color=BG, corner_radius=12)
        box.grid(row=0, column=0, sticky="ew", padx=12, pady=12)
        box.grid_columnconfigure((0, 1), weight=1)
        ctk.CTkLabel(box, text="Кого ты выберешь?", font=f(13, "bold"),
                     text_color=TEXT, anchor="w").grid(
            row=0, column=0, columnspan=2, sticky="w", padx=16, pady=(14, 10))

        self.easter_previews = []
        self.easter_icon = None
        self.easter_big = None
        self.easter_status_icons = []
        try:
            for name in ("easter_4343_preview.png", "easter_4308_preview.png"):
                im = Image.open(assets_dir() / name)
                self.easter_previews.append(ctk.CTkImage(
                    light_image=im, dark_image=im.copy(), size=(320, 360)))
            icon_im = Image.open(assets_dir() / "easter_4343_thumb.png")
            self.easter_icon = ctk.CTkImage(
                light_image=icon_im, dark_image=icon_im.copy(), size=(40, 40))
            big_im = Image.open(assets_dir() / "easter_4308_big.png")
            self.easter_big = ctk.CTkImage(
                light_image=big_im, dark_image=big_im.copy(), size=big_im.size)
            for name in ("easter_4343_thumb.png", "easter_4308_thumb.png"):
                im = Image.open(assets_dir() / name)
                self.easter_status_icons.append(ctk.CTkImage(
                    light_image=im, dark_image=im.copy(), size=(16, 16)))
        except Exception:
            self.easter_previews = []
            self.easter_icon = None
            self.easter_big = None
            self.easter_status_icons = []

        for index, name in enumerate(("IMG_4343.jpeg", "IMG_4308.png")):
            cell = ctk.CTkFrame(box, fg_color=SURFACE_HI, corner_radius=10)
            cell.grid(row=1, column=index, sticky="nsew", padx=8, pady=(0, 12))
            image = self.easter_previews[index] if index < len(self.easter_previews) else None
            if image is not None:
                pic = ctk.CTkLabel(cell, image=image, text="", fg_color="transparent")
            else:
                pic = ctk.CTkLabel(cell, text=name, font=f(15, "bold"),
                                   text_color=MUTED)
            pic.pack(pady=(12, 4))
            pic.bind("<Button-1>", lambda _e, i=index: self._easter_choose(i))
            ctk.CTkLabel(cell, text=name, font=f(10, "bold"),
                         text_color=TEXT).pack(pady=(0, 4))
            ctk.CTkButton(
                cell, text="Выбрать", width=130, height=36, corner_radius=9,
                fg_color=ACCENT_SOFT, font=f(10, "bold"),
                command=lambda i=index: self._easter_choose(i)
            ).pack(pady=(0, 12))

        self.easter_result = ctk.CTkFrame(box, fg_color="transparent", height=1)
        self.easter_result.grid(row=2, column=0, columnspan=2, sticky="ew",
                                padx=16, pady=(0, 14))
        saved = self.app_settings.get("easter_choice")
        if saved in (0, 1):
            self._easter_choice = int(saved)
            if saved == 0:
                self._show_easter_result(0, announce=False)
        self._update_status_badge()

    def _show_easter_result(self, index: int, announce: bool = True):
        """Paint the result card without repeating the startup toast."""
        if not hasattr(self, "easter_result"):
            return
        for child in self.easter_result.winfo_children():
            child.destroy()
        if index == 1:
            return
        ctk.CTkLabel(self.easter_result, text="Хороший выбор!", font=f(14, "bold"),
                     text_color=SUCCESS, anchor="w").pack(anchor="w")
        ctk.CTkLabel(self.easter_result, text="Пиши уебище", font=f(11),
                     text_color=MUTED, anchor="w").pack(anchor="w", pady=(4, 0))
        row = ctk.CTkFrame(
            self.easter_result, fg_color=SURFACE_HI, corner_radius=10,
            border_width=1, border_color=ACCENT)
        row.pack(fill="x", pady=(8, 0))
        if self.easter_icon is not None:
            icon = ctk.CTkLabel(row, image=self.easter_icon, text="",
                                fg_color="transparent")
            icon.pack(side="left", padx=(12, 8), pady=10)
            icon.bind("<Button-1>", lambda _e: self._easter_copy())
        phrase = ctk.CTkLabel(
            row, text="го женится Сонька", font=f(15, "bold"),
            text_color=TEXT, anchor="w")
        phrase.pack(side="left", padx=(0, 8), pady=10)
        phrase.bind("<Button-1>", lambda _e: self._easter_copy())
        ctk.CTkButton(
            row, text="Копировать", width=120, height=38, corner_radius=9,
            fg_color=ACCENT, hover_color=ACCENT_SOFT, font=f(10, "bold"),
            command=self._easter_copy
        ).pack(side="right", padx=(8, 12), pady=10)

    def _easter_choose(self, index: int):
        """Persist the choice, show its result and mirror it in the status bar."""
        if index not in (0, 1):
            return
        self._easter_choice = index
        self.app_settings["easter_choice"] = index
        self._persist_settings()
        self._show_easter_result(index)
        if index == 1:
            self._easter_show_overlay()
        self._update_status_badge()

    def _easter_copy(self):
        try:
            self.clipboard_clear()
            self.clipboard_append("го женится Сонька")
            self.toast("Скопировано", "го женится Сонька", "success")
        except Exception as exc:
            self.toast("Не скопировано", str(exc), "error")

    def _easter_show_overlay(self):
        overlay = getattr(self, "_egg_overlay", None)
        if overlay is not None and overlay.winfo_exists():
            return
        overlay = ctk.CTkFrame(self, fg_color="#050507", corner_radius=0)
        overlay.place(relx=0, rely=0, relwidth=1, relheight=1)
        overlay.lift()
        overlay.bind("<Button-1>", lambda _e: self._easter_close_overlay())
        self._egg_overlay = overlay

        if self.easter_big is not None:
            pic = ctk.CTkLabel(overlay, image=self.easter_big, text="",
                               fg_color="transparent")
        else:
            pic = ctk.CTkLabel(overlay, text="4308", font=f(24), text_color=TEXT)
        pic.place(relx=0.5, rely=0.46, anchor="center")
        pic.bind("<Button-1>", lambda _e: self._easter_close_overlay())

        title = ctk.CTkLabel(overlay, text="Эт моя баба))))", font=f(26, "bold"),
                             text_color=TEXT)
        title.place(relx=0.5, rely=0.9, anchor="center")
        title.bind("<Button-1>", lambda _e: self._easter_close_overlay())

        ctk.CTkButton(overlay, text="×", width=38, height=38, font=f(20),
                      corner_radius=19, fg_color=SURFACE_HI,
                      command=self._easter_close_overlay).place(
            relx=1.0, rely=0.0, x=-24, y=24, anchor="ne")

    def _easter_close_overlay(self):
        overlay = getattr(self, "_egg_overlay", None)
        if overlay is not None and overlay.winfo_exists():
            overlay.destroy()
        self._egg_overlay = None

    def toast(self, title: str, message: str, kind: str = "info"):
        if self.pref("sound_notifications", False):
            try:
                import winsound
                winsound.MessageBeep({"info": 0, "success": 0,
                                      "warn": 1, "error": 2}.get(kind, 0))
            except Exception:
                pass
        if self._toast is not None and self._toast.winfo_exists():
            self._toast.destroy()
        color = {"info": ACCENT, "success": SUCCESS, "warn": WARN, "error": DANGER}[kind]
        box = ctk.CTkFrame(self, fg_color=SURFACE_HI, corner_radius=14, width=392)
        self._toast_anchor = 1.0 if self.pref("toast_top", False) else -1.0
        self._toast_place(box, 1.0)
        accent = ctk.CTkFrame(box, fg_color=color, corner_radius=2, width=3)
        accent.pack(side="left", fill="y", padx=(12, 6), pady=(14, 14))
        body = ctk.CTkFrame(box, fg_color="transparent")
        body.pack(side="left", fill="both", expand=True, padx=(4, 14), pady=(12, 12))
        ctk.CTkLabel(body, text=title, font=f(13, "bold"), text_color=TEXT,
                     anchor="w").pack(anchor="w")
        ctk.CTkLabel(body, text=message, font=f(11), text_color=MUTED,
                     wraplength=330, justify="left", anchor="w").pack(anchor="w", pady=(5, 0))
        progress = ctk.CTkCanvas(box, width=392, height=2, bg=SURFACE_HI,
                                 highlightthickness=0, bd=0)
        progress.place(x=0, rely=1.0, y=-2)
        rect = progress.create_rectangle(0, 0, 392, 2, fill=color, outline="")
        lifetime = max(1200, min(20000, int(self.pref("toast_ms", 4600))))
        tween(progress, "life",
              lambda v: progress.coords(rect, 0, 0, int(392 * v), 2), lifetime,
              interval=50)

        self._toast = box
        tween(box, "slide", lambda v: self._toast_place(box, v), 320,
              easing=ease_out_back)
        self.after(lifetime, lambda: self._dismiss_toast(box))

    def _toast_place(self, box, progress: float):
        top = bool(self.pref("toast_top", False))
        x = int(440 + (-26 - 440) * progress)
        box.place(relx=1.0, x=x, rely=0.0 if top else 1.0,
                  y=26 if top else -26, anchor="ne" if top else "se")

    def _dismiss_toast(self, box):
        if not box.winfo_exists():
            return
        tween(box, "slide",
              lambda v: self._toast_place(
                  box, 1.0 if v >= 1.0 else max(0.0, 1.0 - v)), 260,
              easing=ease_in_cubic,
              done=lambda: box.destroy() if box.winfo_exists() else None)

    # ─── Launcher ─────────────────────────────────────────────────────────────

    def _game_is_running(self) -> bool:
        """Cheap Windows process check, used only by the opt-in warning."""
        try:
            exe = self.mod_mgr.game_exe_path()
            name = exe.name if exe else ("ets2.exe" if self.game == "ets2" else "ats.exe")
            result = subprocess.run(
                ["tasklist", "/FI", f"IMAGENAME eq {name}"],
                capture_output=True, text=True, timeout=4,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            return name.casefold() in result.stdout.casefold()
        except Exception:
            return False

    def _launch_game(self):
        if self.pref("game_running_warning", True) and self._game_is_running():
            if not messagebox.askyesno(
                    "Игра уже запущена",
                    "Процесс игры найден. Запустить ещё одну копию?",
                    parent=self):
                return
        exe = self.mod_mgr.game_exe_path()
        args = self.launch_args.split() if self.launch_args.strip() else []
        try:
            if exe:
                subprocess.Popen([str(exe)] + args, cwd=str(exe.parent))
                self.toast("Игра запускается", exe.name + (" " + " ".join(args) if args else ""),
                           "success")
            elif self.mod_mgr.steam_path:
                os.startfile(f"steam://rungameid/{self.mod_mgr.app_id}")
                self.toast("Игра запускается", f"Через Steam ({self.mod_mgr.app_id})", "success")
            else:
                self.toast("Путь к игре не найден", "Укажите папку Steam в настройках", "warn")
        except Exception as e:
            self.toast("Не удалось запустить", str(e), "error")

    def _check_log(self):
        errors = self.mod_mgr.read_log_errors(
            limit=max(10, min(500, int(self.pref("log_tail_lines", 200)))))
        if not errors:
            self.lbl_log_result.configure(text="Ошибок в game.log не найдено",
                                          text_color=SUCCESS)
            self.toast("Диагностика", "game.log.txt чистый", "success")
            return
        first = errors[0]
        self.lbl_log_result.configure(text=f"Найдено ошибок: {len(errors)} · {first[:70]}",
                                      text_color=WARN)
        self.toast("Ошибки в game.log", f"{len(errors)} шт. Первая: {first[:120]}", "warn")

    # ─── Mods view ────────────────────────────────────────────────────────────

    def _build_mods_view(self):
        self.frame_mods.grid_rowconfigure(2, weight=1)
        self.frame_mods.grid_columnconfigure(0, weight=1)
        bar = ctk.CTkFrame(self.frame_mods, fg_color=SURFACE, corner_radius=14, height=64)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 14))
        bar.grid_propagate(False)
        ctk.CTkLabel(bar, text="Профиль", font=f(10), text_color=FAINT).pack(
            side="left", padx=(20, 8))
        self.combo_profiles = ctk.CTkComboBox(
            bar, values=["—"], width=190, height=32, corner_radius=8,
            fg_color=SURFACE_HI, border_color=BORDER, button_color=BORDER,
            font=f(11), command=self._on_profile_changed)
        self.combo_profiles.pack(side="left", padx=(0, 14))
        SoftButton(bar, color=SURFACE_HI, text="↻  Обновить", width=104, height=32,
                   corner_radius=8, font=f(11), command=self.refresh_mods).pack(side="left", padx=5)
        self.btn_save_order = SoftButton(bar, color=SUCCESS, text="✓  Сохранить",
                                         width=110, height=32, corner_radius=8,
                                         font=f(11), command=self.save_mod_order)
        self.btn_save_order.pack(side="right", padx=5)
        self.btn_auto_sort = SoftButton(bar, color=ACCENT, text="✦  Расставить",
                                        width=118, height=32, corner_radius=8,
                                        font=f(11), command=self.auto_sort_mods)
        self.btn_auto_sort.pack(side="right", padx=5)
        self.btn_import_profile = SoftButton(
            bar, color=SURFACE_HI, text="▤  Из профиля", width=112, height=32,
            corner_radius=8, font=f(10), command=self._import_profile_order)
        self.btn_import_profile.pack(side="right", padx=5)
        self.btn_import_photo = SoftButton(
            bar, color=SURFACE_HI, text="▧  По фото", width=96, height=32,
            corner_radius=8, font=f(10), command=self._import_photo_order)
        self.btn_import_photo.pack(side="right", padx=5)

        tools = ctk.CTkFrame(self.frame_mods, fg_color="transparent", height=38)
        tools.grid(row=1, column=0, sticky="ew", pady=(0, 8))
        tools.grid_propagate(False)
        self.lbl_mods_meta = ctk.CTkLabel(tools, text="", font=f(11),
                                          text_color=FAINT, anchor="w")
        self.lbl_mods_meta.pack(side="left", padx=6)
        self.entry_mod_search = ctk.CTkEntry(
            tools, placeholder_text="Поиск модов...", width=210, height=28,
            corner_radius=8, fg_color=SURFACE_HI, border_color=BORDER, font=f(11))
        self.entry_mod_search.pack(side="right", padx=4)
        self.entry_mod_search.bind("<KeyRelease>", self._on_mod_search)
        self.combo_order_history = ctk.CTkComboBox(
            tools, values=["Нет снимков"], width=175, height=28, corner_radius=8,
            fg_color=SURFACE_HI, border_color=BORDER, button_color=BORDER, font=f(10))
        self.combo_order_history.pack(side="right", padx=4)
        SoftButton(tools, color=SURFACE_HI, text="↶  Откатить", width=104, height=28,
                   corner_radius=8, font=f(10),
                   command=self.rollback_mod_order).pack(side="right", padx=4)
        self._order_history_map = {}

        self.mod_scroll = ctk.CTkScrollableFrame(
            self.frame_mods, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.mod_scroll.grid(row=2, column=0, sticky="nsew")
        self.mod_scroll.grid_columnconfigure(0, weight=1)

    def _on_mod_search(self, _event=None):
        """Debounce keystrokes — filtering never rescans mods or blocks the UI."""
        if self._mod_search_after is not None:
            self.after_cancel(self._mod_search_after)
        delay = max(0, min(2000, int(self.pref("mod_scan_debounce_ms", 320))))
        self._mod_search_after = self.after(
            delay, lambda: (setattr(self, "_mod_search_after", None),
                            self._apply_mod_filter()))

    def _apply_mod_filter(self):
        self._mod_filter = self.entry_mod_search.get().strip()
        self._render_mod_list()

    @staticmethod
    def _mod_haystack(mod) -> str:
        return " ".join(str(value) for value in (
            mod.name, mod.filename, mod.category_label, mod.rule_note,
            mod.version, mod.description, mod.conflict_reason,
            " ".join(getattr(mod, "conflict_with", [])),
        )).casefold()

    def _show_mod_details(self, mod):
        lines = [f"{mod.name}", f"Файл: {mod.filename}"]
        if mod.version:
            lines.append(f"Версия мода: {mod.version}")
        badge, tip = version_status(mod.version, mod.name,
                                    self._current_game_version(), mod.description)
        lines.append(f"Проверка версии: {tip}")
        if mod.has_conflict:
            lines.append("")
            lines.append(f"⚠ {mod.conflict_reason}")
            if getattr(mod, "conflict_with", None):
                lines.append("Конфликтующие: " + ", ".join(mod.conflict_with))
            if "Коннектор" in mod.conflict_reason:
                lines.append("Нужно: поднять коннектор над картой, которую он патчит.")
            else:
                lines.append("Нужно: оставить только один мод этой категории.")
        if mod.rule_note:
            lines.append(f"Правило: {mod.rule_note}")
        messagebox.showinfo(f"Мод: {badge}", "\n".join(lines), parent=self)

    def _refresh_order_history(self):
        profile = self.combo_profiles.get()
        entries = self._get_order_history().list_for(profile)
        entries = entries[:max(1, min(100, int(self.pref("order_history_limit", 20))))]
        self._order_history_map = {
            f"{e.get('time', '?')} · {e.get('profile', '')}": e.get("id", "")
            for e in entries
        }
        values = list(self._order_history_map) or ["Нет снимков"]
        self.combo_order_history.configure(values=values)
        self.combo_order_history.set(values[0])

    def _render_mod_list(self):
        """Coalesce filter/profile updates into one rebuild per UI tick."""
        try:
            if self._mod_render_job:
                return
            self._mod_render_job = self.after(1, self._render_mod_list_now)
        except Exception:
            self._render_mod_list_now()

    def _render_mod_list_now(self):
        self._mod_render_job = None
        if not self.winfo_exists() or not self.mod_scroll.winfo_exists():
            return
        for widget in self.mod_scroll.winfo_children():
            widget.destroy()
        self._refresh_order_history()
        mods = self.mod_mgr.mods
        query = self._mod_filter.casefold()
        shown = [(idx, mod) for idx, mod in enumerate(mods)
                 if not query or query in self._mod_haystack(mod)]
        if self.pref("mod_active_only", False):
            shown = [pair for pair in shown if pair[1].is_active]
        if self.pref("mod_conflicts_only", False):
            shown = [pair for pair in shown if pair[1].has_conflict]
        sort_mode = self.pref("mod_sort", "priority")
        if sort_mode == "name":
            shown.sort(key=lambda pair: (pair[1].name or "").casefold())
        elif sort_mode == "category":
            shown.sort(key=lambda pair: (int(pair[1].category),
                                         (pair[1].name or "").casefold()))
        self._mod_index_map = [idx for idx, _ in shown]
        active = sum(1 for m in mods if m.is_active)
        conflicts = sum(1 for m in mods if m.has_conflict)
        meta = f"{active} активных"
        if conflicts:
            meta += f"   ·   {conflicts} конфликтов"
        if query:
            meta += f"   ·   найдено {len(shown)} из {len(mods)}"
        if self.mod_mgr.profile_error:
            meta += "   ·   " + self.mod_mgr.profile_error[:70]
        self.lbl_mods_meta.configure(text=meta)

        if self.mod_mgr.profile_error:
            note = ctk.CTkFrame(self.mod_scroll, fg_color=mix(SURFACE_HI, WARN, 0.12),
                                corner_radius=10)
            note.pack(fill="x", padx=12, pady=(12, 2))
            ctk.CTkLabel(note, text="⚠  " + self.mod_mgr.profile_error,
                         font=f(11), text_color=WARN, wraplength=760,
                         justify="left", anchor="w").pack(padx=14, pady=10, anchor="w")
        if not mods:
            ctk.CTkLabel(self.mod_scroll,
                         text="Моды не найдены. Проверьте папку mod и Steam Workshop.",
                         font=f(13), text_color=FAINT).pack(pady=80)
            return
        if not shown:
            ctk.CTkLabel(self.mod_scroll, text="Совпадений нет",
                         font=f(13), text_color=FAINT).pack(pady=80)
            return

        game_ver = self._current_game_version()
        for order, (idx, mod) in enumerate(shown):
            card_h = 44 if self.pref("compact_cards", False) else 58
            card = ctk.CTkFrame(self.mod_scroll, fg_color=BG, corner_radius=10, height=card_h)
            card.pack(fill="x", padx=10, pady=4)
            card.pack_propagate(False)
            bar = ctk.CTkFrame(card, fg_color=ACCENT, width=0, height=28, corner_radius=2)
            bar.place(x=0, rely=0.5, anchor="w", y=0)
            target = SURFACE if mod.is_active else mix(SURFACE, BG, 0.5)
            card.configure(fg_color=target)

            ctk.CTkLabel(card, text=f"{idx + 1:02d}" if mod.is_active else "—",
                         font=ctk.CTkFont(family="Consolas", size=12),
                         text_color=ACCENT if mod.is_active else FAINT,
                         width=32).pack(side="left", padx=(16, 8))
            ctk.CTkLabel(
                card, text=f" {mod.category_label} ", font=f(9, "bold"),
                fg_color=mix(mod.category_color, SURFACE_HI, 0.45) if mod.is_active else SURFACE_HI,
                text_color=TEXT if mod.is_active else FAINT, corner_radius=6
            ).pack(side="left", padx=(0, 8))
            if self.pref("mod_show_version", True):
                badge, tip = version_status(mod.version, mod.name, game_ver, mod.description)
            else:
                badge, tip = "", ""
            badge_color = (SUCCESS if "совпадает" in tip else
                           WARN if ("старый" in tip or "новее" in tip) else FAINT)
            badge_label = ctk.CTkLabel(card, text=badge, font=f(9),
                                       text_color=badge_color, width=48, anchor="w")
            badge_label.pack(side="left", padx=(0, 8))
            badge_label.bind("<Button-1>", lambda _e, m=mod: self._show_mod_details(m))
            title = mod.name + ("  ·  Workshop" if mod.is_workshop else "")
            if not mod.is_active:
                title += "  ·  не активен"
            info = title + (f"\n{mod.rule_note}" if mod.rule_note else "")
            ctk.CTkLabel(card, text=info, font=f(12),
                         text_color=TEXT if mod.is_active else FAINT,
                         anchor="w", justify="left").pack(side="left", fill="x", expand=True)
            if mod.has_conflict:
                ctk.CTkLabel(card, text="●", font=f(12), text_color=DANGER).pack(
                    side="left", padx=4)
                detail = ctk.CTkButton(
                    card, text="!", width=22, height=22, corner_radius=7,
                    fg_color=mix(SURFACE_HI, DANGER, 0.3), hover_color=DANGER,
                    text_color=TEXT, font=f(10, "bold"),
                    command=lambda m=mod: self._show_mod_details(m))
                detail.pack(side="left", padx=(0, 4))
            ctk.CTkButton(card, text="↓", width=26, height=26, corner_radius=7,
                          fg_color=SURFACE_HI, hover_color=BORDER, text_color=MUTED,
                          font=f(12), command=lambda i=idx: self._move_mod(i, 1)).pack(
                side="right", padx=(2, 2))
            ctk.CTkButton(card, text="↑", width=26, height=26, corner_radius=7,
                          fg_color=SURFACE_HI, hover_color=BORDER, text_color=MUTED,
                          font=f(12), command=lambda i=idx: self._move_mod(i, -1)).pack(
                side="right", padx=(2, 8))

            card.bind("<Enter>", lambda _e, c=card, b=bar, col=target: (
                None if scrolling_now() else (
                    tween(c, "bg", lambda v: c.configure(fg_color=mix(col, SURFACE_HI, v)), 160),
                    tween(b, "bar", lambda v: b.configure(width=int(3 * v)), 180))))
            card.bind("<Leave>", lambda _e, c=card, b=bar, col=target: (
                None if scrolling_now() else (
                    tween(c, "bg", lambda v: c.configure(fg_color=mix(SURFACE_HI, col, v)), 220),
                    tween(b, "bar", lambda v: b.configure(width=int(3 * (1 - v))), 200))))

    def _move_mod(self, index: int, delta: int):
        target = index + delta
        if 0 <= target < len(self.mod_mgr.mods):
            mods = self.mod_mgr.mods
            mods[index], mods[target] = mods[target], mods[index]
            self.mod_mgr.recompute_active_flags()
            self._render_mod_list()

    def refresh_mods(self):
        self.mod_mgr.scan_mods()
        self._render_mod_list()

    def auto_sort_mods(self):
        if self.mod_mgr.profile_error:
            self.toast("Не удалось прочитать профиль", self.mod_mgr.profile_error, "warn")
            return
        mods = self.mod_mgr.auto_sort()
        self._render_mod_list()
        conflicts = [m for m in mods if m.has_conflict]
        extra = f"\nКонфликтов: {len(conflicts)}" if conflicts else "\nКонфликтов нет"
        self.toast("Порядок расставлен",
                   f"{sum(1 for m in mods if m.is_active)} модов." + extra,
                   "warn" if conflicts else "success")

    def save_mod_order(self):
        entry = self._get_order_history().snapshot(
            self.mod_mgr.profile_path, self.combo_profiles.get())
        ok, msg = self.mod_mgr.save_order_to_profile()
        if not ok and entry:
            self._get_order_history().forget(entry["id"])
        self._render_mod_list()
        suffix = " · снимок в истории" if ok and entry else ""
        self.toast("Порядок сохранён" if ok else "Не удалось сохранить",
                   msg + suffix, "success" if ok else "warn")

    def rollback_mod_order(self):
        label = self.combo_order_history.get()
        entry_id = self._order_history_map.get(label)
        if not entry_id:
            self.toast("Нет снимка", "Сначала сохраните порядок хотя бы раз", "warn")
            return
        ok, msg = self._get_order_history().restore(entry_id, self.mod_mgr.profile_path)
        if ok:
            self.mod_mgr.scan_mods()
            self._render_mod_list()
        self.toast("Откат порядка" if ok else "Не удалось откатить",
                   msg, "success" if ok else "warn")

    # ─── Order import: screenshot / another profile ──────────────────────────

    def _import_photo_order(self):
        paths = filedialog.askopenfilenames(
            title="Скриншоты со списком модов (можно выбрать несколько)",
            filetypes=[("Изображения", "*.png *.jpg *.jpeg *.bmp"), ("Все файлы", "*.*")])
        if not paths:
            return
        self.toast("Распознаю фото", f"Обрабатываю {len(paths)} снимков...", "info")
        threading.Thread(target=self._ocr_worker, args=(paths,), daemon=True).start()

    def _ocr_worker(self, paths):
        try:
            names = read_photo_order(paths)
        except Exception as e:
            self.after(0, lambda err=str(e): self.toast("Ошибка распознавания", err, "error"))
            return
        self.after(0, lambda: self._show_import_preview(
            names, f"{len(paths)} фото", allow_reverse=True))

    def _import_profile_order(self):
        path = filedialog.askopenfilename(
            title="Чужой profile.sii с нужным порядком",
            filetypes=[(f"Профиль {'ATS' if self.game == 'ats' else 'ETS2'}", "*.sii"),
                       ("Все файлы", "*.*")])
        if not path:
            return
        try:
            names = read_profile_order(path)
        except Exception as e:
            self.toast("Ошибка чтения профиля", str(e), "error")
            return
        self._show_import_preview(names, "профиля")

    def _show_import_preview(self, names: list[str], source: str,
                             allow_reverse: bool = False):
        if not names:
            self.toast(
                "Ничего не найдено",
                "OCR не прочитал текст с фото. Нужен чёткий снимок списка модов; "
                "отсутствие мода локально не мешает распознаванию.",
                "warn")
            return
        if self.pref("order_auto_match", True):
            matches, unmatched = match_order(names, self.mod_mgr.mods)
        else:
            matches = [(name, None, 0.0) for name in names]
            unmatched = list(names)
        self._preview_dialog = OrderPreviewDialog(
            self, matches, unmatched, source,
            on_apply=lambda m, u: self._apply_imported_order(m, u),
            allow_reverse=allow_reverse)

    def _apply_imported_order(self, matches, unmatched):
        ordered = [mod for _name, mod, _score in matches if mod is not None]
        for mod in ordered:
            mod.is_active = True
        rest = [m for m in self.mod_mgr.mods if m not in ordered and m.is_active]
        final = ordered + rest

        # Connectors still go above the maps they patch
        active = [m for m in final if m.is_active]
        self.mod_mgr._place_connectors(active)
        self.mod_mgr.mods = active + [m for m in self.mod_mgr.mods if not m.is_active]
        for i, mod in enumerate(self.mod_mgr.mods):
            mod.load_order = i if mod.is_active else 9999
        self.mod_mgr._check_conflicts()
        self._render_mod_list()
        self.toast("Порядок применён",
                   f"{len(ordered)} модов из {len(matches)} распознано. "
                   "Нажмите «Сохранить», чтобы записать в профиль.", "success")

    def _on_profile_changed(self, profile_name: str):
        self.mod_mgr.set_profile(profile_name)
        self.refresh_mods()
        # The profile picker at the top also drives Repair/Trailers.  Without
        # this sync the old save stayed loaded and showed another profile's
        # trucks after switching profiles.
        label = next((lbl for lbl, pid in self._repair_profiles_map.items()
                      if pid == profile_name), None)
        if label:
            self.combo_repair_profile.set(label)
            self._update_saves_list(profile_name)

    # ─── Repair view ──────────────────────────────────────────────────────────

    def _build_repair_view(self):
        self.frame_repair.grid_columnconfigure(0, weight=1)
        self.frame_repair.grid_columnconfigure(1, weight=2)
        self.frame_repair.grid_rowconfigure(0, weight=1)
        left = ctk.CTkFrame(self.frame_repair, fg_color=SURFACE, corner_radius=14)
        left.grid(row=0, column=0, sticky="nsew", padx=(0, 10))
        right = ctk.CTkFrame(self.frame_repair, fg_color=SURFACE, corner_radius=14)
        right.grid(row=0, column=1, sticky="nsew", padx=(10, 0))

        ctk.CTkLabel(left, text="ИСТОЧНИК", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=24, pady=(24, 8))
        self.combo_repair_profile = ctk.CTkComboBox(
            left, values=["—"], height=32, corner_radius=8, fg_color=SURFACE_HI,
            border_color=BORDER, button_color=BORDER, font=f(11),
            command=self._on_repair_profile_changed)
        self.combo_repair_profile.pack(fill="x", padx=24)
        self.combo_saves = ctk.CTkComboBox(
            left, values=["—"], height=32, corner_radius=8, fg_color=SURFACE_HI,
            border_color=BORDER, button_color=BORDER, font=f(11),
            command=self._on_save_selected)
        self.combo_saves.pack(fill="x", padx=24, pady=(10, 0))
        self.lbl_save_path = ctk.CTkLabel(
            left, text="—", font=f(9), text_color=FAINT, anchor="w",
            wraplength=300, justify="left")
        self.lbl_save_path.pack(fill="x", padx=24, pady=(6, 0))
        SoftButton(left, color=SURFACE_HI, text="↻  Перечитать сохранение", height=32,
                   corner_radius=8, font=f(10),
                   command=self._reload_current_save).pack(fill="x", padx=24, pady=(12, 0))
        recent = ctk.CTkFrame(left, fg_color="transparent")
        recent.pack(fill="x", padx=24, pady=(14, 0))
        ctk.CTkLabel(recent, text="НЕДАВНИЕ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w")
        self.combo_recent_saves = ctk.CTkComboBox(
            recent, values=["—"], height=28, corner_radius=8, fg_color=SURFACE_HI,
            border_color=BORDER, button_color=BORDER, font=f(10),
            command=self._open_recent_save)
        self.combo_recent_saves.pack(fill="x", pady=(6, 0))
        self._recent_saves_map = {}

        steps = ctk.CTkFrame(left, fg_color=BG, corner_radius=10)
        steps.pack(fill="x", padx=24, pady=(24, 24))
        ctk.CTkLabel(steps, text="КАК ПОЛЬЗОВАТЬСЯ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=16, pady=(14, 8))
        for i, text in enumerate(("Быстрое сохранение в игре",
                                  "Выберите машину в списке",
                                  "Нажмите «Починить выбранную»",
                                  "Быстрая загрузка в игре"), 1):
            row = ctk.CTkFrame(steps, fg_color="transparent")
            row.pack(fill="x", padx=16, pady=3)
            ctk.CTkLabel(row, text=f"0{i}", font=ctk.CTkFont(family="Consolas", size=10),
                         text_color=ACCENT, width=22, anchor="w").pack(side="left")
            ctk.CTkLabel(row, text=text, font=f(11), text_color=MUTED,
                         anchor="w").pack(side="left")

        self.vehicle_host = ctk.CTkFrame(left, fg_color=SURFACE, corner_radius=12)
        self.vehicle_host.pack(fill="x", padx=24, pady=(0, 24))

        # Right: gauge + selected vehicle + individual meters + actions
        top = ctk.CTkFrame(right, fg_color="transparent")
        top.pack(fill="x", padx=24, pady=(22, 6))
        self.ring = RingGauge(top)
        self.ring.pack(side="left")
        info = ctk.CTkFrame(top, fg_color="transparent")
        info.pack(side="left", padx=(18, 0), fill="x", expand=True)
        ctk.CTkLabel(info, text="ВЫБРАННАЯ МАШИНА", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", pady=(4, 4))
        self.lbl_truck_model = ctk.CTkLabel(info, text="—", font=f(18, "bold"),
                                            text_color=TEXT, anchor="w")
        self.lbl_truck_model.pack(anchor="w")
        self.lbl_fuel = ctk.CTkLabel(info, text="Топливо: —", font=f(11),
                                     text_color=MUTED, anchor="w")
        self.lbl_fuel.pack(anchor="w", pady=(6, 0))

        ctk.CTkLabel(right, text="УЗЛЫ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=24, pady=(12, 4))
        parts = ctk.CTkFrame(right, fg_color="transparent")
        parts.pack(fill="x", padx=24)
        for key, label in (("chassis_wear", "Шасси"), ("engine_wear", "Двигатель"),
                           ("transmission_wear", "Трансмиссия"),
                           ("cabin_wear", "Кабина"), ("wheels_wear", "Колёса")):
            row = ctk.CTkFrame(parts, fg_color="transparent", height=24)
            row.pack(fill="x", pady=1)
            row.pack_propagate(False)
            ctk.CTkLabel(row, text=label, font=f(10), text_color=MUTED,
                         width=100, anchor="w").pack(side="left")
            bar = ctk.CTkProgressBar(row, height=5, corner_radius=3,
                                     fg_color=BG, progress_color=SUCCESS)
            bar.set(1.0)
            bar.pack(side="left", fill="x", expand=True, padx=(4, 10))
            pct = ctk.CTkLabel(row, text="100%",
                               font=ctk.CTkFont(family="Consolas", size=10),
                               text_color=MUTED, width=38, anchor="e")
            pct.pack(side="right")
            self._part_bars[key] = bar
            self._part_labels[key] = pct

        self.btn_repair = SoftButton(
            right, color=SUCCESS, text="ПОЧИНИТЬ ВЫБРАННУЮ", height=48,
            corner_radius=11, font=f(13, "bold"), command=self._repair_selected)
        self.btn_repair.pack(fill="x", padx=24, pady=(20, 8))
        actions = ctk.CTkFrame(right, fg_color="transparent")
        actions.pack(fill="x", padx=24)
        self.btn_refuel = SoftButton(actions, color=ACCENT, text="ЗАПРАВИТЬ", height=34,
                                     corner_radius=8, font=f(10),
                                     command=self._refuel_selected)
        self.btn_refuel.pack(side="left", fill="x", expand=True, padx=(0, 5))
        SoftButton(actions, color=SURFACE_HI, text="ПОЧИНИТЬ ВСЁ", height=34,
                   corner_radius=8, font=f(10), command=self._repair_all).pack(
            side="right", fill="x", expand=True, padx=(5, 0))

    def _bar_color(self, pct: int) -> str:
        return SUCCESS if pct > 80 else (WARN if pct > 50 else DANGER)

    def _animate_meter(self, bar, label, target: int, tag: str):
        start = float(bar.get())
        tween(bar, tag, lambda v: bar.set(start + (target / 100 - start) * v), 550)
        tween(label, tag + "_text",
              lambda v: label.configure(
                  text=f"{int(start * 100 + (target - start * 100) * v)}%"), 550)

    def _bar_pct(self, state: VehicleState, key: str) -> int:
        return max(0, 100 - int(state.wears.get(key, 0.0) * 100))

    def _refresh_vehicles(self):
        self.vehicles = self.save_mgr.read_vehicles()
        if self.vehicles and not any(v.unit_id == self.selected_unit_id for v in self.vehicles):
            self.selected_unit_id = self.vehicles[0].unit_id
        self._render_vehicle_selector()
        self._render_trailers()
        self._show_selected_vehicle()

    def _render_vehicle_selector(self):
        host = self.vehicle_host
        for w in host.winfo_children():
            w.destroy()
        ctk.CTkLabel(host, text="МАШИНЫ В СОХРАНЕНИИ", font=f(9),
                     text_color=FAINT, anchor="w").pack(anchor="w", padx=14, pady=(10, 4))
        if not self.vehicles:
            ctk.CTkLabel(host, text="Нет машин", font=f(10),
                         text_color=FAINT).pack(padx=14, pady=6, anchor="w")
            return
        for v in self.vehicles:
            selected = v.unit_id == self.selected_unit_id
            row = ctk.CTkFrame(host,
                               fg_color=ACCENT_SOFT if selected else SURFACE_HI,
                               corner_radius=8, height=34)
            row.pack(fill="x", padx=8, pady=2)
            row.pack_propagate(False)
            glyph = "▣" if v.is_truck else "▤"
            ctk.CTkLabel(row, text=glyph, font=f(12),
                         text_color=ACCENT if selected else MUTED,
                         width=20).pack(side="left", padx=(8, 2))
            ctk.CTkLabel(row, text=v.short_label, font=f(10),
                         text_color=TEXT if selected else MUTED,
                         anchor="w").pack(side="left", fill="x", expand=True)
            ctk.CTkLabel(row, text=f"{v.condition_pct}%", font=f(10),
                         text_color=self._bar_color(v.condition_pct),
                         width=34, anchor="e").pack(side="right", padx=8)
            for w in (row,):
                w.bind("<Button-1>", lambda _e, uid=v.unit_id: self._select_vehicle(uid))

    def _select_vehicle(self, unit_id: str):
        self.selected_unit_id = unit_id
        self._render_vehicle_selector()
        self._show_selected_vehicle()

    def _show_selected_vehicle(self):
        vehicle = next((v for v in self.vehicles
                        if v.unit_id == self.selected_unit_id), None)
        if not vehicle:
            self.lbl_truck_model.configure(text="—")
            self.lbl_fuel.configure(text="Топливо: —")
            return
        self.lbl_truck_model.configure(text=vehicle.short_label)
        self.lbl_fuel.configure(text=f"Топливо: {int(vehicle.fuel * 100)}%")
        self.ring.set_value(vehicle.condition_pct)
        for key, bar in self._part_bars.items():
            pct = self._bar_pct(vehicle, key)
            bar.configure(progress_color=self._bar_color(pct))
            self._animate_meter(bar, self._part_labels[key], pct, "part_" + key)

    def refresh_recent_saves(self):
        paths = recent_save_paths(self.app_settings, self.game)
        paths = paths[:max(1, min(30, int(self.pref("recent_limit", 8))))]
        display = []
        self._recent_saves_map = {}
        for path in paths:
            label = f"{Path(path).parent.name}/{Path(path).name}"
            self._recent_saves_map[label] = path
            display.append(label)
        if hasattr(self, "combo_recent_saves"):
            self.combo_recent_saves.configure(values=display or ["—"])
            self.combo_recent_saves.set(display[0] if display else "—")

    def _open_recent_save(self, label: str):
        path = self._recent_saves_map.get(label)
        if not path or not Path(path).exists():
            self.toast("Сохранение не найдено", "Путь больше не существует", "warn")
            self.refresh_recent_saves()
            return
        self._load_selected_save(path)

    def _load_selected_save(self, save_path: str):
        """Read a save off the UI thread; repaint when the data is ready."""
        if hasattr(self, "lbl_save_path"):
            self.lbl_save_path.configure(text=save_path)
        if save_path and Path(save_path).exists():
            profile = self.combo_repair_profile.get()
            add_recent_save(self.app_settings, save_path, self.game, profile)
            self.refresh_recent_saves()
            self._persist_settings()
        name = Path(save_path).name
        self._run_heavy(f"Читаю {name}",
                        lambda: self._read_save_payload(save_path),
                        lambda payload: self._apply_save_payload(payload))

    def _repair_selected(self):
        if not self.selected_unit_id:
            self.toast("Нет выбора", "Сначала выберите машину", "warn")
            return
        self._run_repair(lambda m: m.repair_vehicle(self.selected_unit_id),
                         "Починка...", "ПОЧИНИТЬ ВЫБРАННУЮ")

    def _refuel_selected(self):
        if not self.selected_unit_id:
            self.toast("Нет выбора", "Сначала выберите машину", "warn")
            return
        self._run_repair(lambda m: m.repair_vehicle(self.selected_unit_id, True),
                         "Заправка...", "ЗАПРАВИТЬ")

    def _repair_all(self):
        self._run_repair(lambda m: m.repair_truck(),
                         "Починка всех...", "ПОЧИНИТЬ ВСЁ")

    def _run_repair(self, action, busy_text: str, normal_text: str):
        """Parse/write a save on the worker; the UI only restores the button."""
        self.btn_repair.set_enabled(False)
        self.btn_repair.set_text(busy_text)

        def worker():
            clone = self._clone_save_manager()
            try:
                ok, msg = action(clone)
            except Exception as exc:
                return False, str(exc), clone
            return bool(ok), str(msg), clone

        def done(data):
            ok, msg, clone = data
            self.after(500, lambda: (self.btn_repair.set_text(normal_text),
                                     self.btn_repair.set_enabled(True)))
            if ok:
                path = str(clone.current_save_path or self.save_mgr.current_save_path or "")
                if path:
                    self._load_selected_save(path)
                self.toast("Готово", msg.replace("\n", " "), "success")
            else:
                self.toast("Ошибка", msg.replace("\n", " "), "error")

        self._run_heavy("Правка сохранения", worker, done)

    def _on_repair_profile_changed(self, display_name: str):
        profile_id = self._repair_profiles_map.get(display_name)
        if profile_id:
            self._update_saves_list(profile_id)

    def _clear_save_state(self, message: str = "Сохранение не загружено"):
        """Drop every vehicle widget when no save is available for the profile."""
        self.save_mgr.clear_current()
        self.vehicles = []
        self.selected_unit_id = ""
        self._saves_map = {}
        if hasattr(self, "lbl_save_path"):
            self.lbl_save_path.configure(text=message)
        if hasattr(self, "lbl_truck_model"):
            self.lbl_truck_model.configure(text="Нет сохранения")
        if hasattr(self, "lbl_fuel"):
            self.lbl_fuel.configure(text="Топливо: —")
        self._render_vehicle_selector()
        self._render_trailers()
        # No save means no discovery hashes to count; avoid the synchronous
        # base-map scan that used to run on every clear/refresh.
        if hasattr(self, "lbl_map_details"):
            self.lbl_map_details.configure(text="Карта: загрузите сохранение")
        self._refresh_mode_hint()
        if hasattr(self, "_reset_buy_plan"):
            self._reset_buy_plan()
            self._reset_single_buy_plan()
        if hasattr(self, "buyshop_cards"):
            self._refresh_buyshop_cards()

    def _reload_current_save(self):
        """Re-read the save selected for the CURRENT profile, not a stale path."""
        display = self.combo_saves.get()
        path = self._saves_map.get(display)
        if not path:
            self.toast("Нет сохранения", "Выберите сохранение выбранного профиля", "warn")
            return
        self._load_selected_save(path)

    def _update_saves_list(self, profile_id: str):
        saves = self.save_mgr.get_saves(profile_id)
        self._saves_map = {s[1]: s[0] for s in saves}
        if saves:
            names = [s[1] for s in saves]
            self.combo_saves.configure(values=names)
            self.combo_saves.set(names[0])
            self._load_selected_save(self._saves_map[names[0]])
        else:
            self.combo_saves.configure(values=["Сохранений нет"])
            self.combo_saves.set("Сохранений нет")
            self._clear_save_state("В этом профиле нет сохранений")

    def _on_save_selected(self, display_name: str):
        path = self._saves_map.get(display_name)
        if path:
            self._load_selected_save(path)

    # ─── Trailers view ────────────────────────────────────────────────────────

    def _build_trailers_view(self):
        self.frame_trailers.grid_rowconfigure(1, weight=1)
        self.frame_trailers.grid_columnconfigure(0, weight=1)
        bar = ctk.CTkFrame(self.frame_trailers, fg_color=SURFACE, corner_radius=14, height=56)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 14))
        bar.grid_propagate(False)
        ctk.CTkLabel(bar, text="Прицепы из текущего сохранения", font=f(11),
                     text_color=MUTED).pack(side="left", padx=20)
        SoftButton(bar, color=SURFACE_HI, text="↻  Обновить", width=100, height=32,
                   corner_radius=8, font=f(10), command=self._refresh_vehicles).pack(
            side="right", padx=16)
        self.trailer_scroll = ctk.CTkScrollableFrame(
            self.frame_trailers, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER)
        self.trailer_scroll.grid(row=1, column=0, sticky="nsew")
        self.trailer_scroll.grid_columnconfigure(0, weight=1)

    def _render_trailers(self):
        if not hasattr(self, "trailer_scroll"):
            return
        for w in self.trailer_scroll.winfo_children():
            w.destroy()
        trailers = [v for v in self.vehicles if not v.is_truck]
        if self.pref("trailer_damaged_only", False):
            trailers = [v for v in trailers if v.condition_pct < 100]
        if not trailers:
            ctk.CTkLabel(self.trailer_scroll,
                         text="Прицепов не найдено. Загрузите сохранение в разделе «Ремонт».",
                         font=f(12), text_color=FAINT).pack(pady=70)
            return
        for v in trailers:
            card_h = 50 if self.pref("compact_cards", False) else 68
            card = ctk.CTkFrame(self.trailer_scroll, fg_color=BG, corner_radius=10, height=card_h)
            card.pack(fill="x", padx=10, pady=5)
            card.pack_propagate(False)
            ctk.CTkLabel(card, text="▤", font=f(18), text_color=ACCENT,
                         width=36).pack(side="left", padx=(16, 6))
            body = ctk.CTkFrame(card, fg_color="transparent")
            body.pack(side="left", fill="x", expand=True, pady=10)
            ctk.CTkLabel(body, text=v.short_label, font=f(12, "bold"),
                         text_color=TEXT, anchor="w").pack(anchor="w")
            pct = v.condition_pct
            bar = ctk.CTkProgressBar(body, height=6, corner_radius=3,
                                     fg_color=SURFACE_HI, progress_color=self._bar_color(pct))
            bar.set(pct / 100)
            bar.pack(fill="x", pady=(7, 0))
            ctk.CTkLabel(card, text=f"{pct}%", font=f(13, "bold"),
                         text_color=self._bar_color(pct), width=46).pack(side="left", padx=8)
            SoftButton(card, color=SUCCESS, text="Починить", width=88, height=30,
                       corner_radius=8, font=f(10),
                       command=lambda uid=v.unit_id: self._repair_trailer(uid)).pack(
                side="right", padx=(4, 16))
            SoftButton(card, color=ACCENT, text="Выбрать", width=82, height=30,
                       corner_radius=8, font=f(10),
                       command=lambda uid=v.unit_id: (self._select_vehicle(uid),
                                                      self.select_tab("repair"))).pack(
                side="right", padx=4)

    def _repair_trailer(self, unit_id: str):
        def worker():
            clone = self._clone_save_manager()
            try:
                ok, msg = clone.repair_vehicle(unit_id)
            except Exception as exc:
                return False, str(exc), clone
            return bool(ok), str(msg), clone

        def done(data):
            ok, msg, clone = data
            if ok:
                path = str(clone.current_save_path or self.save_mgr.current_save_path or "")
                if path:
                    self._load_selected_save(path)
            self.toast("Готово" if ok else "Ошибка", msg.replace("\n", " "),
                       "success" if ok else "error")

        self._run_heavy("Правка прицепа", worker, done)

    # ─── Plugins view ─────────────────────────────────────────────────────────

    def _sync_plugin_dir(self):
        exe = self.mod_mgr.game_exe_path()
        if exe:
            self.plugin_mgr.set_game(self.game, exe.parent / "plugins")

    def _build_plugins_view(self):
        self.frame_plugins.grid_rowconfigure(2, weight=1)
        self.frame_plugins.grid_columnconfigure(0, weight=1)
        bar = ctk.CTkFrame(self.frame_plugins, fg_color=SURFACE, corner_radius=14,
                           height=76)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 12))
        bar.grid_propagate(False)
        self.lbl_plugins_path = ctk.CTkLabel(
            bar, text="", font=f(11), text_color=MUTED, anchor="w")
        self.lbl_plugins_path.grid(row=0, column=0, sticky="w", padx=20,
                                   pady=(12, 0), columnspan=4)
        SoftButton(bar, color=SURFACE_HI, text="↻  Обновить", width=100, height=30,
                   corner_radius=8, font=f(10),
                   command=self._render_plugins).grid(
            row=1, column=0, sticky="w", padx=20, pady=(6, 12))
        SoftButton(bar, color=SURFACE_HI, text="📁  Папка плагинов", width=150,
                   height=30, corner_radius=8, font=f(10),
                   command=self._open_plugins_folder).grid(
            row=1, column=1, sticky="w", padx=(8, 0), pady=(6, 12))
        self.var_show_hidden_plugins = ctk.BooleanVar(value=False)
        ctk.CTkCheckBox(
            bar, text="Показывать скрытые", variable=self.var_show_hidden_plugins,
            font=f(10), command=self._render_plugins).grid(
            row=1, column=2, sticky="w", padx=(14, 0), pady=(6, 12))
        self.lbl_plugins_meta = ctk.CTkLabel(
            self.frame_plugins, text="", font=f(10), text_color=FAINT, anchor="w")
        self.lbl_plugins_meta.grid(row=1, column=0, sticky="w", padx=6, pady=(0, 6))
        self.plugins_scroll = ctk.CTkScrollableFrame(
            self.frame_plugins, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.plugins_scroll.grid(row=2, column=0, sticky="nsew")
        self.plugins_scroll.grid_columnconfigure(0, weight=1)

    def _scan_plugins_heavy(self):
        """DLL discovery touches the filesystem; keep it off the Tk thread."""
        def worker():
            return self.plugin_mgr.scan()

        def done(plugins):
            self._render_plugins(plugins)

        self._run_heavy("Плагины", worker, done)

    def _render_plugins(self, plugins=None):
        if not hasattr(self, "plugins_scroll"):
            return
        if plugins is None:
            plugins = self._plugins_cache
            if plugins is None:
                self._scan_plugins_heavy()
                return
        else:
            self._plugins_cache = list(plugins)
        for widget in self.plugins_scroll.winfo_children():
            widget.destroy()
        path = self.plugin_mgr.plugins_dir
        self.lbl_plugins_path.configure(text=f"Папка: {path}" if path else
                                        "Папка плагинов не найдена")
        hidden = self.plugin_mgr.hidden
        show_hidden = bool(getattr(self, "var_show_hidden_plugins", None) and
                           self.var_show_hidden_plugins.get())
        visible = [p for p in plugins if show_hidden or p.name not in hidden]
        if self.pref("plugin_enabled_first", False):
            visible.sort(key=lambda p: (not p.enabled, p.name.casefold()))
        elif self.pref("plugin_sort", "file") == "name":
            visible.sort(key=lambda p: p.name.casefold())
        enabled = sum(1 for p in plugins if p.enabled)
        meta = f"{len(plugins)} плагинов · {enabled} включено"
        if hidden:
            meta += f" · {len(hidden)} скрыто"
        if self.plugin_mgr.last_error:
            meta += " · " + self.plugin_mgr.last_error[:80]
        self.lbl_plugins_meta.configure(text=meta)

        if not visible:
            message = ("Плагинов нет. Положите DLL в папку выше и перезапустите игру."
                       if plugins else "Плагинов не найдено. Запустите игру один раз, "
                                       "чтобы появилась папка plugins.")
            ctk.CTkLabel(self.plugins_scroll, text=message, font=f(12),
                         text_color=FAINT, wraplength=720).pack(pady=70)
            return

        for plugin in visible:
            is_hidden = plugin.name in hidden
            card_h = 56 if self.pref("compact_cards", False) else 74
            card = ctk.CTkFrame(self.plugins_scroll, fg_color=BG, corner_radius=10,
                                height=card_h)
            card.pack(fill="x", padx=10, pady=5)
            card.pack_propagate(False)
            color = SUCCESS if plugin.enabled else FAINT
            ctk.CTkLabel(card, text="⧉", font=f(18), text_color=color,
                         width=34).pack(side="left", padx=(16, 6))
            body = ctk.CTkFrame(card, fg_color="transparent")
            body.pack(side="left", fill="x", expand=True, pady=10)
            ctk.CTkLabel(body, text=plugin.name + ("  • скрыт" if is_hidden else ""),
                         font=f(12, "bold"), text_color=TEXT, anchor="w").pack(anchor="w")
            size_mb = plugin.size / (1024 * 1024)
            details = plugin.status
            if self.pref("plugin_show_size", True):
                details += f" · {size_mb:.1f} МБ"
            details += f" · {plugin.path.name}"
            ctk.CTkLabel(body, text=details, font=f(10), text_color=MUTED,
                         anchor="w").pack(anchor="w", pady=(5, 0))
            SoftButton(card, color=SURFACE_HI,
                       text="ПОКАЗАТЬ" if is_hidden else "СКРЫТЬ", width=92,
                       height=30, corner_radius=8, font=f(10),
                       command=lambda p=plugin: self._toggle_plugin_hidden(p)).pack(
                side="right", padx=(4, 8))
            SoftButton(card, color=SUCCESS if not plugin.enabled else WARN,
                       text="ВКЛЮЧИТЬ" if not plugin.enabled else "ВЫКЛЮЧИТЬ",
                       width=104, height=30, corner_radius=8, font=f(10, "bold"),
                       command=lambda p=plugin: self._toggle_plugin(p)).pack(
                side="right", padx=(4, 4))

    def _toggle_plugin(self, plugin):
        ok, msg = self.plugin_mgr.toggle(plugin)
        if ok:
            self._persist_settings()
        self._plugins_cache = None
        self._render_plugins()
        self.toast("Плагин" if ok else "Ошибка", msg.replace("\n", " "),
                   "success" if ok else "error")

    def _toggle_plugin_hidden(self, plugin):
        if plugin.name in self.plugin_mgr.hidden:
            self.plugin_mgr.show(plugin.name)
        else:
            self.plugin_mgr.hide(plugin.name)
        self._persist_settings()
        self._plugins_cache = None
        self._render_plugins()

    def _open_plugins_folder(self):
        ok, msg = self.plugin_mgr.open_folder()
        if not ok:
            self.toast("Ошибка", msg, "error")

    def _open_profiles_dialog(self):
        try:
            ProfileManagerDialog(self)
        except Exception as e:
            self.toast("Профили", str(e), "error")

    def _select_profile_by_id(self, profile_id: str):
        """Choose a profile from both pickers and refresh its saves."""
        values = list(self.combo_profiles.cget("values") or [])
        if profile_id not in values:
            self.combo_profiles.configure(values=values + [profile_id])
        self.combo_profiles.set(profile_id)
        label = next((lbl for lbl, pid in self._repair_profiles_map.items()
                      if pid == profile_id), None)
        if label is None:
            display = next((name for pid, name in self.save_mgr.get_profiles()
                            if pid == profile_id), profile_id[:8])
            label = f"{display} · {profile_id[:8]}"
            self._repair_profiles_map[label] = profile_id
            repair_values = list(self.combo_repair_profile.cget("values") or [])
            if label not in repair_values:
                self.combo_repair_profile.configure(values=repair_values + [label])
        self.combo_repair_profile.set(label)
        self._on_profile_changed(profile_id)
        self._update_saves_list(profile_id)
        self.toast("Профиль выбран", f"{profile_id} — сохранения обновлены", "success")

    def _plugin_dll_paths(self) -> list[dict]:
        """Both games' CargoControl.dll locations, with hashes when installed."""
        entries: list[dict] = []
        seen: set[str] = set()
        for game in ("ets2", "ats"):
            candidates = []
            detected = PluginManager.detect_dir(game)
            if detected:
                candidates.append(detected)
            if self.game == game and self.plugin_mgr.plugins_dir:
                candidates.append(Path(self.plugin_mgr.plugins_dir))
            for directory in candidates:
                dll = Path(directory) / "CargoControl.dll"
                key = str(dll).lower()
                if key in seen:
                    continue
                seen.add(key)
                sha = ""
                if dll.is_file():
                    try:
                        digest = hashlib.sha256()
                        with open(dll, "rb") as handle:
                            for chunk in iter(lambda: handle.read(1 << 20), b""):
                                digest.update(chunk)
                        sha = digest.hexdigest()
                    except OSError:
                        sha = ""
                entries.append({"game": game.upper(), "path": str(dll), "sha256": sha})
        return entries

    def _t_copy_diagnostics(self):
        """Collect logs/hashes off-thread; only clipboard work touches Tk."""
        save = self.save_mgr.current_save_path
        docs = self.mod_mgr.ets2_docs_path
        content = self.save_mgr.current_content or ""
        path = str(save) if save else ""
        profile = (self.combo_repair_profile.get()
                   if hasattr(self, "combo_repair_profile") else "")

        def worker():
            full = save_tools.full_discovered_ids(self.game)
            current = save_tools.read_discovered_items(content) if content else []
            reference, source = self._map_reference(path) if path else ([], "")
            try:
                profile_count = len(self.save_mgr.get_profiles())
            except Exception:
                profile_count = 0
            facts = {
                "app": APP_NAME,
                "version": APP_VERSION,
                "mode": "frozen" if getattr(sys, "frozen", False) else "source",
                "os": platform.platform(),
                "platform": sys.platform,
                "game": self.game,
                "docs_path": str(docs) if docs else "",
                "save_path": path,
                "profile": profile,
                "plugins": self._plugin_dll_paths(),
                "map": save_tools.map_breakdown(full, current, reference, source),
                "log_errors": self.mod_mgr.read_log_errors(limit=50)[-10:],
                "profile_count": profile_count,
            }
            return save_tools.format_diagnostic_report(facts)

        def done(report):
            self.clipboard_clear()
            self.clipboard_append(report)
            self.toast("Диагностика скопирована",
                       f"{len(report.splitlines())} строк в буфере обмена", "success")

        self._run_heavy("Диагностика", worker, done)

    # ─── Settings view ────────────────────────────────────────────────────────

    def _build_tuner_view(self):
        self.tuner_scroll = ctk.CTkScrollableFrame(
            self.frame_tuner, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.tuner_scroll.pack(fill="both", expand=True)
        self.tuner_scroll.grid_columnconfigure(0, weight=1)

        def card(title: str):
            box = ctk.CTkFrame(self.tuner_scroll, fg_color=BG, corner_radius=12)
            box.grid(row=len(self.tuner_scroll.winfo_children()), column=0,
                     sticky="ew", padx=12, pady=(12, 0))
            box.grid_columnconfigure(0, weight=1)
            ctk.CTkLabel(box, text=title, font=f(10, "bold"), text_color=MUTED,
                         anchor="w").grid(row=0, column=0, sticky="w", padx=16, pady=(12, 8))
            return box, 1

        rec, row = card("РЕКОМЕНДАЦИИ")
        ctk.CTkLabel(
            rec, text="Закройте игру перед правками. Программа делает бэкап "
                      "(game.sii.bak / profile.sii.bak / config.cfg.bak). "
                      "Сначала загрузите сохранение и профиль в разделе «Ремонт».",
            font=f(11), text_color=MUTED, wraplength=760, justify="left",
            anchor="w").grid(row=row, column=0, sticky="w", padx=16, pady=(0, 16))

        # Money / level / skills
        box, row = card("ДЕНЬГИ · УРОВЕНЬ · НАВЫКИ")
        cash = ctk.CTkFrame(box, fg_color=BG, corner_radius=10)
        cash.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 14))
        cash.grid_columnconfigure(1, weight=1)
        ctk.CTkLabel(cash, text="Деньги", font=f(11, "bold"),
                     text_color=MUTED).grid(row=0, column=0, sticky="w", padx=(16, 10), pady=(14, 6))
        self.entry_money = NumberEntry(
            cash, integer=True, allow_suffix=True, width=260, height=42,
            corner_radius=10, fg_color=SURFACE_HI, border_color=BORDER,
            font=f(15, "bold"), placeholder_text="1 000 000")
        self.entry_money.grid(row=0, column=1, sticky="ew", pady=(14, 6))
        SoftButton(cash, color=SUCCESS, text="Выставить деньги", height=42,
                   corner_radius=10, font=f(11, "bold"),
                   command=self._t_money).grid(row=0, column=2, sticky="ew",
                                               padx=(12, 16), pady=(14, 6))
        ctk.CTkLabel(cash, text="Уровень / опыт", font=f(11, "bold"),
                     text_color=MUTED).grid(row=1, column=0, sticky="w", padx=(16, 10), pady=(6, 16))
        self.entry_level = NumberEntry(
            cash, integer=True, width=220, height=42, corner_radius=10,
            fg_color=SURFACE_HI, border_color=BORDER, font=f(15, "bold"),
            placeholder_text="100")
        self.entry_level.grid(row=1, column=1, sticky="ew", pady=(6, 16))
        SoftButton(cash, color=ACCENT, text="Выставить уровень", height=42,
                   corner_radius=10, font=f(11, "bold"),
                   command=self._t_level).grid(row=1, column=2, sticky="ew",
                                               padx=(12, 16), pady=(6, 16))
        # Quick presets only prefill the entry; they never write to the save.
        money_row = ctk.CTkFrame(cash, fg_color="transparent")
        self.money_row = money_row
        if self.pref("money_quick", True):
            money_row.grid(row=2, column=0, columnspan=3, sticky="ew",
                           padx=(16, 16), pady=(0, 14))
        for column in range(5):
            money_row.grid_columnconfigure(column, weight=1)
        for index, (label, mode, amount) in enumerate((
                ("+1кк", "add", 1_000_000),
                ("+5кк", "add", 5_000_000),
                ("+10кк", "add", 10_000_000),
                ("1кк", "set", 1_000_000),
                ("Очистить", "clear", None))):
            SoftButton(money_row, color=SURFACE_HI, text=label, height=32,
                       corner_radius=8, font=f(10, "bold"),
                       command=lambda m=mode, a=amount: self._t_money_preset(m, a)
                       ).grid(row=0, column=index, sticky="ew", padx=3)

        actions = ctk.CTkFrame(box, fg_color="transparent")
        actions.grid(row=row + 1, column=0, sticky="ew", padx=16, pady=(0, 12))
        actions.grid_columnconfigure((0, 1), weight=1)
        for index, (label, command, color) in enumerate((
                ("Прокачать все навыки", self._t_skills, ACCENT_SOFT),
                ("Все водители: максимум", self._t_drivers_max, ACCENT_SOFT),
                ("Уровень 100", self._t_max_level, SURFACE_HI),
                ("ADR 7", lambda: self._t_one_skill("adr", 7), SURFACE_HI))):
            r, c = divmod(index, 2)
            SoftButton(actions, color=color, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=command).grid(row=r, column=c, sticky="ew",
                                             padx=5, pady=5)

        self._build_skills_table(box, row + 2)

        presets_row = ctk.CTkFrame(box, fg_color="transparent")
        self.presets_row = presets_row
        if self.pref("skill_presets", True):
            presets_row.grid(row=row + 3, column=0, sticky="ew", padx=16, pady=(0, 16))
        for column in range(4):
            presets_row.grid_columnconfigure(column, weight=1)
        ctk.CTkLabel(presets_row, text="ПРЕСЕТЫ ПЕРСОНАЖА", font=f(9),
                     text_color=FAINT, anchor="w").grid(
            row=0, column=0, columnspan=4, sticky="w", pady=(0, 6))
        for index, name in enumerate(CHARACTER_PRESETS):
            SoftButton(presets_row, color=ACCENT_SOFT, text=name, height=40,
                       corner_radius=9, font=f(10, "bold"),
                       command=lambda n=name: self._t_character_preset(n)).grid(
                row=1, column=index, sticky="ew", padx=5)

        # Unlocks
        box, row = card("ОТКРЫТИЯ")
        unlocks = ctk.CTkFrame(box, fg_color="transparent")
        unlocks.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 16))
        for column in range(5):
            unlocks.grid_columnconfigure(column, weight=1)
        for index, (label, cmd) in enumerate((
                ("Все города", self._t_cities),
                ("Карта 100%", self._t_map100),
                ("Автосалоны", self._t_dealers),
                ("Кадровые агентства", self._t_recruits),
                ("Открыть все гаражи", self._t_garages))):
            SoftButton(unlocks, color=SURFACE_HI, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=cmd).grid(row=0, column=index, sticky="ew", padx=5, pady=6)
        SoftButton(unlocks, color=ACCENT_SOFT, text="Карта: детали", height=32,
                   corner_radius=8, font=f(10, "bold"),
                   command=self._show_map_details).grid(
            row=1, column=0, sticky="ew", padx=5, pady=5)
        self.lbl_map_details = ctk.CTkLabel(
            unlocks, text="Карта: детали — загрузите сохранение", font=f(9),
            text_color=FAINT, anchor="w", wraplength=660, justify="left")
        self.lbl_map_details.grid(row=1, column=1, columnspan=4, sticky="w",
                                  padx=5, pady=5)

        # Vehicles
        box, row = card("АВТОПАРК")
        fleet = ctk.CTkFrame(box, fg_color="transparent")
        fleet.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 16))
        for column in range(3):
            fleet.grid_columnconfigure(column, weight=1)
        for index, (label, cmd) in enumerate((
                ("Починить всё + детали", self._t_repair_all),
                ("Заправить всё", self._t_refuel_all),
                ("Пробег 0 км", self._t_odometer))):
            SoftButton(fleet, color=SURFACE_HI, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=cmd).grid(row=0, column=index, sticky="ew", padx=5, pady=6)

        # Config (all config.cfg values moved to the dedicated «Графика» panel)
        box, row = card("КОНФИГ ИГРЫ")
        cfg = ctk.CTkFrame(box, fg_color=BG, corner_radius=10)
        cfg.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 14))
        for column in range(2):
            cfg.grid_columnconfigure(column, weight=1)
        cfg_actions = ctk.CTkFrame(cfg, fg_color="transparent")
        cfg_actions.grid(row=0, column=0, columnspan=2, sticky="ew",
                         padx=6, pady=(14, 16))
        for column in range(2):
            cfg_actions.grid_columnconfigure(column, weight=1)
        SoftButton(cfg_actions, color=SURFACE_HI, text="Язык EN", height=44,
                   corner_radius=10, font=f(11, "bold"),
                   command=lambda: self._t_language("en_gb")).grid(
            row=0, column=0, sticky="ew", padx=5)
        SoftButton(cfg_actions, color=SURFACE_HI, text="Язык RU", height=44,
                   corner_radius=10, font=f(11, "bold"),
                   command=lambda: self._t_language("ru_ru")).grid(
            row=0, column=1, sticky="ew", padx=5)
        ctk.CTkLabel(box, text="Режим разработчика и консоль включаются "
                               "в конфиге (g_developer, g_console); свободная камера — "
                               "команда `camera` в консоли (~) при g_developer=1. "
                               "Графику, FPS, трафик и буфер страниц "
                               "настраивайте в разделе «Графика».",

                     font=f(9), text_color=FAINT, wraplength=760,
                     justify="left").grid(row=row + 1, column=0, sticky="w",
                                          padx=16, pady=(0, 14))

        # Maintenance
        box, row = card("ОБСЛУЖИВАНИЕ И ПЛАГИНЫ")
        service = ctk.CTkFrame(box, fg_color="transparent")
        service.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 16))
        for column in range(4):
            service.grid_columnconfigure(column, weight=1)
        for index, (label, cmd) in enumerate((
                ("Проверить целостность", self._t_integrity),
                ("Очистить кэш", self._t_cache),
                ("Очистить логи", self._t_logs),
                ("Смена версии", self._t_version),
                ("Маршруты Ctrl+F1", self._t_routes),
                ("Профили", self._open_profiles_dialog),
                ("Копировать диагностику", self._t_copy_diagnostics))):
            r, c = divmod(index, 4)
            SoftButton(service, color=SURFACE_HI, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=cmd).grid(row=r, column=c, sticky="ew", padx=5, pady=6)

    def _build_alt_view(self):
        """Dedicated panel for ATS cars / ETS2 buses and their own progress."""
        self.alt_scroll = ctk.CTkScrollableFrame(
            self.frame_alt, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.alt_scroll.pack(fill="both", expand=True)
        self.alt_scroll.grid_columnconfigure(0, weight=1)

        def card(title: str):
            box = ctk.CTkFrame(self.alt_scroll, fg_color=BG, corner_radius=12)
            box.grid(row=len(self.alt_scroll.winfo_children()), column=0,
                     sticky="ew", padx=12, pady=(12, 0))
            box.grid_columnconfigure(0, weight=1)
            ctk.CTkLabel(box, text=title, font=f(10, "bold"), text_color=MUTED,
                         anchor="w").grid(row=0, column=0, sticky="w",
                                          padx=16, pady=(12, 8))
            return box, 1

        rec, row = card("ВАЖНО")
        ctk.CTkLabel(
            rec, text="Закройте игру перед правкой. Все изменения идут в то "
                      "сохранение, которое выбрано в разделе «Ремонт»; бэкап "
                      "создаётся автоматически. Нажмите нужную цифру навыка — "
                      "уровень только повышается.",
            font=f(11), text_color=MUTED, wraplength=760, justify="left",
            anchor="w").grid(row=row, column=0, sticky="w", padx=16, pady=(0, 16))

        box, row = card("РЕЖИМ КАРЬЕРЫ")
        career = ctk.CTkFrame(box, fg_color="transparent")
        career.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 8))
        for column in range(2):
            career.grid_columnconfigure(column, weight=1)
        self.mode_buttons = {}
        for index, key in enumerate(("truck", "alt")):
            btn = SoftButton(
                career, color=SURFACE_HI, text="...", height=44,
                corner_radius=10, font=f(11, "bold"),
                command=lambda k=key: self._t_vehicle_mode(k))
            btn.grid(row=0, column=index, sticky="ew", padx=5, pady=6)
            self.mode_buttons[key] = btn
        self.lbl_mode_hint = ctk.CTkLabel(
            box, text="Загрузите сохранение; закройте игру перед правкой режима",
            font=f(9), text_color=FAINT, anchor="w", wraplength=760,
            justify="left")
        self.lbl_mode_hint.grid(row=row + 1, column=0, sticky="w",
                                padx=16, pady=(0, 14))

        box, row = card("ДЕНЬГИ · УРОВЕНЬ")
        cash = ctk.CTkFrame(box, fg_color=BG, corner_radius=10)
        cash.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 14))
        cash.grid_columnconfigure(1, weight=1)
        ctk.CTkLabel(cash, text="Деньги", font=f(11, "bold"),
                     text_color=MUTED).grid(row=0, column=0, sticky="w",
                                            padx=(16, 10), pady=(14, 6))
        self.alt_entry_money = NumberEntry(
            cash, integer=True, allow_suffix=True, width=260, height=42,
            corner_radius=10, fg_color=SURFACE_HI, border_color=BORDER,
            font=f(15, "bold"), placeholder_text="1 000 000")
        self.alt_entry_money.grid(row=0, column=1, sticky="ew", pady=(14, 6))
        SoftButton(cash, color=SUCCESS, text="Выставить деньги", height=42,
                   corner_radius=10, font=f(11, "bold"),
                   command=lambda: self._t_money_from(self.alt_entry_money)
                   ).grid(row=0, column=2, sticky="ew", padx=(12, 16), pady=(14, 6))
        ctk.CTkLabel(cash, text="Уровень / опыт", font=f(11, "bold"),
                     text_color=MUTED).grid(row=1, column=0, sticky="w",
                                            padx=(16, 10), pady=(6, 16))
        self.alt_entry_level = NumberEntry(
            cash, integer=True, width=220, height=42, corner_radius=10,
            fg_color=SURFACE_HI, border_color=BORDER, font=f(15, "bold"),
            placeholder_text="100")
        self.alt_entry_level.grid(row=1, column=1, sticky="ew", pady=(6, 16))
        SoftButton(cash, color=ACCENT, text="Выставить уровень", height=42,
                   corner_radius=10, font=f(11, "bold"),
                   command=lambda: self._t_level_from(self.alt_entry_level)
                   ).grid(row=1, column=2, sticky="ew", padx=(12, 16), pady=(6, 16))

        box, row = card("ТРАНСПОРТ")
        fleet = ctk.CTkFrame(box, fg_color="transparent")
        fleet.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 16))
        for column in range(3):
            fleet.grid_columnconfigure(column, weight=1)
        for index, (label, cmd) in enumerate((
                ("Починить транспорт", self._t_repair_alt),
                ("Заправить транспорт", self._t_refuel_alt),
                ("Пробег 0 км", self._t_odometer_alt))):
            SoftButton(fleet, color=SURFACE_HI, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=cmd).grid(row=0, column=index, sticky="ew",
                                         padx=5, pady=6)

        box, row = card("НАВЫКИ ВОДИТЕЛЯ")
        self.alt_skills_host = ctk.CTkFrame(box, fg_color="transparent")
        self.alt_skills_host.grid(row=row, column=0, sticky="ew", padx=16,
                                  pady=(0, 12))
        self.alt_skills_host.grid_columnconfigure(0, weight=1)
        self._rebuild_alt_skills()
        self.alt_skills_button = SoftButton(
            box, color=ACCENT_SOFT, text="Прокачать все навыки",
            height=42, corner_radius=10, font=f(11, "bold"),
            command=lambda: self._t_skills(self._alt_mode()))
        self.alt_skills_button.grid(row=row + 2, column=0, sticky="ew",
                                    padx=16, pady=(0, 16))

    def _alt_mode(self) -> str:
        return save_tools.alt_vehicle_mode(self.game)

    def _rebuild_alt_skills(self):
        """Skills depend on the active game (car for ATS, bus for ETS2)."""
        host = getattr(self, "alt_skills_host", None)
        if host is None:
            return
        for child in host.winfo_children():
            child.destroy()
        mode = self._alt_mode()
        self._build_skills_table(host, 0, mode)
        button = getattr(self, "alt_skills_button", None)
        if button is not None:
            button.set_enabled(bool(mode and mode in ("truck", "bus")))

    def _build_skills_table(self, parent, row: int, mode: str = "truck"):
        """Game-named skills with real rank buttons for the given mode."""
        keys, labels, caps = save_tools.skills_for_mode(mode)
        skills = ctk.CTkFrame(parent, fg_color="transparent")
        skills.grid(row=row, column=0, sticky="ew")
        skills.grid_columnconfigure(0, weight=1)
        for column in range(1, 8):
            skills.grid_columnconfigure(column, minsize=34)

        if mode == "car":
            # SCS does not expose truck-style ranks for ATS cars: progression
            # is Courier Rating / reviews / Perfect Delivery Streak only.
            info = (
                "У легковых авто нет навыков фур. Прогресс: рейтинг курьера "
                "(последние 25 заказов), отзывы и серия идеальных доставок.\n"
                "Рейтинг: " + ", ".join(save_tools.CAR_RATING_LABELS) + "\n"
                "Пороги уровней: 2.6 / 3.6 / 4.6 · "
                "Серии: 2 / 5 / 10 / 20 доставок."
            )
            ctk.CTkLabel(skills, text=info, font=f(10), text_color=MUTED,
                         wraplength=740, justify="left", anchor="w").grid(
                row=1, column=0, columnspan=7, sticky="w", pady=(0, 8))
            return skills

        note = ("Цифра = целевой уровень. Текущий не понижается."
                if mode == "truck" else
                "У автобусов 3 ранга; английские названия — из SCS Wiki "
                "(в ATS русской локализации этих строк нет).")
        for index, key in enumerate(keys, 1):
            ctk.CTkLabel(skills, text=labels[key], font=f(11), text_color=MUTED,
                         anchor="w").grid(row=index, column=0, sticky="w",
                                          padx=(0, 8), pady=3)
            for level in range(1, caps[key] + 1):
                SoftButton(
                    skills, color=SURFACE_HI, text=str(level), width=30,
                    height=32, corner_radius=7, font=f(10, "bold"),
                    command=lambda k=key, v=level, m=mode: self._t_skill_level(k, v, m)
                    ).grid(row=index, column=level, sticky="ew", padx=2, pady=3)
        ctk.CTkLabel(skills, text=note, font=f(9), text_color=FAINT,
                     anchor="w", wraplength=740, justify="left").grid(
            row=len(keys) + 1, column=0, columnspan=7, sticky="w", pady=(6, 0))
        return skills

    # ─── Tuner actions ────────────────────────────────────────────────────────

    def _t_edit(self, fn, title: str):
        if not self.save_mgr.current_content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return
        if self.pref("confirm_edits", False) and not messagebox.askyesno(
                "Подтверждение",
                f"Применить «{title}» к сохранению?\nБэкап будет создан автоматически.",
                parent=self):
            return

        def worker():
            clone = self._clone_save_manager()
            original = clone.current_content or ""
            try:
                edited, count = fn(original)
                valid, reason = save_tools.validate_save_edit(original, edited)
                if not valid:
                    return False, reason, 0, clone
                ok, msg = clone.write_content(edited)
                return bool(ok), str(msg), int(count), clone
            except Exception as exc:
                return False, str(exc), 0, clone

        def done(data):
            ok, msg, count, clone = data
            if ok:
                self.toast(title, f"Изменено полей: {count}. {msg}", "success")
                path = str(clone.current_save_path or self.save_mgr.current_save_path or "")
                if path:
                    self._load_selected_save(path)
            else:
                self.toast("Правка отменена" if "отменен" in msg.lower() else "Ошибка",
                           msg, "error")

        self._run_heavy("Правка сохранения", worker, done)

    def _t_vehicle_mode(self, key: str):
        mode = (save_tools.alt_vehicle_mode(self.game) if key == "alt" else key)
        if not mode:
            self.toast("Недоступно", "Для этой игры такой режим недоступен", "warn")
            return
        label = save_tools.VEHICLE_MODE_LABELS[mode]
        self._t_edit(lambda content: save_tools.set_vehicle_mode(
            content, mode, self.game), f"Режим: {label}")

    def _t_money(self):
        self._t_money_from(self.entry_money)

    def _t_money_from(self, entry):
        amount = save_tools.parse_money_input(entry.get())
        if amount is None:
            self.toast("Ошибка", "Введите сумму, например 1000000 или 1кк", "warn")
            return
        self._t_edit(lambda c: save_tools.set_money(c, str(amount)), "Деньги")

    def _t_money_preset(self, mode: str, amount=None):
        """Prefill the money entry only -- never call _t_edit/write_content."""
        fallback = ""
        if self.save_mgr.current_content:
            try:
                fallback = str(save_tools.read_money(self.save_mgr.current_content))
            except Exception:
                fallback = ""
        value = save_tools.money_preset(
            self.entry_money.get(), mode, amount, fallback)
        if mode == "clear":
            self.entry_money.delete(0, "end")
            self.toast("Сумма очищена", "Поле деньги пусто — правка не применялась", "info")
            return
        if value is None:
            self.toast("Нет суммы", "Введите сумму или загрузите сохранение", "warn")
            return
        self.entry_money.delete(0, "end")
        self.entry_money.insert(0, self._money_display(value))

    def _t_character_preset(self, name: str):
        if name not in CHARACTER_PRESETS:
            return
        if not self.save_mgr.current_content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return
        try:
            level, values = save_tools.character_preset_values(
                self.save_mgr.current_content, *CHARACTER_PRESETS[name])
        except Exception as e:
            self.toast("Ошибка пресета", str(e), "error")
            return
        driver_ids = self.save_mgr.owned_driver_ids()

        def apply(content: str) -> tuple[str, int]:
            content, a = save_tools.set_level(content, level)
            content, b = save_tools.set_skills(content, values, driver_ids)
            return content, a + b

        # One fn -> one validation and one save write for level + skills + ADR.
        self._t_edit(apply, f"Пресет «{name}»")

    def _t_level(self):
        self._t_level_from(self.entry_level)

    def _t_level_from(self, entry):
        level = save_tools.parse_int_input(entry.get())
        if level is None or not 1 <= level <= 151:
            self.toast("Ошибка", "Введите целый уровень (1–151)", "warn")
            return
        self._t_edit(lambda c: save_tools.set_level(c, str(level)), "Уровень")

    def _t_skills(self, mode: str = "truck"):
        keys, _labels, caps = save_tools.skills_for_mode(mode)
        if not keys:
            self.toast("Недоступно", "У легковых авто нет навыков фур", "warn")
            return
        if mode != "truck" and not save_tools.has_skill_keys(
                self.save_mgr.current_content or "", keys):
            self.toast("Навыки не найдены",
                       "В этом сохранении нет полей навыков выбранного режима",
                       "warn")
            return
        values = {key: caps[key] for key in keys}
        driver_ids = self.save_mgr.owned_driver_ids() if mode == "truck" else None
        self._t_edit(
            lambda c: save_tools.set_skills(c, values, driver_ids,
                                            keys=keys, max_levels=caps),
            "Навыки")

    def _t_skill_level(self, key: str, level: int, mode: str = "truck"):
        keys, labels, caps = save_tools.skills_for_mode(mode)
        if key not in keys:
            return
        level = max(0, min(caps[key], level))
        if mode != "truck" and not save_tools.has_skill_keys(
                self.save_mgr.current_content or "", (key,)):
            self.toast("Навык не найден",
                       "В сохранении нет поля этого навыка", "warn")
            return
        driver_ids = self.save_mgr.owned_driver_ids() if mode == "truck" else None
        label = labels.get(key, key)
        self._t_edit(
            lambda c: save_tools.set_skills(c, {key: level}, driver_ids,
                                            keys=keys, max_levels=caps),
            f"{label}: {level}")

    def _t_drivers_max(self):
        values = {k: save_tools.MAX_SKILL for k in save_tools.SKILL_KEYS}
        values["adr"] = save_tools.MAX_ADR
        driver_ids = self.save_mgr.owned_driver_ids()
        self._t_edit(lambda c: save_tools.set_skills(c, values, driver_ids),
                     "Водители прокачаны")

    def _t_one_skill(self, key: str, value: int):
        driver_ids = self.save_mgr.owned_driver_ids()
        self._t_edit(lambda c: save_tools.set_skills(c, {key: value}, driver_ids),
                     f"Навык {key}")

    def _t_max_level(self):
        self._t_edit(lambda c: save_tools.set_level(c, 100), "Уровень 100")

    def _t_cities(self):
        self._t_edit(lambda c: save_tools.unlock_cities(c, True), "Города открыты")

    def _t_garages(self):
        if not self.save_mgr.current_content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return
        opened, total = save_tools.garage_unlock_stats(self.save_mgr.current_content)
        if not total:
            self.toast("Гаражи", "В сохранении нет гаражей", "warn")
            return
        if opened == total:
            self.toast("Гаражи", f"Все гаражи уже открыты ({total})", "info")
            return
        self._t_edit(lambda c: save_tools.unlock_garages(c), "Гаражи открыты")

    def _map_reference(self, path: str, force: bool = False):
        """Cached (reference ids, source path); never scans on the UI thread."""
        return self._map_reference_cache.get((self.game, path), ([], ""))

    def _map_details_key(self, content=None, path=None, reference=None,
                         source=""):
        content = (self.save_mgr.current_content if content is None
                   else content) or ""
        if path is None:
            path = str(self.save_mgr.current_save_path or "")
        else:
            path = str(path or "")
        if reference is None:
            reference, source = self._map_reference(path)
        reference = reference or []
        # _map_reference() builds a fresh empty list on every cache miss, so
        # its id() must not be part of the key when there is no reference yet.
        ref_id = "empty" if not reference else id(reference)
        return (self.game, path, len(content), id(content),
                len(reference), ref_id, source)

    def _compute_map_details(self, content="", reference=(), source="") -> str:
        """Pure count work; safe to call from a background thread."""
        full = save_tools.full_discovered_ids(self.game)
        current = save_tools.read_discovered_items(content) if content else []
        info = save_tools.map_breakdown(full, current, reference, source)
        return format_map_info(info)

    def _cached_map_details(self):
        content = self.save_mgr.current_content or ""
        path = str(self.save_mgr.current_save_path or "")
        reference, source = self._map_reference(path)
        return self._map_details_cache.get(
            self._map_details_key(content, path, reference, source))

    def _publish_map_details(self, text: str):
        if hasattr(self, "lbl_map_details"):
            self.lbl_map_details.configure(text=text)

    def _schedule_map_reference(self, path: str, force: bool = False):
        """Rebuild the mod-aware map template in the background, using CPU cores."""
        key = (self.game, path)
        if not path or (not force and key in self._map_reference_cache):
            return

        def worker():
            clone = self._clone_save_manager()
            reference, source = clone.find_map_reference(path)
            return key, reference, source

        def done(data):
            result_key, reference, source = data
            if result_key[0] == self.game:
                self._map_reference_cache[result_key] = (reference, source)
            try:
                text = self._compute_map_details(
                    self.save_mgr.current_content or "", reference, source)
                self._map_details_cache[self._map_details_key()] = text
            except Exception:
                text = self._cached_map_details() or ""
            self._publish_map_details(text or "Карта: детали недоступны")
            if getattr(self, "_map_details_toast", False):
                self._map_details_toast = False
                self.toast("Карта: детали", (text or "").replace("\n", " "),
                           "info")

        self._run_heavy("Сканирую сохранения", worker, done)

    def _map_details_text(self, force: bool = False) -> str:
        """Direct computation kept for diagnostics; the UI uses the cache."""
        content = self.save_mgr.current_content or ""
        path = str(self.save_mgr.current_save_path or "")
        reference, source = self._map_reference(path)
        return self._compute_map_details(content, reference, source)

    def _refresh_map_details(self, force: bool = False):
        path = str(self.save_mgr.current_save_path or "")
        if force:
            self._schedule_map_reference(path, force=True)
        text = self._cached_map_details()
        if text is None:
            content = self.save_mgr.current_content or ""
            text = ("Карта: загрузите сохранение" if not path or not content
                    else "Карта: считаю…")
        self._publish_map_details(text)

    def _show_map_details(self):
        path = str(self.save_mgr.current_save_path or "")
        cached = self._cached_map_details()
        self._refresh_map_details(force=bool(path))
        if cached:
            self._map_details_toast = False
            self.toast("Карта: детали", cached.replace("\n", " "), "info")
        elif path:
            self._map_details_toast = True
            self.toast("Карта: детали", "Считаю карту…", "info")
        else:
            self._map_details_toast = False
            self.toast("Карта: детали", "Загрузите сохранение", "info")

    def _t_map100(self):
        # A discovered map is stored as thousands of item hashes.  Scan the
        # local saves with all available cores, then write the merged result.
        if not self.save_mgr.current_content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return
        path = str(self.save_mgr.current_save_path) if self.save_mgr.current_save_path else ""

        def worker():
            clone = self._clone_save_manager()
            reference, source = clone.find_map_reference(path)
            edited, count = save_tools.unlock_map(clone.current_content or "",
                                                 reference, self.game)
            valid, reason = save_tools.validate_save_edit(clone.current_content or "", edited)
            if not valid:
                return {"ok": False, "error": reason}
            ok, msg = clone.write_content(edited)
            return {"ok": ok, "error": "" if ok else msg, "clone": clone,
                    "vehicles": clone.read_vehicles() if ok else [],
                    "full": save_tools.full_discovered_ids(self.game) if ok else [],
                    "count": count, "reference": reference, "source": source}

        def done(data):
            if not data["ok"]:
                self.toast("Правка отменена", data["error"], "error")
                return
            clone = data["clone"]
            manager = self.save_mgr
            manager.current_save_path = clone.current_save_path
            manager.current_content = clone.current_content
            manager.is_encrypted = clone.is_encrypted
            manager.save_format = clone.save_format
            manager._parsed = clone._parsed
            manager._vehicles_content = clone._vehicles_content
            manager._vehicles_cache = clone._vehicles_cache
            self.vehicles = data["vehicles"]
            self._render_vehicle_selector()
            self._render_trailers()
            self._show_selected_vehicle()
            if path:
                self._map_reference_cache[(self.game, path)] = (
                    data["reference"], data["source"])
            info = save_tools.map_breakdown(
                data["full"], save_tools.read_discovered_items(
                    manager.current_content or ""),
                data["reference"], data["source"])
            self._map_details_cache[self._map_details_key()] = format_map_info(info)
            self._refresh_map_details()
            full = data["full"]
            if data["source"]:
                self.toast("Карта",
                           f"{len(full)} точек базовой карты + "
                           f"{len(data['reference'])} из сохранений",
                           "info")
            elif full:
                self.toast("Карта", f"Открыто точек: {len(full)}", "info")

        self._run_heavy("Открываю карту", worker, done)

    def _t_dealers(self):
        self._t_edit(lambda c: save_tools.unlock_dealers(c, True), "Автосалоны открыты")

    def _t_recruits(self):
        self._t_edit(lambda c: save_tools.unlock_recruitments(c, True),
                     "Кадровые агентства открыты")

    def _t_repair_all(self):
        vehicle_ids = self.save_mgr.owned_vehicle_ids()
        self._t_edit(lambda c: save_tools.repair_all_fleet(c, vehicle_ids),
                     "Автопарк починен")

    def _alt_vehicle_ids(self) -> set[str]:
        ids = self.save_mgr.owned_car_bus_ids()
        if not ids:
            label = self._alt_label().lower()
            self.toast("Нет транспорта",
                       f"В сохранении нет {label}. Купите его в игре.", "warn")
        return ids

    def _t_repair_alt(self):
        ids = self._alt_vehicle_ids()
        if ids:
            self._t_edit(lambda c: save_tools.repair_all_fleet(c, ids),
                         "Транспорт починен")

    def _t_refuel_alt(self):
        ids = self._alt_vehicle_ids()
        if ids:
            self._t_edit(lambda c: save_tools.refuel_all(c, ids),
                         "Транспорт заправлен")

    def _t_odometer_alt(self):
        ids = self._alt_vehicle_ids()
        if ids:
            self._t_edit(lambda c: save_tools.reset_odometers(c, ids),
                         "Пробег сброшен")

    def _t_refuel_all(self):
        vehicle_ids = self.save_mgr.owned_vehicle_ids()
        self._t_edit(lambda c: save_tools.refuel_all(c, vehicle_ids),
                     "Все заправлены")

    def _t_odometer(self):
        vehicle_ids = self.save_mgr.owned_vehicle_ids()
        self._t_edit(lambda c: save_tools.reset_odometers(c, vehicle_ids),
                     "Пробег сброшен")

    def _config_file(self):
        docs = self.mod_mgr.ets2_docs_path
        if not docs:
            self.toast("Путь не найден", "Укажите папку игры", "warn")
            return None
        cfg = docs / "config.cfg"
        if not cfg.exists():
            self.toast("Нет config.cfg", "Запустите игру один раз", "warn")
            return None
        return cfg

    def _write_text_backed_up(self, path: Path, content: str,
                              original: str, kind: str) -> bool:
        """Validate, back up and atomically replace a small game text file."""
        if kind == "sii":
            valid, reason = save_tools.validate_save_edit(original, content)
            if not valid:
                self.toast("Правка отменена", reason, "error")
                return False
        elif not content.strip():
            self.toast("Правка отменена", "Конфиг получился пустым", "error")
            return False
        backup = path.with_suffix(path.suffix + ".bak")
        temp = path.with_name(path.name + ".tmp")
        try:
            shutil.copy2(path, backup)
            if self.pref("config_backup", True):
                stamp = time.strftime("%Y%m%d-%H%M%S")
                shutil.copy2(path, path.with_name(
                    f"{path.name}.before-{stamp}.bak"))
            with open(temp, "w", encoding="utf-8", newline="") as handle:
                handle.write(content)
            os.replace(temp, path)
            invalidate_sii_file(path)
            return True
        except Exception as exc:
            try:
                if temp.exists():
                    temp.unlink()
            except OSError:
                pass
            # The backup was made first, so a failed replace can be rolled back.
            try:
                if backup.exists() and not path.read_bytes():
                    shutil.copy2(backup, path)
            except OSError:
                pass
            self.toast("Ошибка записи", str(exc), "error")
            return False

    def _apply_config_values(self, values: dict[str, str], title: str):
        cfg = self._config_file()
        if cfg is None:
            return
        try:
            original = cfg.read_text(encoding="utf-8", errors="ignore")
            content = original
            for key, value in values.items():
                content = save_tools.config_set(content, key, str(value))
        except Exception as exc:
            self.toast("Ошибка конфига", str(exc), "error")
            return
        if not self._write_text_backed_up(cfg, content, original, "cfg"):
            return
        self.toast(title, "Перезапустите игру; бэкап config.cfg.bak", "success")
        self._refresh_graphics_fields()

    def _gfx_apply_config(self):
        self._apply_config_values(self._gfx_entry_values(), "Конфиг сохранён")

    def _apply_custom_cvar(self):
        if not self.pref("graphics_custom", True):
            return
        key = getattr(self, "gfx_custom_key", None)
        value = getattr(self, "gfx_custom_value", None)
        if key is None or value is None:
            return
        name = key.get().strip()
        if not re.fullmatch(r"[a-z][a-z0-9_]{1,60}", name):
            self.toast("Некорректный cvar", "Имя: латиница, цифры и подчёркивание", "warn")
            return
        text = value.get().strip()
        if not text:
            self.toast("Нет значения", "Введите значение cvar", "warn")
            return
        self._apply_config_values({name: text}, f"Cvar {name}")

    def _refresh_graphics_fields(self):
        """Show the real config values, not hard-coded defaults."""
        entries = getattr(self, "gfx_entries", None)
        if entries is None:
            return
        cfg = self._config_file_silent()
        content = ""
        if cfg is not None:
            try:
                content = cfg.read_text(encoding="utf-8", errors="ignore")
            except Exception:
                content = ""
        fallbacks = {**save_tools.CONFIG_KEYS, **save_tools.FPS_UNLOCK,
                     "g_fps": "0"}
        for key, entry in entries.items():
            value = save_tools.config_get(content, key, "") if content else ""
            if not value:
                value = fallbacks.get(key, "")
            entry.delete(0, "end")
            entry.insert(0, str(value))

    def _config_file_silent(self):
        docs = self.mod_mgr.ets2_docs_path
        if not docs:
            return None
        cfg = docs / "config.cfg"
        return cfg if cfg.exists() else None

    def _gfx_entry_values(self):
        return {key: entry.raw() for key, entry in self.gfx_entries.items()}

    def _gfx_apply_preset(self, name: str):
        values = save_tools.GRAPHICS_PRESETS.get(name)
        if not values:
            return
        # Keep current FPS values untouched when changing image quality.
        values = {**self._gfx_entry_values(), **values}
        self._apply_config_values(values, f"Графика: {name}")

    def _gfx_unlock_fps(self):
        values = {**self._gfx_entry_values(), **save_tools.FPS_UNLOCK}
        self._apply_config_values(values, "Лимит 30 FPS снят")

    def _gfx_apply_fps(self, name: str):
        values = save_tools.FPS_PRESETS.get(name)
        if not values:
            return
        values = {**self._gfx_entry_values(), **values}
        self._apply_config_values(values, f"FPS: {name}")

    def _gfx_apply_entries(self):
        self._apply_config_values(self._gfx_entry_values(), "FPS сохранён")

    def _t_language(self, lang: str):
        docs = self.mod_mgr.ets2_docs_path
        if not docs:
            return
        changed = False
        cfg = docs / "config.cfg"
        if cfg.exists():
            original = cfg.read_text(encoding="utf-8", errors="ignore")
            edited = save_tools.config_set(original, "g_lang", lang)
            changed = self._write_text_backed_up(cfg, edited, original, "cfg") or changed
        if self.mod_mgr.profile_path:
            p = self.mod_mgr.profile_path / "profile.sii"
            if p.exists():
                original = p.read_text(encoding="utf-8", errors="ignore")
                edited, _count = save_tools.set_language_profile(original, lang)
                if original != edited:
                    changed = (self._write_text_backed_up(p, edited, original, "sii")
                               or changed)
        if changed:
            self.toast("Язык", lang.upper() + ". Перезапустите игру", "success")

    def _t_integrity(self):
        try:
            os.startfile(f"steam://validate/{self.mod_mgr.app_id}")
            self.toast("Проверка целостности", "Steam проверяет файлы игры", "success")
        except Exception as e:
            self.toast("Ошибка", str(e), "error")

    def _t_cache(self):
        docs = self.mod_mgr.ets2_docs_path
        if not docs:
            return
        cache = docs / "cache"
        if cache.exists():
            shutil.rmtree(cache, ignore_errors=True)
            self.toast("Кэш очищен", "Папка cache удалена", "success")
        else:
            self.toast("Кэш", "Папка cache не найдена", "warn")

    def _t_logs(self):
        docs = self.mod_mgr.ets2_docs_path
        log = docs / "game.log.txt" if docs else None
        if log and log.exists():
            log.write_text("", encoding="utf-8")
            self.toast("Логи очищены", "game.log.txt пуст", "success")
        else:
            self.toast("Логи", "game.log.txt не найден", "warn")

    def _t_version(self):
        app = self.mod_mgr.app_id
        self.toast("Смена версии", "Открыть бета-версии можно в Steam → Свойства → Бета", "info")
        try:
            os.startfile(f"steam://appproperties/{app}")
        except Exception:
            pass

    def _t_routes(self):
        self.route_overlay.deiconify()
        self.route_overlay.lift()

    def _build_buyshop_view(self):
        """One-click and per-model truck purchase; slow work stays off the UI thread."""
        scroll = ctk.CTkScrollableFrame(
            self.frame_buyshop, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        scroll.pack(fill="both", expand=True)
        scroll.grid_columnconfigure(0, weight=1)
        self.buyshop_scroll = scroll

        box = ctk.CTkFrame(scroll, fg_color=BG, corner_radius=12)
        box.grid(row=0, column=0, sticky="ew", padx=12, pady=12)
        box.grid_columnconfigure(0, weight=1)
        ctk.CTkLabel(box, text="ВСЕ ФУРЫ В ПОЛНОЙ КОМПЛЕКТАЦИИ", font=f(13, "bold"),
                     text_color=TEXT, anchor="w").grid(
            row=0, column=0, sticky="w", padx=18, pady=(16, 8))
        ctk.CTkLabel(
            box,
            text="Программа возьмёт модели и совместимые аксессуары из файлов "
                 "выбранной игры, добавит грузовики в свободные места гаражей и "
                 "сделает бэкап. Первый запуск готовит план, второй — записывает. "
                 "Деньги не списываются. Закройте игру перед правкой.",
            font=f(11), text_color=MUTED, wraplength=720, justify="left",
            anchor="w").grid(row=1, column=0, sticky="w", padx=18, pady=(0, 14))
        self.lbl_buyshop_owned = ctk.CTkLabel(
            box, text="Загрузите сохранение, чтобы увидеть купленные фуры.",
            font=f(10, "bold"), text_color=MUTED, anchor="w", justify="left")
        self.lbl_buyshop_owned.grid(row=2, column=0, sticky="w", padx=18, pady=(0, 3))
        self.lbl_buyshop_result = ctk.CTkLabel(
            box, text="Загрузите сохранение в разделе «Ремонт».", font=f(10),
            text_color=FAINT, anchor="w", wraplength=720, justify="left")
        self.lbl_buyshop_result.grid(row=3, column=0, sticky="w", padx=18, pady=(0, 16))

        cards_box = ctk.CTkFrame(scroll, fg_color=BG, corner_radius=12)
        cards_box.grid(row=1, column=0, sticky="ew", padx=12, pady=(0, 12))
        cards_box.grid_columnconfigure(0, weight=1)
        ctk.CTkLabel(cards_box, text="ФУРЫ ПО МОДЕЛЯМ", font=f(13, "bold"),
                     text_color=TEXT, anchor="w").grid(
            row=0, column=0, sticky="w", padx=18, pady=(16, 4))
        ctk.CTkLabel(
            cards_box,
            text="Зелёная кнопка покупает одну выбранную модель в полной "
                 "комплектации. Купленные модели помечены и не дублируются.",
            font=f(10), text_color=MUTED, wraplength=720, justify="left",
            anchor="w").grid(row=1, column=0, sticky="w", padx=18, pady=(0, 10))
        self.buyshop_cards = ctk.CTkFrame(cards_box, fg_color="transparent")
        self.buyshop_cards.grid(row=2, column=0, sticky="ew", padx=12, pady=(0, 14))
        for column in range(3):
            self.buyshop_cards.grid_columnconfigure(column, weight=1)
        try:
            photo = Image.open(assets_dir() / "truck_photo.png")
            self.truck_photo = ctk.CTkImage(
                light_image=photo, dark_image=photo.copy(), size=(116, 92))
        except Exception:
            self.truck_photo = None

        self._buy_buttons = {}
        self._buyshop_options = []
        self._buyshop_cards_key = None
        self._buyshop_cards_pending = ""
        self._single_buy_plan = None
        self._single_buy_model = None
        self._single_buy_content = None
        self._single_buy_game = None

    @staticmethod
    def _truck_buy_label(option) -> str:
        if option.owned:
            return "УЖЕ КУПЛЕНА"
        if not option.template:
            return "НЕТ ШАБЛОНА"
        return "КУПИТЬ ФУРУ"

    def _refresh_buyshop_cards(self, force: bool = False):
        if not hasattr(self, "buyshop_cards"):
            return
        content = self.save_mgr.current_content
        availability = self.game_availability.get(self.game)
        exe = availability.exe if availability is not None else None
        key = None
        if content and exe:
            # A file signature is enough for a cache key; hashing a 10-20 MB
            # save on every tab switch blocked the UI thread.
            save_path = self.save_mgr.current_save_path
            try:
                stat = save_path.stat() if save_path else None
                signature = (int(stat.st_mtime_ns), int(stat.st_size)) if stat else ("", "")
            except OSError:
                signature = ("", "")
            key = (self.game, str(exe), str(save_path), signature)
            if (not force and key == self._buyshop_cards_key
                    and getattr(self, "_buyshop_options", None) is not None):
                return
        for widget in self.buyshop_cards.winfo_children():
            widget.destroy()
        self._buy_buttons = {}
        self._buyshop_options = []
        if not content:
            self.lbl_buyshop_owned.configure(
                text="Загрузите сохранение, чтобы увидеть купленные фуры.",
                text_color=MUTED)
            ctk.CTkLabel(self.buyshop_cards,
                         text="Сохранение не загружено", font=f(11),
                         text_color=FAINT).grid(row=0, column=0, sticky="w", padx=6)
            self._buyshop_cards_key = None
            self._buyshop_cards_pending = ""
            return
        if not exe:
            self.lbl_buyshop_owned.configure(text="Каталог игры не найден",
                                             text_color=WARN)
            ctk.CTkLabel(self.buyshop_cards,
                         text=f"Для списка моделей нужна установленная игра "
                              f"({self.game.upper()})", font=f(11),
                         text_color=WARN).grid(row=0, column=0, sticky="w", padx=6)
            self._buyshop_cards_key = None
            self._buyshop_cards_pending = ""
            return
        self._buyshop_cards_key = None
        self._buyshop_cards_pending = key
        self.lbl_buyshop_owned.configure(text="Сверяю модели с сохранением…",
                                         text_color=MUTED)
        ctk.CTkLabel(self.buyshop_cards, text="Читаю каталог игры…", font=f(11),
                     text_color=FAINT).grid(row=0, column=0, sticky="w", padx=6)

        def worker():
            from truck_shop import TruckCatalog, inventory
            catalog = TruckCatalog.from_install(self.game, exe)
            return inventory(content, catalog)

        def done(options):
            if self._buyshop_cards_pending != key:
                return
            self._buyshop_cards_pending = ""
            if getattr(self, "current_tab", None) != "buyshop":
                return
            self._render_buyshop_cards(options)
            self._buyshop_cards_key = key

        self._run_heavy("Список фур", worker, done)

    def _render_buyshop_cards(self, options):
        for widget in self.buyshop_cards.winfo_children():
            widget.destroy()
        self._buy_buttons = {}
        self._buyshop_options = list(options)
        owned = sum(1 for option in options if option.owned)
        self.lbl_buyshop_owned.configure(
            text=f"Куплено моделей: {owned} из {len(options)}",
            text_color=SUCCESS if owned else MUTED)
        if not options:
            ctk.CTkLabel(self.buyshop_cards,
                         text="В каталоге установленной игры нет моделей грузовиков",
                         font=f(11), text_color=WARN).grid(
                row=0, column=0, sticky="w", padx=6)
            return
        for index, option in enumerate(options):
            row, column = divmod(index, 3)
            card = ctk.CTkFrame(self.buyshop_cards, fg_color=SURFACE_HI,
                                corner_radius=10)
            card.grid(row=row, column=column, sticky="nsew", padx=6, pady=6)
            if self.truck_photo is not None:
                ctk.CTkLabel(card, image=self.truck_photo, text="").pack(
                    pady=(10, 2))
            ctk.CTkLabel(card, text=option.name, font=f(11, "bold"),
                         text_color=TEXT, wraplength=190, justify="center").pack(
                padx=8, pady=(2, 2))
            ctk.CTkLabel(
                card, text="КУПЛЕНА" if option.owned else "НЕ КУПЛЕНА",
                font=f(9, "bold"),
                text_color=SUCCESS if option.owned else WARN).pack(pady=(0, 8))
            button = SoftButton(
                card, color=SUCCESS if option.can_buy else SURFACE,
                text=self._truck_buy_label(option), height=34, width=150,
                corner_radius=8, font=f(10, "bold"),
                command=lambda m=option.model: self._buy_single_truck(m))
            button.pack(fill="x", padx=10, pady=(0, 10))
            button.set_enabled(option.can_buy)
            self._buy_buttons[option.model] = button

    def _reset_card_buttons(self):
        for option in getattr(self, "_buyshop_options", ()):
            button = getattr(self, "_buy_buttons", {}).get(option.model)
            if button is not None:
                button.set_enabled(option.can_buy)
                button.set_text(self._truck_buy_label(option))

    def _buy_all_trucks(self):
        content = self.save_mgr.current_content
        if not content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return
        self._reset_single_buy_plan()

        # Second click on the same prepared plan writes it; a changed save or
        # game invalidates the plan so a stale edit can never be applied.
        plan = getattr(self, "_buy_plan", None)
        if plan is not None:
            if (getattr(self, "_buy_plan_game", None) != self.game
                    or getattr(self, "_buy_plan_content", None) != content):
                self._reset_buy_plan("Сохранение изменилось — план сброшен.")
                self.toast("Покупка Фур", "План устарел, подготовьте заново", "warn")
                return
            self._apply_buy_plan()
            return

        availability = self.game_availability.get(self.game)
        exe = availability.exe if availability is not None else None
        if not exe:
            self.toast("Игра не найдена",
                       f"Для каталога нужна установленная игра ({self.game.upper()})",
                       "warn")
            return

        self.btn_buy_all_trucks.set_enabled(False)
        self.btn_buy_all_trucks.set_text("ГОТОВЛЮ КОМПЛЕКТАЦИИ…")
        self.lbl_buyshop_result.configure(
            text="Читаю описания грузовиков из установленной игры…",
            text_color=MUTED)

        def worker():
            try:
                from truck_shop import TruckCatalog, prepare_purchase
                catalog = TruckCatalog.from_install(self.game, exe)
                return prepare_purchase(content, self.game, catalog), ""
            except Exception as exc:
                return None, str(exc)

        def done(result):
            prepared, error = result
            if error or prepared is None:
                self.btn_buy_all_trucks.set_enabled(True)
                self.btn_buy_all_trucks.set_text("КУПИТЬ ВСЕ ФУРЫ")
                self.lbl_buyshop_result.configure(text=f"Ошибка: {error}",
                                                 text_color=DANGER)
                self.toast("Покупка Фур", error or "Не удалось подготовить", "error")
                return
            self._buy_plan = prepared
            self._buy_plan_game = self.game
            self._buy_plan_content = content
            self.btn_buy_all_trucks.set_enabled(True)
            self.btn_buy_all_trucks.set_text("ПОДТВЕРДИТЬ И ЗАПИСАТЬ")
            summary = prepared.report.summary()
            self.lbl_buyshop_result.configure(
                text=(summary + "\n\nНажмите «ПОДТВЕРДИТЬ И ЗАПИСАТЬ» ещё раз — "
                      "будет создан бэкап сохранения."),
                text_color=SUCCESS)

        self._run_heavy("Готовлю грузовики", worker, done)

    def _reset_buy_plan(self, message: str = ""):
        self._buy_plan = None
        self._buy_plan_game = None
        self._buy_plan_content = None
        if hasattr(self, "btn_buy_all_trucks"):
            self.btn_buy_all_trucks.set_enabled(True)
            self.btn_buy_all_trucks.set_text("КУПИТЬ ВСЕ ФУРЫ")
        if message and hasattr(self, "lbl_buyshop_result"):
            self.lbl_buyshop_result.configure(text=message, text_color=FAINT)

    def _apply_buy_plan(self):
        plan = self._buy_plan
        self.btn_buy_all_trucks.set_enabled(False)
        self.btn_buy_all_trucks.set_text("ЗАПИСЫВАЮ…")
        ok, message = self.save_mgr.write_content(plan.text)
        self._reset_buy_plan()
        if ok:
            self.lbl_buyshop_result.configure(
                text=plan.report.summary() + "\n\n" + message, text_color=SUCCESS)
            self.toast("Покупка Фур",
                       f"Добавлено грузовиков: {len(plan.report.added)}", "success")
            self._refresh_buyshop_cards(force=True)
        else:
            self.lbl_buyshop_result.configure(text=f"Ошибка: {message}",
                                             text_color=DANGER)
            self.toast("Покупка Фур", message, "error")

    def _reset_single_buy_plan(self, message: str = ""):
        self._single_buy_plan = None
        self._single_buy_model = None
        self._single_buy_content = None
        self._single_buy_game = None
        self._reset_card_buttons()
        if message and hasattr(self, "lbl_buyshop_result"):
            self.lbl_buyshop_result.configure(text=message, text_color=FAINT)

    def _buy_single_truck(self, model: str):
        content = self.save_mgr.current_content
        if not content:
            self.toast("Нет сохранения", "Загрузите сохранение в «Ремонт»", "warn")
            return

        plan = getattr(self, "_single_buy_plan", None)
        if plan is not None:
            stale = (self._single_buy_model != model
                     or self._single_buy_content != content
                     or self._single_buy_game != self.game)
            if stale:
                self._reset_single_buy_plan("План устарел — подготовьте заново.")
                self.toast("Покупка Фур", "План устарел, подготовьте заново", "warn")
                return
            self._apply_single_plan(model)
            return

        availability = self.game_availability.get(self.game)
        exe = availability.exe if availability is not None else None
        if not exe:
            self.toast("Игра не найдена",
                       f"Для каталога нужна установленная игра ({self.game.upper()})",
                       "warn")
            return
        self._reset_buy_plan()
        option = next((item for item in getattr(self, "_buyshop_options", ())
                       if item.model == model), None)
        if option is not None and not option.can_buy:
            self.toast("Покупка Фур",
                       "Модель уже куплена или для неё нет шаблона", "warn")
            return
        button = getattr(self, "_buy_buttons", {}).get(model)
        if button is not None:
            button.set_enabled(False)
            button.set_text("ГОТОВЛЮ…")
        self.lbl_buyshop_result.configure(
            text=f"Готовлю покупку: {option.name if option else model}…",
            text_color=MUTED)

        def worker():
            try:
                from truck_shop import TruckCatalog, prepare_purchase
                catalog = TruckCatalog.from_install(self.game, exe)
                return prepare_purchase(content, self.game, catalog,
                                        only_models={model}), ""
            except Exception as exc:
                return None, str(exc)

        def done(result):
            prepared, error = result
            if error or prepared is None:
                self._reset_single_buy_plan()
                self.lbl_buyshop_result.configure(text=f"Ошибка: {error}",
                                                  text_color=DANGER)
                self.toast("Покупка Фур", error or "Не удалось подготовить", "error")
                return
            self._single_buy_plan = prepared
            self._single_buy_model = model
            self._single_buy_content = content
            self._single_buy_game = self.game
            if button is not None:
                button.set_enabled(True)
                button.set_text("ПОДТВЕРДИТЬ")
            self.lbl_buyshop_result.configure(
                text=prepared.report.summary() + "\n\n"
                     "Нажмите «ПОДТВЕРДИТЬ» ещё раз — будет создан бэкап.",
                text_color=SUCCESS)

        self._run_heavy(f"Готовлю {model}", worker, done)

    def _apply_single_plan(self, model: str):
        plan = self._single_buy_plan
        button = getattr(self, "_buy_buttons", {}).get(model)
        if button is not None:
            button.set_enabled(False)
            button.set_text("ЗАПИСЫВАЮ…")
        ok, message = self.save_mgr.write_content(plan.text)
        self._reset_single_buy_plan()
        if ok:
            self.lbl_buyshop_result.configure(
                text=plan.report.summary() + "\n\n" + message, text_color=SUCCESS)
            self.toast("Покупка Фур",
                       f"Добавлена модель: {model}", "success")
            self._refresh_buyshop_cards(force=True)
        else:
            self.lbl_buyshop_result.configure(text=f"Ошибка: {message}",
                                             text_color=DANGER)
            self.toast("Покупка Фур", message, "error")

    def _build_graphics_view(self):
        """Quality presets and FPS controls, separate from the truck panel."""
        self.graphics_scroll = ctk.CTkScrollableFrame(
            self.frame_graphics, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.graphics_scroll.pack(fill="both", expand=True)
        self.graphics_scroll.grid_columnconfigure(0, weight=1)

        def card(title: str):
            box = ctk.CTkFrame(self.graphics_scroll, fg_color=BG, corner_radius=12)
            box.grid(row=len(self.graphics_scroll.winfo_children()), column=0,
                     sticky="ew", padx=12, pady=(12, 0))
            box.grid_columnconfigure(0, weight=1)
            ctk.CTkLabel(box, text=title, font=f(10, "bold"), text_color=MUTED,
                         anchor="w").grid(row=0, column=0, sticky="w",
                                          padx=16, pady=(12, 8))
            return box, 1

        rec, row = card("ВАЖНО")
        ctk.CTkLabel(
            rec, text="Закройте игру перед правкой. Пресеты ставят те же "
                      "переменные config.cfg, что и игровые настройки; "
                      "g_gfx_quality = -1 означает «свои настройки» — игра не "
                      "перезапишет выбранные значения. Бэкап: config.cfg.bak.",
            font=f(11), text_color=MUTED, wraplength=760, justify="left",
            anchor="w").grid(row=row, column=0, sticky="w", padx=16, pady=(0, 16))

        box, row = card("КАЧЕСТВО")
        presets = ctk.CTkFrame(box, fg_color="transparent")
        presets.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 8))
        for column in range(4):
            presets.grid_columnconfigure(column, weight=1)
        for index, name in enumerate(save_tools.GRAPHICS_PRESETS):
            SoftButton(presets, color=ACCENT_SOFT, text=name, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=lambda n=name: self._gfx_apply_preset(n)
                       ).grid(row=0, column=index, sticky="ew", padx=5, pady=6)
        self.lbl_graphics_hint = ctk.CTkLabel(
            box, text="Низкие / Средние / Высокие / Ультра — как в игре, но "
                      "через config.cfg (без запуска движка). "
                      "Трафик и буфер страниц — в карточке ниже.",
            font=f(9), text_color=FAINT, anchor="w", wraplength=740,
            justify="left")
        self.lbl_graphics_hint.grid(row=row + 1, column=0, sticky="w",
                                    padx=16, pady=(0, 14))

        box, row = card("FPS")
        cfg = ctk.CTkFrame(box, fg_color=BG, corner_radius=10)
        cfg.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 14))
        for column in range(4):
            cfg.grid_columnconfigure(column, weight=1)
        self.gfx_entries = {}
        for index, (key, label, default) in enumerate((
                ("r_vsync", "Вертикальная синхронизация (0/1)", "0"),
                ("t_limit_fps", "FPS в игре", "60"),
                ("t_locked_fps", "FPS в фоне", "60"),
                ("g_fps", "Показывать FPS (0/1)", "0"))):
            cell = ctk.CTkFrame(cfg, fg_color="transparent")
            cell.grid(row=0, column=index, sticky="ew", padx=6, pady=(14, 8))
            cell.grid_columnconfigure(0, weight=1)
            ctk.CTkLabel(cell, text=label, font=f(10, "bold"),
                         text_color=MUTED, anchor="w").grid(row=0, column=0, sticky="w")
            entry = NumberEntry(cell, integer=True, width=110, height=40,
                                corner_radius=10, fg_color=SURFACE_HI,
                                border_color=BORDER, font=f(13, "bold"))
            entry.insert(0, default)
            entry.grid(row=1, column=0, sticky="ew", pady=(6, 0))
            self.gfx_entries[key] = entry

        fps_actions = ctk.CTkFrame(cfg, fg_color="transparent")
        fps_actions.grid(row=1, column=0, columnspan=4, sticky="ew",
                         padx=6, pady=(10, 16))
        for column in range(4):
            fps_actions.grid_columnconfigure(column, weight=1)
        for index, (label, command, color) in enumerate((
                ("Снять лимит 30 FPS", self._gfx_unlock_fps, ACCENT),
                ("Лучший FPS", lambda: self._gfx_apply_fps("Лучший FPS"), ACCENT_SOFT),
                ("Лучшее качество", lambda: self._gfx_apply_fps("Лучшее качество"),
                 ACCENT_SOFT),
                ("Применить FPS", self._gfx_apply_entries, SURFACE_HI))):
            SoftButton(fps_actions, color=color, text=label, height=44,
                       corner_radius=10, font=f(11, "bold"),
                       command=command).grid(row=0, column=index, sticky="ew", padx=5)

        box, row = card("ТРАФИК И БУФЕР СТРАНИЦ")
        cfg = ctk.CTkFrame(box, fg_color=BG, corner_radius=10)
        cfg.grid(row=row, column=0, sticky="ew", padx=16, pady=(0, 14))
        for column in range(2):
            cfg.grid_columnconfigure(column, weight=1)
        for index, (key, label, default, integer) in enumerate((
                ("g_traffic", "Трафик", "1.0", False),
                ("r_buffer_page_size", "Буфер страниц", "10", True))):
            cell = ctk.CTkFrame(cfg, fg_color="transparent")
            cell.grid(row=0, column=index, sticky="ew", padx=6, pady=(14, 8))
            cell.grid_columnconfigure(0, weight=1)
            ctk.CTkLabel(cell, text=label, font=f(10, "bold"),
                         text_color=MUTED, anchor="w").grid(row=0, column=0, sticky="w")
            entry = NumberEntry(cell, integer=integer, width=110, height=40,
                                corner_radius=10, fg_color=SURFACE_HI,
                                border_color=BORDER, font=f(13, "bold"))
            entry.insert(0, default)
            entry.grid(row=1, column=0, sticky="ew", pady=(6, 0))
            self.gfx_entries[key] = entry
        cfg_actions = ctk.CTkFrame(cfg, fg_color="transparent")
        cfg_actions.grid(row=1, column=0, columnspan=2, sticky="ew",
                         padx=6, pady=(10, 16))
        cfg_actions.grid_columnconfigure(0, weight=1)
        SoftButton(cfg_actions, color=SURFACE_HI, text="Применить конфиг",
                   height=44, corner_radius=10, font=f(11, "bold"),
                   command=self._gfx_apply_config).grid(
            row=0, column=0, sticky="ew", padx=5)

        custom, row = card("СВОИ CVAR")
        self.gfx_custom_card = custom
        ctk.CTkLabel(
            custom, text="Только имена вида uset key. Значение пишется в config.cfg "
                         "с бэкапом; пустое имя игнорируется.",
            font=f(10), text_color=MUTED, wraplength=760, justify="left",
            anchor="w").grid(row=row, column=0, sticky="w", padx=16, pady=(0, 10))
        custom_row = ctk.CTkFrame(custom, fg_color="transparent")
        custom_row.grid(row=row + 1, column=0, sticky="ew", padx=16, pady=(0, 16))
        custom_row.grid_columnconfigure((0, 1), weight=1)
        self.gfx_custom_key = ctk.CTkEntry(
            custom_row, height=38, corner_radius=9, fg_color=SURFACE_HI,
            border_color=BORDER, font=f(11), placeholder_text="r_motion_blur")
        self.gfx_custom_key.grid(row=0, column=0, sticky="ew", padx=(0, 6))
        self.gfx_custom_value = ctk.CTkEntry(
            custom_row, height=38, corner_radius=9, fg_color=SURFACE_HI,
            border_color=BORDER, font=f(11), placeholder_text="0")
        self.gfx_custom_value.grid(row=0, column=1, sticky="ew", padx=(6, 0))
        SoftButton(custom_row, color=ACCENT_SOFT, text="Записать cvar", height=38,
                   corner_radius=9, font=f(10, "bold"),
                   command=self._apply_custom_cvar).grid(
            row=1, column=0, columnspan=2, sticky="ew", pady=(8, 0))
        if not self.pref("graphics_custom", True):
            custom.grid_remove()

        box, row = card("ЧТО ВЛИЯЕТ НА FPS")
        ctk.CTkLabel(
            box, text="VSync и лимит в фоне (t_locked_fps) чаще всего дают "
                      "ровно 30 FPS. Отражения, тени, растительность, "
                      "зеркала и масштаб рендера — самые тяжёлые параметры. "
                      "Трафик и буфер страниц влияют на загрузку и плавность. "
                      "Пресет «Лучший FPS» не трогает качество, только FPS/VSync.",
            font=f(10), text_color=MUTED, wraplength=760, justify="left",
            anchor="w").grid(row=row, column=0, sticky="w", padx=16, pady=(0, 16))

        self._refresh_graphics_fields()

    def _build_settings_view(self):
        self.settings_scroll = ctk.CTkScrollableFrame(
            self.frame_settings, fg_color=SURFACE, corner_radius=14,
            scrollbar_button_color=BORDER, scrollbar_button_hover_color=SURFACE_HI)
        self.settings_scroll.pack(fill="both", expand=True)
        card = ctk.CTkFrame(self.settings_scroll, fg_color="transparent")
        card.pack(fill="x")

        ctk.CTkLabel(card, text="ТЕМА И ВИД", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28, pady=(24, 10))
        theme_row = ctk.CTkFrame(card, fg_color=SURFACE_HI, corner_radius=10)
        theme_row.pack(fill="x", padx=28, pady=(0, 10))
        inner = ctk.CTkFrame(theme_row, fg_color="transparent")
        inner.pack(fill="x", padx=14, pady=12)
        self.combo_theme = ctk.CTkComboBox(
            inner, values=theme_names(), width=210, height=30, font=f(10),
            command=lambda value: self._apply_theme(name=value))
        self.combo_theme.set(self.theme_name)
        self.combo_theme.pack(side="left", padx=(0, 10))
        self.combo_theme_mode = ctk.CTkComboBox(
            inner, values=["System", "Dark", "Light"], width=110, height=30,
            font=f(10), command=lambda value: self._apply_theme(mode=value))
        self.combo_theme_mode.set(self.theme_mode)
        self.combo_theme_mode.pack(side="left", padx=(0, 10))
        SoftButton(inner, color=SURFACE, text="Сбросить цвета", height=30,
                   corner_radius=8, font=f(9),
                   command=self._reset_custom_colors).pack(side="left")

        swatches = ctk.CTkFrame(theme_row, fg_color="transparent")
        swatches.pack(fill="x", padx=14, pady=(0, 12))
        self.theme_swatches: dict[str, ctk.CTkLabel] = {}
        titles = {"ACCENT": "Акцент", "BG": "Фон", "SIDE": "Боковая",
                  "SURFACE": "Панели", "SURFACE_HI": "Панели+",
                  "BORDER": "Граница", "TEXT": "Текст", "MUTED": "Второстепенный",
                  "FAINT": "Тихий", "ACCENT_SOFT": "Акцент+",
                  "SUCCESS": "ОК", "WARN": "Внимание", "DANGER": "Ошибка",
                  "CYAN": "Голубой"}
        for index, key in enumerate(PALETTE_KEYS):
            label = ctk.CTkLabel(
                swatches, text=f" {titles.get(key, key)} ", font=f(8, "bold"),
                corner_radius=6, fg_color=self._palette[key],
                text_color=self._palette["BG"] if key == "TEXT" else self._palette["TEXT"])
            label.bind("<Button-1>", lambda _e, k=key: self._set_custom_color(k))
            label.grid(row=index // 7, column=index % 7, padx=(0, 6), pady=(0, 6))
            self.theme_swatches[key] = label
        ctk.CTkLabel(card, text="Нажмите на цвет, чтобы подобрать свой.",
                     font=f(9), text_color=FAINT, anchor="w").pack(
            anchor="w", padx=28, pady=(0, 14))

        ctk.CTkLabel(card, text="ПУТИ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28, pady=(8, 10))
        self.lbl_docs_title = ctk.CTkLabel(
            card, text="Документы Euro Truck Simulator 2", font=f(11),
            text_color=MUTED, anchor="w")
        self.lbl_docs_title.pack(anchor="w", padx=28)
        row1 = ctk.CTkFrame(card, fg_color="transparent")
        row1.pack(fill="x", padx=28, pady=(8, 16))
        self.entry_docs = ctk.CTkEntry(row1, height=32, corner_radius=8,
                                       fg_color=BG, border_color=BORDER, font=f(11),
                                       placeholder_text="C:/Users/.../Documents/Euro Truck Simulator 2")
        self.entry_docs.pack(side="left", fill="x", expand=True, padx=(0, 8))
        SoftButton(row1, color=SURFACE_HI, text="Обзор", width=80, height=32,
                   corner_radius=8, font=f(10), command=self._browse_docs).pack(side="right")
        ctk.CTkLabel(card, text="Мастерская Steam (227300)", font=f(11),
                     text_color=MUTED, anchor="w").pack(anchor="w", padx=28)
        row2 = ctk.CTkFrame(card, fg_color="transparent")
        row2.pack(fill="x", padx=28, pady=(8, 16))
        self.entry_steam = ctk.CTkEntry(row2, height=32, corner_radius=8,
                                        fg_color=BG, border_color=BORDER, font=f(11),
                                        placeholder_text=".../steamapps/workshop/content/227300")
        self.entry_steam.pack(side="left", fill="x", expand=True, padx=(0, 8))
        SoftButton(row2, color=SURFACE_HI, text="Обзор", width=80, height=32,
                   corner_radius=8, font=f(10), command=self._browse_steam).pack(side="right")

        SoftButton(card, color=ACCENT, text="Применить пути", height=34,
                   corner_radius=9, font=f(11), command=self._apply_paths).pack(
            anchor="w", padx=28, pady=(4, 20))

        ctk.CTkFrame(card, fg_color=BORDER, height=1).pack(fill="x", padx=28, pady=(0, 18))
        ctk.CTkLabel(card, text="ЗАПУСК ИГРЫ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28)
        ctk.CTkLabel(card, text="Аргументы запуска (например: -windowed -nointro)",
                     font=f(10), text_color=MUTED, anchor="w").pack(anchor="w", padx=28, pady=(6, 4))
        self.entry_args = ctk.CTkEntry(card, height=30, corner_radius=8,
                                       fg_color=BG, border_color=BORDER, font=f(11),
                                       placeholder_text="-windowed")
        self.entry_args.pack(fill="x", padx=28)
        if self.launch_args:
            self.entry_args.insert(0, self.launch_args)
        self.entry_args.bind("<KeyRelease>",
                             lambda _e: setattr(self, "launch_args",
                                                self.entry_args.get().strip()))

        ctk.CTkFrame(card, fg_color=BORDER, height=1).pack(fill="x", padx=28, pady=(18, 18))
        ctk.CTkLabel(card, text="БЫСТРЫЕ ДЕЙСТВИЯ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28)
        quick = ctk.CTkFrame(card, fg_color="transparent")
        quick.pack(fill="x", padx=28, pady=(10, 6))
        actions = []
        if self.pref("quick_folders", True):
            actions = [("Папка модов", self._open_mods),
                       ("Сохранения", self._open_saves),
                       ("game.log", self._open_log),
                       ("Правила модов", self._open_rules)]
        for text, cmd in actions:
            SoftButton(quick, color=SURFACE_HI, text=text, height=30,
                       corner_radius=8, font=f(9), command=cmd).pack(
                side="left", padx=(0, 8))

        ctk.CTkFrame(card, fg_color=BORDER, height=1).pack(fill="x", padx=28, pady=(18, 18))
        ctk.CTkLabel(card, text="ПРОИЗВОДИТЕЛЬНОСТЬ", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28)
        self.switch_animations = ctk.CTkSwitch(
            card, text="Плавные анимации", font=f(11),
            command=self._toggle_animations)
        self.switch_animations.pack(anchor="w", padx=28, pady=(8, 2))
        if self.animations_enabled:
            self.switch_animations.select()
        else:
            self.switch_animations.deselect()
        ctk.CTkLabel(card, text="Если интерфейс тормозит — выключите анимации: "
                                "кнопки и переходы станут мгновенными.",
                     font=f(9), text_color=FAINT, wraplength=620, anchor="w"
                     ).pack(anchor="w", padx=28, pady=(0, 12))

        diag = ctk.CTkFrame(card, fg_color=BG, corner_radius=10)
        diag.pack(fill="x", padx=28, pady=(12, 0))
        diagrow = ctk.CTkFrame(diag, fg_color="transparent")
        diagrow.pack(fill="x", padx=14, pady=(10, 4))
        ctk.CTkLabel(diagrow, text="ДИАГНОСТИКА", font=f(9), text_color=FAINT).pack(side="left")
        if self.pref("copy_diagnostics", True):
            SoftButton(diagrow, color=SURFACE_HI, text="Копировать диагностику",
                       height=28, corner_radius=7, font=f(9),
                       command=self._t_copy_diagnostics).pack(side="right", padx=(0, 6))
        SoftButton(diagrow, color=ACCENT, text="Проверить лог", height=28,
                   corner_radius=7, font=f(9), command=self._check_log).pack(side="right")
        self.lbl_log_result = ctk.CTkLabel(diag, text="Лог ещё не проверялся",
                                           font=f(10), text_color=FAINT, anchor="w")
        self.lbl_log_result.pack(anchor="w", padx=14, pady=(0, 10))

        self._build_preferences_ui(card)
        self._build_service_ui(card)

    def _build_preferences_ui(self, card):
        """Generate every preference control from validated metadata."""
        self.pref_widgets: dict[str, object] = {}
        head = ctk.CTkFrame(card, fg_color=BORDER, height=1)
        head.pack(fill="x", padx=28, pady=(18, 12))
        ctk.CTkLabel(card, text="НАСТРОЙКИ ИНТЕРФЕЙСА", font=f(9),
                     text_color=FAINT, anchor="w").pack(anchor="w", padx=28,
                                                       pady=(0, 8))
        search = ctk.CTkEntry(card, height=30, corner_radius=8, fg_color=BG,
                              border_color=BORDER, font=f(10),
                              placeholder_text="Поиск настройки...")
        search.pack(fill="x", padx=28, pady=(0, 10))
        search.bind("<KeyRelease>",
                    lambda _e: self._filter_preferences(search.get().strip()))
        self.pref_search = search
        self.pref_rows: dict[str, tuple] = {}

        for title, entries in GROUPS:
            section = ctk.CTkFrame(card, fg_color=SURFACE_HI, corner_radius=10)
            section.pack(fill="x", padx=28, pady=(0, 10))
            ctk.CTkLabel(section, text=title, font=f(9, "bold"),
                         text_color=MUTED, anchor="w").pack(anchor="w",
                                                            padx=14, pady=(10, 4))
            grid = ctk.CTkFrame(section, fg_color="transparent")
            grid.pack(fill="x", padx=8, pady=(0, 10))
            grid.grid_columnconfigure((0, 1), weight=1)
            for index, (key, label, kind, extra) in enumerate(entries):
                cell = ctk.CTkFrame(grid, fg_color="transparent")
                cell.grid(row=index // 2, column=index % 2, sticky="ew",
                          padx=6, pady=3)
                cell.grid_columnconfigure(1, weight=1)
                ctk.CTkLabel(cell, text=label, font=f(9), text_color=MUTED,
                             anchor="w").grid(row=0, column=0, columnspan=2,
                                              sticky="w")
                if kind == "switch":
                    widget = ctk.CTkSwitch(cell, text="", font=f(9),
                                           command=lambda k=key: self._set_pref(
                                               k, bool(self.pref_widgets[k].get())))
                    widget.grid(row=1, column=0, sticky="w")
                    if self.prefs[key]:
                        widget.select()
                    else:
                        widget.deselect()
                elif kind in ("int", "float"):
                    widget = ctk.CTkEntry(cell, width=96, height=26,
                                          corner_radius=6, fg_color=BG,
                                          border_color=BORDER, font=f(10))
                    widget.insert(0, str(self.prefs[key]))
                    widget.grid(row=1, column=0, sticky="w")
                    widget.bind(
                        "<FocusOut>",
                        lambda _e, k=key, w=widget: self._commit_numeric_pref(k, w))
                    widget.bind(
                        "<Return>",
                        lambda _e, k=key, w=widget: self._commit_numeric_pref(k, w))
                else:
                    widget = ctk.CTkComboBox(
                        cell, values=CHOICES[key], width=130, height=26,
                        font=f(10),
                        command=lambda value, k=key: self._set_pref(k, value))
                    widget.set(str(self.prefs[key]))
                    widget.grid(row=1, column=0, sticky="w")
                self.pref_widgets[key] = widget
                self.pref_rows[key] = (section, cell, f"{label} {key}".casefold())
                self._attach_tooltip(widget, label)

    def _commit_numeric_pref(self, key: str, widget):
        raw = widget.get().strip()
        try:
            value = float(raw) if isinstance(DEFAULTS[key], float) else int(raw)
        except Exception:
            widget.delete(0, "end")
            widget.insert(0, str(self.prefs[key]))
            return
        self._set_pref(key, value)

    def _filter_preferences(self, query: str):
        needle = query.casefold()
        for key, (section, cell, haystack) in self.pref_rows.items():
            try:
                matches = not needle or needle in haystack
                if matches:
                    cell.grid()
                    section.pack(fill="x", padx=28, pady=(0, 10))
                else:
                    cell.grid_remove()
                    if not any(info[0] is section and info[2] and needle in info[2]
                               for info in self.pref_rows.values()):
                        section.pack_forget()
            except Exception:
                continue

    def _build_service_ui(self, card):
        """Read-only helpers and export/import actions; all safely guarded."""
        head = ctk.CTkFrame(card, fg_color=BORDER, height=1)
        head.pack(fill="x", padx=28, pady=(18, 12))
        ctk.CTkLabel(card, text="СЕРВИС", font=f(9), text_color=FAINT,
                     anchor="w").pack(anchor="w", padx=28, pady=(0, 8))
        box = ctk.CTkFrame(card, fg_color=SURFACE_HI, corner_radius=10)
        box.pack(fill="x", padx=28, pady=(0, 16))
        actions = [
            ("Экспорт настроек", self._export_settings),
            ("Импорт настроек", self._import_settings),
            ("Сбросить настройки", self._reset_preferences),
            ("Экспорт темы", self._export_theme),
            ("Импорт темы", self._import_theme),
            ("Очистить недавние", self._clear_recent_saves),
        ]
        if self.pref("quick_folders", True):
            actions.append(("Папка логов", self._open_logs_folder))
        if self.pref("crash_log_button", True):
            actions.append(("game.crash.txt", self._open_crash_log))
        if self.pref("profile_backup", True):
            actions.append(("Архив профиля", self._backup_profile_zip))
        if self.pref("overlay_custom_cities", False):
            actions.append(("Свои города", self._edit_custom_cities))
        if self.pref("backup_browser", True):
            actions.append(("Бэкапы", self._open_backups_folder))
        actions.append(("Очистить кэш", self._clear_caches))
        row = None
        for index, (text, command) in enumerate(actions):
            if index % 5 == 0:
                row = ctk.CTkFrame(box, fg_color="transparent")
                row.pack(fill="x", padx=10, pady=(10 if index == 0 else 2, 2))
            SoftButton(row, color=SURFACE, text=text, height=28,
                       corner_radius=7, font=f(9),
                       command=command).pack(side="left", padx=(0, 6), expand=True)

    # ─── Themes ───────────────────────────────────────────────────────────────

    def _apply_theme(self, name: str | None = None,
                     custom: dict | None = None,
                     mode: str | None = None, announce: bool = True):
        """Apply a palette live, without rebuilding views or losing state."""
        old = dict(getattr(self, "_palette", normalize_palette(DEFAULT_THEME)))
        self.theme_name = name or self.theme_name
        if custom is not None:
            self.theme_custom = dict(custom)
        if mode is not None:
            self.theme_mode = mode
        new = normalize_palette(self.theme_name, self.theme_custom)
        mapping = color_mapping(old, new)

        # Set constants first: any widget rebuilt afterwards already uses the
        # new palette, while recolor_widgets updates the ones already alive.
        set_global_palette(new)
        self._palette = new
        self.configure(fg_color=BG)
        apply_appearance(self.theme_mode)
        recolor_widgets(self, mapping)
        self._refresh_theme_extras(mapping)
        self._refresh_theme_ui()
        self._persist_settings()
        if announce:
            self.toast("Тема", f"{self.theme_name} · {self.theme_mode}", "success")

    def _refresh_theme_extras(self, mapping: dict[str, str]):
        """Canvas items and generated images are not normal widget options."""
        try:
            if getattr(self, "glow_a", None) is not None:
                self.glow_a.configure(image=glow_image(self._palette["ACCENT"], 520, 58))
                self.glow_b.configure(image=glow_image(self._palette["CYAN"], 420, 30))
        except Exception:
            pass
        try:
            for widget in self._walk_widgets(self):
                if not isinstance(widget, tk.Canvas):
                    continue
                for item in widget.find_all():
                    for option in ("fill", "outline", "activefill"):
                        try:
                            value = widget.itemcget(item, option)
                        except Exception:
                            continue
                        if not value or value == "":
                            continue
                        updated = remap_color(value, mapping)
                        if updated != value:
                            try:
                                widget.itemconfigure(item, **{option: updated})
                            except Exception:
                                pass
        except Exception:
            pass
        try:
            self.route_overlay.set_palette(self._palette)
        except Exception:
            pass
        self._update_status_badge()
        # Dynamic colors made with mix() cannot be mapped; rerender only the
        # lists that actually use them, and only when they are on screen.
        if getattr(self, "current_tab", "") == "mods":
            self.after(60, self._render_mod_list)
        if getattr(self, "current_tab", "") == "buyshop":
            self.after(60, lambda: self._refresh_buyshop_cards(force=True))
        if getattr(self, "current_tab", "") == "plugins":
            self.after(60, self._render_plugins)
        if getattr(self, "current_tab", "") == "trailers":
            self.after(60, self._render_trailers)

    def _refresh_theme_ui(self):
        combo = getattr(self, "combo_theme", None)
        if combo is not None and combo.winfo_exists():
            combo.set(self.theme_name)
        mode = getattr(self, "combo_theme_mode", None)
        if mode is not None and mode.winfo_exists():
            mode.set(self.theme_mode)
        for key, label in getattr(self, "theme_swatches", {}).items():
            try:
                label.configure(fg_color=self._palette[key],
                                text_color=(self._palette["BG"] if key == "TEXT"
                                            else self._palette["TEXT"]))
            except Exception:
                pass

    @staticmethod
    def _walk_widgets(widget):
        try:
            yield widget
            for child in widget.winfo_children():
                yield from ETS2ManagerApp._walk_widgets(child)
        except Exception:
            return

    def _set_custom_color(self, key: str):
        initial = self._palette.get(key, "#FFFFFF")
        chosen = color_chooser(initial)
        if not chosen:
            return
        custom = dict(self.theme_custom)
        custom[key] = chosen
        self._apply_theme(custom=custom)

    def _reset_custom_colors(self):
        self._apply_theme(custom={}, mode=self.theme_mode)

    def _toggle_animations(self):
        self.animations_enabled = bool(self.switch_animations.get())
        set_animations_enabled(self.animations_enabled)
        self._persist_settings()
        self.toast("Анимации",
                   "Включены" if self.animations_enabled else "Выключены — интерфейс мгновенный",
                   "info")

    def _open_mods(self):
        if self.mod_mgr.ets2_docs_path:
            self.mod_mgr.open_folder(self.mod_mgr.ets2_docs_path / "mod")
        else:
            self.toast("Путь не найден", "Укажите папку документов", "warn")

    def _open_saves(self):
        if self.mod_mgr.profile_path:
            self.mod_mgr.open_folder(self.mod_mgr.profile_path / "save")
        else:
            self.toast("Профиль не выбран", "Выберите профиль", "warn")

    def _open_log(self):
        log = self.mod_mgr.log_path()
        if log:
            self.mod_mgr.open_folder(log)
        else:
            self.toast("game.log не найден", "Запустите игру хотя бы раз", "warn")

    def _open_rules(self):
        path = ModManager.ensure_external_rules()
        if path.exists():
            try:
                os.startfile(str(path))
            except Exception as e:
                self.toast("Не удалось открыть", str(e), "warn")
        else:
            self.toast("Файл не найден", "mod_rules.json рядом с main.py", "warn")

    def _export_settings(self):
        path = filedialog.asksaveasfilename(
            title="Экспорт настроек", defaultextension=".json",
            filetypes=[("JSON", "*.json")], initialfile="ets2_toolset_settings.json")
        if not path:
            return
        try:
            Path(path).write_text(
                json.dumps(self.app_settings, ensure_ascii=False, indent=2),
                encoding="utf-8")
            self.toast("Настройки экспортированы", path, "success")
        except Exception as e:
            self.toast("Ошибка экспорта", str(e), "error")

    def _import_settings(self):
        path = filedialog.askopenfilename(
            title="Импорт настроек", filetypes=[("JSON", "*.json")])
        if not path:
            return
        try:
            data = json.loads(Path(path).read_text(encoding="utf-8-sig"))
            if not isinstance(data, dict):
                raise ValueError("Ожидался JSON-объект")
            # Only UI preferences/themes are imported; game paths stay local.
            self.prefs = normalize_preferences(data.get("prefs", {}))
            name = data.get("theme_name", self.theme_name)
            custom = data.get("theme_custom", self.theme_custom)
            mode = data.get("theme_mode", self.theme_mode)
            self._apply_theme(name=name if name in THEMES else self.theme_name,
                              custom=custom, mode=mode, announce=False)
            self._apply_preferences()
            self.toast("Настройки импортированы", "Пути игры не изменены", "success")
        except Exception as e:
            self.toast("Ошибка импорта", str(e), "error")

    def _reset_preferences(self):
        if not messagebox.askyesno("Сброс", "Вернуть настройки интерфейса к значениям по умолчанию?",
                                   parent=self):
            return
        self.prefs = normalize_preferences({})
        self._apply_preferences()
        self._persist_settings()
        self.toast("Настройки сброшены", "Пути и тема сохранены", "success")

    def _export_theme(self):
        path = filedialog.asksaveasfilename(
            title="Экспорт темы", defaultextension=".json",
            filetypes=[("JSON", "*.json")], initialfile="ets2_toolset_theme.json")
        if not path:
            return
        try:
            payload = {"theme_name": self.theme_name,
                       "theme_custom": dict(self.theme_custom),
                       "theme_mode": self.theme_mode,
                       "palette": dict(self._palette)}
            Path(path).write_text(
                json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
            self.toast("Тема экспортирована", path, "success")
        except Exception as e:
            self.toast("Ошибка экспорта", str(e), "error")

    def _import_theme(self):
        path = filedialog.askopenfilename(
            title="Импорт темы", filetypes=[("JSON", "*.json")])
        if not path:
            return
        try:
            data = json.loads(Path(path).read_text(encoding="utf-8-sig"))
            if not isinstance(data, dict):
                raise ValueError("Ожидался JSON-объект")
            custom = data.get("theme_custom", data.get("palette", {}))
            self._apply_theme(name=data.get("theme_name", self.theme_name),
                              custom=custom,
                              mode=data.get("theme_mode", self.theme_mode))
        except Exception as e:
            self.toast("Ошибка импорта темы", str(e), "error")

    def _clear_recent_saves(self):
        if not messagebox.askyesno("Очистка", "Удалить список недавних сохранений? "
                                              "Сами файлы не трогаются.", parent=self):
            return
        self.app_settings["recent_saves"] = []
        self.refresh_recent_saves()
        self._persist_settings()
        self.toast("Список очищен", "Файлы сохранений на месте", "success")

    def _open_logs_folder(self):
        docs = self.mod_mgr.ets2_docs_path
        if docs and docs.exists():
            self.mod_mgr.open_folder(docs)
        else:
            self.toast("Папка не найдена", "Укажите папку игры", "warn")

    def _open_crash_log(self):
        docs = self.mod_mgr.ets2_docs_path
        crash = Path(docs) / "game.crash.txt" if docs else None
        if crash is not None and crash.exists():
            self.mod_mgr.open_folder(crash)
        else:
            self.toast("game.crash.txt не найден", "Краша не было — это хорошо", "info")

    def _backup_profile_zip(self):
        source = self.mod_mgr.profile_path
        if not source or not Path(source).is_dir():
            self.toast("Профиль не выбран", "Выберите профиль", "warn")
            return
        target_dir = Path.home() / "Documents" / ".ets2_toolset" / "backups"
        try:
            target_dir.mkdir(parents=True, exist_ok=True)
            stamp = time.strftime("%Y%m%d-%H%M%S")
            archive = shutil.make_archive(
                str(target_dir / f"profile_{self.game}_{stamp}"), "zip", str(source))
            self.toast("Архив создан", archive, "success")
        except Exception as e:
            self.toast("Ошибка архива", str(e), "error")

    def _open_backups_folder(self):
        folder = Path.home() / "Documents" / ".ets2_toolset" / "backups"
        try:
            folder.mkdir(parents=True, exist_ok=True)
            os.startfile(str(folder))
        except Exception as e:
            self.toast("Папка бэкапов", str(e), "warn")

    def _edit_custom_cities(self):
        path = self._custom_cities_file()
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists():
                path.write_text(json.dumps(["Москва", "Казань", "Сочи"],
                                           ensure_ascii=False, indent=2),
                                encoding="utf-8")
            os.startfile(str(path))
            self.toast("Файл городов", "Измените список и включите настройку", "info")
        except Exception as e:
            self.toast("Ошибка", str(e), "error")

    def _clear_caches(self):
        for owner in (self.save_mgr, self._clone_save_manager()):
            try:
                owner._parsed = None
                owner._vehicles_content = None
                owner._vehicles_cache = None
                owner._map_reference_cache = {}
            except Exception:
                continue
        self._map_details_cache = {}
        self.toast("Кэш очищен", "Данные будут перечитаны заново", "success")

    def _browse_docs(self):
        folder = filedialog.askdirectory(title="Папка Euro Truck Simulator 2")
        if folder:
            self.entry_docs.delete(0, "end")
            self.entry_docs.insert(0, folder)

    def _browse_steam(self):
        folder = filedialog.askdirectory(title="Папка Steam Workshop 227300")
        if folder:
            self.entry_steam.delete(0, "end")
            self.entry_steam.insert(0, folder)

    def _apply_paths(self):
        docs = self.entry_docs.get().strip()
        steam = self.entry_steam.get().strip()
        if docs:
            self.mod_mgr.set_docs_path(docs)
            self.save_mgr.ets2_docs_path = Path(docs)
        if steam:
            self.mod_mgr.set_steam_path(steam)
        self._sync_plugin_dir()
        self.launch_args = self.entry_args.get().strip()
        self.app_settings["launch_args"] = self.launch_args
        self._persist_settings()
        self._update_game_labels()
        self._load_game_snapshot("Обновляю пути")
        self.toast("Пути обновлены", "Профили и моды перезагружаются...", "info")

    # ─── Backend integration ──────────────────────────────────────────────────

    def _initial_load(self):
        docs = self.mod_mgr.ets2_docs_path
        if docs:
            self.lbl_status.configure(text=f"Найдено\n{docs.name}", text_color=SUCCESS)
            self.entry_docs.insert(0, str(docs))
        else:
            self.lbl_status.configure(text="Путь не найден — укажите в настройках",
                                      text_color=WARN)
        if self.mod_mgr.steam_workshop_path:
            self.entry_steam.insert(0, str(self.mod_mgr.steam_workshop_path))
        self._sync_plugin_dir()
        self._update_game_labels()
        self._load_game_snapshot("Загружаю данные")

    def refresh_profiles(self):
        profiles = self.mod_mgr.get_profiles()
        if profiles:
            self.combo_profiles.configure(values=profiles)
            self.combo_profiles.set(profiles[0])
            self.mod_mgr.set_profile(profiles[0])
        repair_profiles = self.save_mgr.get_profiles()
        # Include the folder id: two profiles can share a display name, and
        # picking the wrong one used to silently load another profile's trucks.
        labels = [f"{name} · {pid[:8]}" for pid, name in repair_profiles]
        self._repair_profiles_map = {
            label: folder_id
            for label, (folder_id, _name) in zip(labels, repair_profiles)
        }
        if labels:
            self.combo_repair_profile.configure(values=labels)
            self.combo_repair_profile.set(labels[0])
            self._update_saves_list(self._repair_profiles_map[labels[0]])
        else:
            self.combo_repair_profile.configure(values=["Нет профилей"])
            self.combo_saves.configure(values=["Нет сохранений"])
            self.combo_saves.set("Нет сохранений")
            self._clear_save_state("Нет профилей для этой игры")


def main():
    multiprocessing.freeze_support()
    app = ETS2ManagerApp()
    app.mainloop()


if __name__ == "__main__":
    main()
