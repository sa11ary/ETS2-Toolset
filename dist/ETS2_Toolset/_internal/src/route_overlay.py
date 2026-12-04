"""Hotkey overlay with random routes and 'from → to' planner."""

import ctypes
import queue
import random
import threading
import time
import tkinter as tk

import customtkinter as ctk

BG = "#0B0B0F"
SURFACE = "#141419"
TEXT = "#F4F4F7"
MUTED = "#8A8A99"
ACCENT = "#7C6CF6"
SUCCESS = "#2DD4A0"

ETS2_CITIES = [
    "Berlin", "Paris", "London", "Madrid", "Rome", "Prague", "Vienna",
    "Amsterdam", "Brussels", "Warsaw", "Budapest", "Milan", "Munich",
    "Hamburg", "Lyon", "Barcelona", "Zurich", "Copenhagen", "Stockholm",
    "Oslo", "Helsinki", "Istanbul", "Bucharest", "Sofia", "Athens",
    "Lisbon", "Dublin", "Edinburgh", "Krakow", "Gdansk", "Bremen",
    "Nuremberg", "Florence", "Venice", "Marseille", "Toulouse", "Lille",
]
ATS_CITIES = [
    "Los Angeles", "San Francisco", "Las Vegas", "Phoenix", "Denver",
    "Dallas", "Houston", "Chicago", "Detroit", "New York", "Boston",
    "Seattle", "Portland", "Salt Lake City", "Albuquerque", "El Paso",
    "Kansas City", "St. Louis", "Memphis", "Atlanta", "Miami", "Orlando",
    "Charlotte", "Nashville", "Louisville", "Columbus", "Pittsburgh",
    "Minneapolis", "Cheyenne", "Billings", "Boise", "Sacramento",
]

PRESETS = ["ctrl+f1", "ctrl+f2", "alt+r", "ctrl+shift+r", "ctrl+alt+r"]
VK = {**{"f" + str(i): 0x6F + i for i in range(1, 13)},
      **{chr(c): 0x41 + c - 65 for c in range(65, 91)}}
MODS = {"ctrl": 0x11, "shift": 0x10, "alt": 0x12}


def _font(size, weight="normal"):
    return ctk.CTkFont(family="Segoe UI", size=size, weight=weight)


class RouteOverlay(ctk.CTkToplevel):
    """Always-available compact route helper, toggled by a global hotkey."""

    def __init__(self, master, game: str = "ets2"):
        super().__init__(master)
        self.title("Маршруты")
        self.geometry("540x380+60+60")
        self.attributes("-topmost", True)
        self.withdraw()
        self.configure(fg_color=BG)

        self.game = game
        self.hotkey = PRESETS[0]
        self._pressed = False
        self._alive = True
        self._events: queue.Queue[str] = queue.Queue()
        self._cities = ATS_CITIES if game == "ats" else ETS2_CITIES

        tabs = ctk.CTkTabview(self, corner_radius=12)
        tabs.pack(fill="both", expand=True, padx=14, pady=(14, 6))
        tabs.add("Рандом")
        tabs.add("Откуда → Куда")
        self.tabs = tabs

        # Random route tab
        rnd = tabs.tab("Рандом")
        self.lbl_route = ctk.CTkLabel(rnd, text="— → —", font=_font(22, "bold"),
                                      text_color=TEXT, wraplength=470)
        self.lbl_route.pack(pady=(34, 6))
        self.lbl_hint = ctk.CTkLabel(rnd, text="", font=_font(11), text_color=MUTED)
        self.lbl_hint.pack()
        self._history: list[str] = []
        self._history_enabled = True
        self.lbl_history = ctk.CTkLabel(rnd, text="", font=_font(9),
                                        text_color=MUTED, wraplength=470)
        self.lbl_history.pack()
        ctk.CTkButton(rnd, text="Новый маршрут", height=38, corner_radius=9,
                      fg_color=ACCENT, font=_font(12, "bold"),
                      command=self.random_route).pack(fill="x", padx=20, pady=(20, 10))
        settings = ctk.CTkFrame(rnd, fg_color="#141419", corner_radius=10)
        settings.pack(fill="x", padx=20, pady=(4, 16))
        ctk.CTkLabel(settings, text="НАСТРОЙКИ РАНДОМА", font=_font(9),
                     text_color="#5C5C69").pack(anchor="w", padx=14, pady=(10, 4))
        self.var_big = ctk.BooleanVar(value=True)
        self.var_unique = ctk.BooleanVar(value=True)
        ctk.CTkCheckBox(settings, text="Только крупные города", variable=self.var_big,
                        font=_font(10)).pack(anchor="w", padx=14, pady=2)
        ctk.CTkCheckBox(settings, text="Без повторов в одном маршруте",
                        variable=self.var_unique, font=_font(10)).pack(anchor="w", padx=14, pady=2)
        self.combo_legs = ctk.CTkComboBox(settings, values=["2 города", "3 города", "4 города"],
                                          width=130, height=26, font=_font(10))
        self.combo_legs.set("2 города")
        self.combo_legs.pack(anchor="w", padx=14, pady=(6, 12))

        # From -> To tab
        ff = tabs.tab("Откуда → Куда")
        ctk.CTkLabel(ff, text="Откуда", font=_font(11), text_color=MUTED).pack(
            anchor="w", padx=20, pady=(28, 4))
        self.combo_from = ctk.CTkComboBox(ff, values=self._cities, width=460,
                                          font=_font(12))
        self.combo_from.set(self._cities[0])
        self.combo_from.pack(padx=20)
        ctk.CTkLabel(ff, text="Куда", font=_font(11), text_color=MUTED).pack(
            anchor="w", padx=20, pady=(14, 4))
        self.combo_to = ctk.CTkComboBox(ff, values=self._cities, width=460,
                                        font=_font(12))
        self.combo_to.set(self._cities[1])
        self.combo_to.pack(padx=20)
        self.lbl_manual = ctk.CTkLabel(ff, text="", font=_font(13, "bold"),
                                       text_color=SUCCESS)
        self.lbl_manual.pack(pady=(16, 4))
        ctk.CTkButton(ff, text="Показать маршрут", height=36, corner_radius=9,
                      fg_color=SUCCESS, font=_font(11, "bold"),
                      command=self.manual_route).pack(fill="x", padx=20, pady=(8, 16))

        # Hotkey setting in the bottom corner
        foot = ctk.CTkFrame(self, fg_color="transparent")
        foot.pack(fill="x", padx=14, pady=(0, 12))
        ctk.CTkLabel(foot, text="ГОРЯЧАЯ КЛАВИША", font=_font(9),
                     text_color="#5C5C69").pack(side="left", padx=(6, 8))
        self.combo_hotkey = ctk.CTkComboBox(
            foot, values=PRESETS, width=130, height=26, font=_font(10),
            command=self._set_hotkey)
        self.combo_hotkey.set(self.hotkey)
        self.combo_hotkey.pack(side="right", padx=6)
        self.combo_game = ctk.CTkComboBox(foot, values=["ETS2", "ATS"], width=70,
                                          height=26, font=_font(10),
                                          command=self._set_game)
        self.combo_game.set("ATS" if game == "ats" else "ETS2")
        self.combo_game.pack(side="right", padx=6)
        ctk.CTkButton(foot, text="Закрыть", width=80, height=26, corner_radius=7,
                      fg_color="#27272a", font=_font(10),
                      command=self._exit_requested).pack(side="right", padx=6)

        self.protocol("WM_DELETE_WINDOW", self._exit_requested)
        self._thread = threading.Thread(target=self._hotkey_loop, daemon=True)
        self._thread.start()
        self.after(50, self._drain_events)

    def set_history_enabled(self, enabled: bool):
        """Opt-in route history: keeps the last five routes in memory only."""
        self._history_enabled = bool(enabled)
        if not self._history_enabled:
            self._history.clear()
            try:
                self.lbl_history.configure(text="")
            except Exception:
                pass

    def _remember_route(self, route: str):
        if not self._history_enabled or not route:
            return
        self._history.insert(0, route)
        del self._history[5:]
        try:
            self.lbl_history.configure(text="Недавние: " + " · ".join(self._history))
        except Exception:
            pass

    def set_palette(self, palette: dict[str, str]):
        """Recolor the overlay live when the main app switches theme."""
        if not isinstance(palette, dict):
            return
        try:
            self.configure(fg_color=palette.get("BG", BG))
            self.lbl_route.configure(text_color=palette.get("TEXT", TEXT))
            self.lbl_hint.configure(text_color=palette.get("MUTED", MUTED))
            self.lbl_history.configure(text_color=palette.get("FAINT", MUTED))
            self.lbl_manual.configure(text_color=palette.get("SUCCESS", SUCCESS))
            for widget in self.winfo_children():
                if isinstance(widget, ctk.CTkButton):
                    color = palette.get("ACCENT", ACCENT)
                    if widget.cget("fg_color") in (ACCENT, SUCCESS):
                        color = palette.get("SUCCESS", SUCCESS) \
                            if widget.cget("fg_color") == SUCCESS else color
                    widget.configure(fg_color=color)
        except Exception:
            pass

    def set_cities(self, cities: list[str]):
        """Use a user-provided city list when it has at least two entries."""
        if not isinstance(cities, list):
            return
        cleaned = [str(c).strip() for c in cities
                   if isinstance(c, str) and c.strip()]
        if len(cleaned) < 2:
            return
        self._custom_cities = True
        self._cities = cleaned
        for combo in (self.combo_from, self.combo_to):
            combo.configure(values=self._cities)

    def set_game(self, game: str):
        self.game = game
        if not getattr(self, "_custom_cities", False):
            self._cities = ATS_CITIES if game == "ats" else ETS2_CITIES
        for combo in (self.combo_from, self.combo_to):
            combo.configure(values=self._cities)
            combo.set(self._cities[0])

    def _set_game(self, value):
        self.set_game("ats" if value.upper() == "ATS" else "ets2")

    def _exit_requested(self):
        if getattr(self.master, "_standalone", False):
            self.shutdown()
            self.master.destroy()
        else:
            self.withdraw()

    def _set_hotkey(self, value):
        self.hotkey = value.strip().lower()

    def _hotkey_loop(self):
        while self._alive:
            try:
                parts = self.hotkey.split("+")
                mods = [MODS[p] for p in parts[:-1] if p in MODS]
                key = VK.get(parts[-1])
                if key is not None:
                    codes = mods + [key]
                    down = all(ctypes.windll.user32.GetAsyncKeyState(c) & 0x8000
                               for c in codes)
                    if down and not self._pressed:
                        self._pressed = True
                        self._events.put("toggle")
                    elif not down:
                        self._pressed = False
            except Exception:
                pass
            time.sleep(0.05)

    def _drain_events(self):
        """Run queued hotkey actions on the Tk thread, never from the poller."""
        try:
            while True:
                event = self._events.get_nowait()
                if event == "toggle":
                    self.toggle()
        except queue.Empty:
            pass
        if self._alive:
            self.after(50, self._drain_events)

    def toggle(self):
        if self.winfo_viewable():
            self.withdraw()
        else:
            self.deiconify()
            self.lift()
            self.attributes("-topmost", True)

    def random_route(self):
        pool = self._cities[:12] if self.var_big.get() else self._cities
        count = int(self.combo_legs.get().split()[0])
        if self.var_unique.get():
            picks = random.sample(pool, min(count, len(pool)))
        else:
            picks = [random.choice(pool) for _ in range(count)]
        route = " → ".join(picks)
        self.lbl_route.configure(text=route)
        self.lbl_hint.configure(text=f"{len(picks) - 1} перехода · {self.game.upper()}")
        self._remember_route(route)

    def manual_route(self):
        a, b = self.combo_from.get(), self.combo_to.get()
        route = f"{a} → {b}" if a and b else ""
        self.lbl_manual.configure(text=route or "Введите города")
        self._remember_route(route)

    def shutdown(self):
        self._alive = False
        thread = getattr(self, "_thread", None)
        if thread is not None and thread.is_alive():
            thread.join(timeout=0.2)
        try:
            self.destroy()
        except Exception:
            pass
