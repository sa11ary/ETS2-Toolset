"""
ETS2 Manager - Mod Backend
Handles reading, categorizing and sorting mods from local folder and Steam Workshop.

Load order follows the SCS / Promods rules:
  * the mod at the TOP of the list has the HIGHEST priority;
  * fixes and connectors go directly ABOVE the map they patch;
  * maps always go LAST, with the anchor map (ProMods, etc.) above add-ons;
  * multi-part maps have a fixed internal order (DEF -> MAP -> ASSETS -> MODELS);
  * a truck's DEF file goes above its BASE file;
  * rain/reflection add-ons go above the graphics/weather suite.
"""

import os
import re
import sys
import json
import zipfile
import shutil
from pathlib import Path
from dataclasses import dataclass, field
from typing import Optional
from enum import IntEnum

try:  # non-Windows hosts still import cleanly, they just get fewer Steam roots
    import winreg
except ImportError:  # pragma: no cover
    winreg = None  # type: ignore[assignment]

from sii_decode import decode_sii_file, invalidate_sii_file
from save_tools import write_text_raw


GAMES = {
    "ets2": {"docs": "Euro Truck Simulator 2", "app_id": "227300",
             "steam_dir": "Euro Truck Simulator 2", "exe": "ets2.exe"},
    "ats":  {"docs": "American Truck Simulator", "app_id": "270880",
             "steam_dir": "American Truck Simulator", "exe": "amtrucks.exe"},
}


@dataclass(frozen=True)
class GameAvailability:
    """Cheap 'is this game actually present?' result for the game switcher."""

    game: str
    state: str                       # installed | documents | missing
    installed: bool
    exe: Optional[Path]
    manifest: Optional[Path]
    docs: Optional[Path]
    note: str


def steam_library_roots() -> list[Path]:
    """Known Steam folders, including extra libraries from libraryfolders.vdf."""
    roots = [
        Path("C:/Program Files (x86)/Steam"),
        Path("C:/Program Files/Steam"),
        Path.home() / "Steam",
        Path("D:/Steam"),
        Path("E:/Steam"),
    ]
    if winreg is not None and os.name == "nt":
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER,
                                r"Software\Valve\Steam") as key:
                value, _kind = winreg.QueryValueEx(key, "SteamPath")
                if value:
                    roots.insert(0, Path(str(value)))
        except OSError:
            pass

    for root in list(roots):
        vdf = root / "steamapps" / "libraryfolders.vdf"
        try:
            text = vdf.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        for raw in re.findall(r'"path"\s+"([^"]+)"', text):
            candidate = Path(raw.replace("\\\\", "\\"))
            if candidate.exists():
                roots.append(candidate)

    unique: list[Path] = []
    seen: set[str] = set()
    for root in roots:
        key = str(root).lower()
        if key not in seen:
            seen.add(key)
            unique.append(root)
    return unique


def inspect_game_install(game: str, steam_roots: Optional[list[Path]] = None,
                         docs_path: Optional[Path] = None) -> GameAvailability:
    """Minimal check: executable/appmanifest first, documents folder second."""
    info = GAMES.get(game, GAMES["ets2"])
    roots = list(steam_roots) if steam_roots is not None else steam_library_roots()

    exe: Optional[Path] = None
    manifest: Optional[Path] = None
    for root in roots:
        candidate = (root / "steamapps" / "common" / info["steam_dir"] /
                     "bin" / "win_x64" / info["exe"])
        if candidate.is_file():
            exe = candidate
            break
        acf = root / "steamapps" / f"appmanifest_{info['app_id']}.acf"
        if acf.is_file():
            manifest = acf

    docs: Optional[Path] = None
    if docs_path is not None:
        if Path(docs_path).exists():
            docs = Path(docs_path)
    else:
        for candidate in (Path.home() / "Documents" / info["docs"],
                          Path.home() / "OneDrive" / "Documents" / info["docs"]):
            if candidate.exists():
                docs = candidate
                break

    installed = exe is not None or manifest is not None
    if installed:
        state = "installed"
        note = "Игра установлена в Steam"
    elif docs is not None:
        state = "documents"
        note = "Игра не найдена, но документы и сохранения доступны"
    else:
        state = "missing"
        note = "Игра и документы не найдены"
    return GameAvailability(game, state, installed, exe, manifest, docs, note)

# ─── Mod categories in LOAD ORDER (lower = higher priority = top of list) ───
class ModCategory(IntEnum):
    UTILITY     = 0   # Карта мира, фон загрузки, экономика, компании, HUD
    GRAPHICS    = 1   # Графика, погода, дождь, отражения, освещение
    SOUND       = 2   # Звуковые паки
    PHYSICS     = 3   # Физика, подвеска, тормоза
    INTERFACE   = 4   # UI, GPS, миникарта, приборы
    TUNING      = 5   # Тюнинг, аксессуары, салоны, покраски
    TRAFFIC     = 6   # Трафик, AI, спавн-паки
    CARGO       = 7   # Грузы
    TRAILERS    = 8   # Прицепы
    TRUCKS      = 9   # Грузовики (DEF выше BASE)
    MAP_FIXES   = 10  # Коннекторы и фиксы — прямо над картой, которую патчат
    MAPS        = 11  # Сами карты (Promods, RusMap и т.д.)
    MAP_ASSETS  = 12  # Ассеты/модели карт
    UNKNOWN     = 99  # Категория не определена


CATEGORY_LABELS = {
    ModCategory.UTILITY:    ("Утилиты / Экономика",   "#a78bfa"),
    ModCategory.GRAPHICS:   ("Графика / Погода",      "#38bdf8"),
    ModCategory.SOUND:      ("Звук",                  "#34d399"),
    ModCategory.PHYSICS:    ("Физика",                "#c084fc"),
    ModCategory.INTERFACE:  ("Интерфейс / UI",        "#818cf8"),
    ModCategory.TUNING:     ("Тюнинг / Аксессуары",   "#fb923c"),
    ModCategory.TRAFFIC:    ("Трафик / AI",           "#a3e635"),
    ModCategory.CARGO:      ("Грузы",                 "#fbbf24"),
    ModCategory.TRAILERS:   ("Прицепы",               "#facc15"),
    ModCategory.TRUCKS:     ("Грузовики",             "#f59e0b"),
    ModCategory.MAP_FIXES:  ("Коннектор / Фикс карты","#f43f5e"),
    ModCategory.MAPS:       ("Карты",                 "#ef4444"),
    ModCategory.MAP_ASSETS: ("Ассеты карт",           "#dc2626"),
    ModCategory.UNKNOWN:    ("Неизвестно",            "#71717a"),
}

# Generic keywords (used only when no exact rule matched)
CATEGORY_KEYWORDS: dict[ModCategory, list[str]] = {
    ModCategory.UTILITY:    ["economy", "company", "companies", "real_companies", "gas_station",
                             "map_zoom", "world_map", "background_map", "loading_screen", "utility"],
    ModCategory.GRAPHICS:   ["graphics", "weather", "rain", "reflection", "sky", "reshade", "texture",
                             "photo", "lighting", "environment", "flare", "lens", "png", "jbx", "rbwg"],
    ModCategory.SOUND:      ["sound", "sfx", "audio", "horn", "engine_sound", "sound_fix"],
    ModCategory.PHYSICS:    ["physics", "suspension", "brake", "handling", "cabin_motion"],
    ModCategory.INTERFACE:  ["ui", "interface", "hud", "minimap", "compass", "font", "speedometer",
                             "dashboard_camera", "gps"],
    ModCategory.TUNING:     ["tuning", "accessory", "interior", "cabin", "paint", "skin", "wheels",
                             "rims", "cargo_skin"],
    ModCategory.TRAFFIC:    ["traffic", "ai_traffic", "jazzycat", "spawn", "density", "police"],
    ModCategory.CARGO:      ["cargo", "freight", "load_pack"],
    ModCategory.TRAILERS:   ["trailer"],
    ModCategory.TRUCKS:     ["truck", "vehicle", "scania", "volvo", "mercedes", "man_", "daf_", "iveco",
                             "kenworth", "peterbilt", "freightliner", "western_star"],
    ModCategory.MAP_FIXES:  ["connector", "connection", "road_fix", "compatibility_fix", "map_fix"],
    ModCategory.MAPS:       ["map", "promods", "rusmap", "russia", "southern_region", "roex", "poland",
                             "romania", "balkan", "iberia", "great_steppe", "nordic", "black_sea",
                             "sibirmap", "emden", "bulgaria"],
    ModCategory.MAP_ASSETS: ["asset", "model", "object", "building", "vegetation"],
}


@dataclass(frozen=True)
class OrderRule:
    pattern: str
    category: ModCategory
    rank: int
    note: str = ""
    force_last: bool = False


# Exact per-mod rules. First match wins — these are checked BEFORE generic keywords.
# Order matters: special cases come first, generic ones last.
MOD_ORDER_RULES: list[OrderRule] = [
    # Global exception: PNG's BASE_0 is the single last mod of the whole list
    OrderRule(r"png.*base.?0|base.?0.*png", ModCategory.GRAPHICS, 900,
              "PNG BASE_0 — последний мод во всём списке", force_last=True),

    # ProMods accessory packs are NOT maps
    OrderRule(r"promods.*(cabin|accessor|trailer|skin|tuning|paint)", ModCategory.TUNING, 0,
              "Аксессуарный пак ProMods — выше карт"),

    # Connectors/fixes — before map rules, so 'promods rusmap connector'
    # is never mistaken for a ProMods map package
    OrderRule(r"(promods|rusmap|southern.?region|great.?steppe|roex|sibirmap|balkan|iberia|\bmap\b|\broad\b).*"
              r"(connector|connection|fix|patch|compatibility)|"
              r"(connector|connection|road_fix|map_fix|compatibility).*"
              r"(promods|rusmap|southern.?region|great.?steppe|roex|sibirmap|balkan|iberia|\bmap\b|\broad\b)",
              ModCategory.MAP_FIXES, 0, "Коннектор — прямо над картой, которую патчит"),

    # ProMods multi-part order: DEF -> MAP -> ASSETS -> MODELS
    OrderRule(r"promods.*(def|definition)", ModCategory.MAPS, 0, "ProMods DEF — первый файл карты"),
    OrderRule(r"promods.*\bmap\b",         ModCategory.MAPS, 1, "ProMods Map — после DEF"),
    OrderRule(r"promods.*assets",          ModCategory.MAPS, 2, "ProMods Assets — после Map"),
    OrderRule(r"promods.*(model|models)",  ModCategory.MAPS, 3, "ProMods Models — после Assets"),

    # Other multi-part maps
    OrderRule(r"rusmap.*(def|definition)",   ModCategory.MAPS, 10, "RusMap DEF"),
    OrderRule(r"rusmap.*(model|models)",     ModCategory.MAPS, 12, "RusMap Models"),
    OrderRule(r"rusmap",                     ModCategory.MAPS, 11, "RusMap Map"),
    OrderRule(r"southern.?region.*(def|definition)", ModCategory.MAPS, 14, "Southern Region DEF"),
    OrderRule(r"southern.?region.*(model|models)",   ModCategory.MAPS, 16, "Southern Region Models"),
    OrderRule(r"southern.?region",           ModCategory.MAPS, 15, "Southern Region Map"),
    OrderRule(r"great.?steppe",              ModCategory.MAPS, 20, "The Great Steppe — ниже основной карты"),
    OrderRule(r"roex|road.?to.?asia",        ModCategory.MAPS, 25, "RoExtended / Road to Asia"),
    OrderRule(r"poland.?rebuilding",         ModCategory.MAPS, 26, "Poland Rebuilding"),
    OrderRule(r"scandinavian",               ModCategory.MAPS, 27, "Scandinavian add-on"),
    OrderRule(r"balkan",                     ModCategory.MAPS, 28, "Balkan add-on"),
    OrderRule(r"sibirmap|iberia|nordic|black.?sea", ModCategory.MAPS, 30, "Региональная карта"),

    # Vehicle-related special cases, before the generic truck rule
    OrderRule(r"physics|suspension|brake|handling|cabin_motion", ModCategory.PHYSICS, 10,
              "Только один мод физики — выше грузовиков"),
    OrderRule(r"tuning|accessory|interior|paint|skin|wheels|rims|cabin", ModCategory.TUNING, 10, "Тюнинг"),
    OrderRule(r"trailer",                  ModCategory.TRAILERS, 10, "Прицеп"),
    OrderRule(r"(truck|vehicle).*(def|definition)", ModCategory.TRUCKS, 0, "DEF файл грузовика — выше BASE"),
    OrderRule(r"truck|scania|volvo|mercedes|daf_|iveco|kenworth|peterbilt|freightliner", ModCategory.TRUCKS, 10, "Модель грузовика"),

    # Graphics: rain/reflection add-ons above the weather suite
    OrderRule(r"rain|reflection|wet",      ModCategory.GRAPHICS, 0, "Дождь/отражения — выше погоды"),
    OrderRule(r"traffic|ai_traffic|jazzycat|spawn|density", ModCategory.TRAFFIC, 10, "Пак трафика — выше карт"),
    OrderRule(r"cargo|freight",            ModCategory.CARGO, 10, "Грузы"),
    OrderRule(r"gps|minimap|hud|interface|compass|dashboard|speedometer", ModCategory.INTERFACE, 10, "Интерфейс"),
    OrderRule(r"sound|sfx|audio|horn",     ModCategory.SOUND, 10, "Звук"),
    OrderRule(r"economy|company|gas_station|map_zoom|world_map|background_map|loading_screen", ModCategory.UTILITY, 10, "Утилита/экономика — вверху"),
    OrderRule(r"\bmap\b|promods|rusmap|roex", ModCategory.MAPS, 50, "Карта — внизу списка"),
]

# Tokens used to find which map a connector patches
MAP_TARGET_TOKENS = [
    "promods", "rusmap", "southern region", "great steppe", "roex",
    "road to asia", "poland rebuilding", "scandinavian", "balkan",
    "sibirmap", "iberia", "nordic", "black sea", "russia",
]

FULL_GRAPHICS_SUITES = ("png", "jbx", "rbwg", "realistic brutal graphics")


@dataclass
class Mod:
    name: str                          # Display name from manifest
    filename: str                      # .scs file name or workshop folder name
    path: str                          # Absolute path to .scs / folder
    category: ModCategory = ModCategory.UNKNOWN
    is_workshop: bool = False
    workshop_id: str = ""
    description: str = ""
    version: str = ""
    # Position in profile mod list (0 = top/highest priority)
    load_order: int = 0
    is_active: bool = False            # Present in profile.sii active_mods
    profile_key: str = ""              # Exact string stored in active_mods
    aliases: set[str] = field(default_factory=set)
    rank: int = 50                     # Sub-order inside category
    rule_note: str = ""
    force_last: bool = False
    has_conflict: bool = False
    conflict_reason: str = ""
    conflict_with: list[str] = field(default_factory=list)

    @property
    def category_label(self) -> str:
        return CATEGORY_LABELS[self.category][0]

    @property
    def category_color(self) -> str:
        return CATEGORY_LABELS[self.category][1]

    @property
    def normalized_name(self) -> str:
        return ModManager.normalize(self.name + " " + self.filename)


class ModManager:
    def __init__(self, game: str = "ets2"):
        self.game = game if game in GAMES else "ets2"
        self.ets2_docs_path: Optional[Path] = None
        self.steam_workshop_path: Optional[Path] = None
        self.steam_path: Optional[Path] = None
        self.profile_path: Optional[Path] = None
        self.profile_roots: dict[str, Path] = {}
        self.mods: list[Mod] = []
        self.profile_active_mods: list[str] = []
        self.profile_encrypted: bool = False
        self.profile_error: str = ""
        self.user_rules: list[dict] = self._load_user_rules()
        self._detect_paths()

    # ─── Helpers ──────────────────────────────────────────────────────────────

    @staticmethod
    def normalize(text: str) -> str:
        """Lowercase and turn any separator ( -, _, ., version dots ) into spaces."""
        text = text.lower()
        text = re.sub(r"[\W_]+", " ", text, flags=re.UNICODE)
        return re.sub(r"\s+", " ", text).strip()

    @classmethod
    def rules_path(cls) -> Path:
        """Find mod_rules.json both in source and in frozen one-file builds."""
        bundled = [
            Path(__file__).with_name("mod_rules.json"),
            Path(__file__).parent / "src" / "mod_rules.json",
        ]
        if getattr(sys, "frozen", False):
            # An editable copy next to the EXE wins over the bundled default
            external = Path(sys.executable).parent / "mod_rules.json"
            if external.exists():
                return external
        return next((p for p in bundled if p.exists()), bundled[0])

    @classmethod
    def ensure_external_rules(cls) -> Path:
        """Copy the bundled rules next to a frozen EXE so they can be edited."""
        if not getattr(sys, "frozen", False):
            return cls.rules_path()
        target = Path(sys.executable).parent / "mod_rules.json"
        if not target.exists():
            try:
                shutil.copy2(cls.rules_path(), target)
            except Exception:
                return cls.rules_path()
        return target

    @classmethod
    def _load_user_rules(cls) -> list[dict]:
        """Load per-mod overrides from mod_rules.json (next to this module)."""
        path = cls.rules_path()
        try:
            data = json.loads(path.read_text(encoding="utf-8-sig"))
            rules = data.get("overrides", [])
            return rules if isinstance(rules, list) else []
        except Exception:
            return []

    # ─── Path Detection ───────────────────────────────────────────────────────

    def set_game(self, game: str):
        """Switch between ETS2 and ATS and re-detect all paths."""
        if game not in GAMES:
            return False
        self.game = game
        self.ets2_docs_path = None
        self.steam_workshop_path = None
        self.steam_path = None
        self.profile_path = None
        self.profile_roots = {}
        self.profile_active_mods = []
        self.profile_encrypted = False
        self.profile_error = ""
        self.mods = []
        self._detect_paths()
        return True

    def _detect_paths(self):
        """Auto-detect the selected game's documents folder and Workshop path."""
        info = GAMES[self.game]
        candidates = [
            Path.home() / "Documents" / info["docs"],
            Path.home() / "OneDrive" / "Documents" / info["docs"],
            Path.home() / "OneDrive - Personal" / "Documents" / info["docs"],
        ]
        for docs in candidates:
            if docs.exists():
                self.ets2_docs_path = docs
                break

        for steam in steam_library_roots():
            workshop = (steam / "steamapps" / "workshop" / "content" /
                        info["app_id"])
            if workshop.exists():
                self.steam_workshop_path = workshop
                if len(workshop.parents) >= 4:
                    self.steam_path = workshop.parents[3]
                break

    def set_docs_path(self, path: str):
        self.ets2_docs_path = Path(path)

    def set_steam_path(self, path: str):
        self.steam_workshop_path = Path(path)
        parts = self.steam_workshop_path.parts
        if "steamapps" in parts:
            idx = parts.index("steamapps")
            if idx > 0:
                self.steam_path = Path(*parts[:idx])

    def _profile_roots(self) -> list[Path]:
        """Steam games keep profiles in steam_profiles (and its version backups)."""
        if not self.ets2_docs_path:
            return []
        docs = self.ets2_docs_path
        names = ["profiles", "steam_profiles"]
        roots = [docs / n for n in names]
        try:
            roots += [p for p in docs.iterdir()
                      if p.is_dir() and p.name.startswith("steam_profiles")]
        except Exception:
            pass
        seen, result = set(), []
        for r in roots:
            if r.exists() and r.name not in seen:
                seen.add(r.name)
                result.append(r)
        return result

    def set_profile(self, profile_name: str):
        path = getattr(self, "profile_roots", {}).get(profile_name)
        if path is not None:
            self.profile_path = path
        elif self.ets2_docs_path:
            self.profile_path = self.ets2_docs_path / "profiles" / profile_name

    def get_profiles(self) -> list[str]:
        self.profile_roots = {}
        for root in self._profile_roots():
            for d in sorted(root.iterdir()):
                if not d.is_dir() or d.name in self.profile_roots:
                    continue
                if (d / "profile.sii").exists() or (d / "save").exists():
                    self.profile_roots[d.name] = d
        return list(self.profile_roots)

    # ─── Launcher helpers ─────────────────────────────────────────────────────

    def game_exe_path(self) -> Optional[Path]:
        if not self.steam_path:
            return None
        info = GAMES[self.game]
        exe = (self.steam_path / "steamapps" / "common" / info["steam_dir"] /
               "bin" / "win_x64" / info["exe"])
        return exe if exe.exists() else None

    @property
    def app_id(self) -> str:
        return GAMES[self.game]["app_id"]

    def log_path(self) -> Optional[Path]:
        if not self.ets2_docs_path:
            return None
        log = self.ets2_docs_path / "game.log.txt"
        return log if log.exists() else None

    @staticmethod
    def open_folder(path: Path) -> bool:
        try:
            os.startfile(str(path))
            return True
        except Exception:
            return False

    def read_log_errors(self, limit: int = 40) -> list[str]:
        """Collect readable error lines from game.log.txt."""
        log = self.log_path()
        if not log:
            return []
        try:
            content = log.read_text(encoding="utf-8", errors="ignore")
        except Exception:
            return []
        result = []
        for line in content.splitlines():
            if "<ERROR>" in line or "Incompatible mod" in line:
                clean = re.sub(r'\s+', ' ', line).strip()
                if clean and clean not in result:
                    result.append(clean)
                if len(result) >= limit:
                    break
        return result

    # ─── Mod Discovery ────────────────────────────────────────────────────────

    def scan_mods(self) -> list[Mod]:
        """Scan both local mod folder and Steam Workshop folder."""
        self.mods = []

        # Local mods: .scs, .zip and folders (SCS allows all three)
        if self.ets2_docs_path:
            local_mod_dir = self.ets2_docs_path / "mod"
            if local_mod_dir.exists():
                for f in sorted(local_mod_dir.iterdir()):
                    if f.is_dir():
                        mod = self._parse_mod_folder(f, is_workshop=False)
                    elif f.suffix.lower() in (".scs", ".zip"):
                        mod = self._parse_mod_file(f, is_workshop=False)
                    else:
                        mod = None
                    if mod:
                        self.mods.append(mod)

        # Steam Workshop mods
        if self.steam_workshop_path and self.steam_workshop_path.exists():
            for item in sorted(self.steam_workshop_path.iterdir()):
                if item.is_dir():
                    mod = self._parse_workshop_mod(item)
                    if mod:
                        self.mods.append(mod)

        self._apply_profile_order()
        return self.mods

    def _finalize(self, mod: Mod):
        """Assign category, rank and the human-readable rule note."""
        mod.category, mod.rank, mod.rule_note, mod.force_last = self._resolve_order(mod)

    def _parse_mod_file(self, path: Path, is_workshop: bool = False) -> Optional[Mod]:
        """Parse a .scs mod file and extract manifest info."""
        mod = Mod(
            name=path.stem,
            filename=path.name,
            path=str(path),
            is_workshop=is_workshop,
        )
        try:
            with zipfile.ZipFile(path, 'r') as z:
                manifest_name = next((n for n in z.namelist() if n.endswith("manifest.sii")), None)
                if manifest_name:
                    content = z.read(manifest_name).decode("utf-8", errors="ignore")
                    self._parse_manifest(mod, content)
        except Exception:
            pass

        self._finalize(mod)
        return mod

    def _parse_mod_folder(self, folder: Path, is_workshop: bool = False) -> Optional[Mod]:
        """Parse an unpacked mod folder."""
        manifest_path = folder / "manifest.sii"
        if not manifest_path.exists():
            return None
        mod = Mod(
            name=folder.name,
            filename=folder.name,
            path=str(folder),
            is_workshop=is_workshop,
        )
        try:
            self._parse_manifest(mod, manifest_path.read_text(encoding="utf-8", errors="ignore"))
        except Exception:
            pass
        self._finalize(mod)
        return mod

    def _parse_workshop_mod(self, folder: Path) -> Optional[Mod]:
        """Parse a Steam Workshop mod folder."""
        scs_files = sorted(folder.glob("*.scs")) + sorted(folder.glob("*.zip"))
        if scs_files:
            mod = self._parse_mod_file(scs_files[0], is_workshop=True)
            mod.workshop_id = folder.name
            mod.aliases.update(f.name for f in scs_files)
            mod.aliases.add(folder.name)
            return mod

        mod = self._parse_mod_folder(folder, is_workshop=True)
        if mod:
            mod.workshop_id = folder.name
            mod.aliases.add(folder.name)
        return mod

    def _parse_manifest(self, mod: Mod, content: str):
        """Extract name, version, category from manifest.sii content."""
        m = re.search(r'display_name\s*:\s*"([^"]+)"', content)
        if m:
            mod.name = m.group(1)

        m = re.search(r'version\s*:\s*"([^"]+)"', content)
        if m:
            mod.version = m.group(1)

        m = re.search(r'description\s*:\s*"([^"]+)"', content)
        if m:
            mod.description = m.group(1)[:200]

        cats = re.findall(r'category\[\]\s*:\s*"([^"]+)"', content)
        mod._manifest_categories = [c.lower() for c in cats]

    def _resolve_order(self, mod: Mod) -> tuple[ModCategory, int, str, bool]:
        """Resolve category + sub-rank using exact rules, then generic keywords."""
        # Exact rules use only the mod's own name/file name: a generic
        # category[] = "map" in the manifest must not turn every mod into a map.
        text = self.normalize(mod.name + " " + mod.filename)
        generic_text = text + " " + self.normalize(
            " ".join(getattr(mod, "_manifest_categories", []))
        )

        # User's per-mod rules win over everything else
        for rule in self.user_rules:
            match = str(rule.get("match", "")).strip()
            if not match or self.normalize(match) not in text:
                continue
            try:
                category = ModCategory[str(rule.get("category", "")).strip().upper()]
            except (KeyError, ValueError):
                continue
            return (category,
                    int(rule.get("rank", 50)),
                    str(rule.get("note", "")),
                    bool(rule.get("force_last", False)))

        for rule in MOD_ORDER_RULES:
            if re.search(rule.pattern, text):
                return rule.category, rule.rank, rule.note, rule.force_last

        # Generic fallback: scan keywords in category priority order
        for category, keywords in CATEGORY_KEYWORDS.items():
            for kw in keywords:
                if self.normalize(kw) in generic_text:
                    return category, 50, "", False

        return ModCategory.UNKNOWN, 80, "Категория не определена — проверьте вручную", False

    # ─── Profile Order ────────────────────────────────────────────────────────

    def _apply_profile_order(self):
        """Read profile.sii and apply the real in-game load order to mods."""
        self.profile_active_mods = []
        self.profile_encrypted = False
        self.profile_error = ""

        if not self.profile_path:
            self.profile_error = "Профиль не выбран"
            return
        profile_sii = self.profile_path / "profile.sii"
        if not profile_sii.exists():
            self.profile_error = "profile.sii не найден"
            return

        try:
            content, kind = decode_sii_file(profile_sii)
            if kind == "encrypted-text":
                self.profile_encrypted = True
                self.profile_error = ""
        except Exception as exc:
            self.profile_encrypted = True
            self.profile_error = str(exc)
            return

        try:
            active = re.findall(r'active_mods\[\d+\]\s*:\s*"([^"]+)"', content)
            self.profile_active_mods = active

            # Build lookup: every profile entry -> index
            index: dict[str, int] = {}
            for i, key in enumerate(active):
                for alias in self._key_aliases(key):
                    index.setdefault(alias, i)

            for mod in self.mods:
                aliases = self._mod_aliases(mod)
                mod.aliases.update(aliases)
                found = None
                for alias in aliases:
                    if alias in index:
                        found = index[alias]
                        break
                if found is None:
                    mod.is_active = False
                    mod.load_order = 9999
                else:
                    mod.is_active = True
                    mod.load_order = found
                    mod.profile_key = active[found]

            self.mods.sort(key=lambda m: (m.load_order, m.name.lower()))
        except Exception as e:
            self.profile_error = f"Ошибка чтения profile.sii: {e}"

    @staticmethod
    def _key_aliases(key: str) -> set[str]:
        """All ways a profile entry can be spelled."""
        key = key.strip()
        aliases = {key, key.replace("\\", "/")}
        base = key.replace("\\", "/").rsplit("/", 1)[-1]
        aliases.add(base)
        parts = key.replace("\\", "/").split("/")
        if len(parts) >= 2 and parts[-2].isdigit():
            aliases.add(f"{parts[-2]}/{parts[-1]}")
            aliases.add(parts[-2])           # workshop id

        # ETS2/ATS profile keys look like:
        # mod_workshop_package.00000000865C8FDE|Realistic Truck Physics Mod
        hex_id = re.search(r"(?:mod_workshop_package\.)?([0-9a-fA-F]{8,16})(?:\||$)", key)
        if hex_id:
            try:
                aliases.add(str(int(hex_id.group(1), 16)))
                aliases.add(hex_id.group(1).lower())
            except ValueError:
                pass
        if "|" in key:
            aliases.add(key.split("|", 1)[1].strip())
        return {a for a in aliases if a}

    @staticmethod
    def _mod_aliases(mod: Mod) -> set[str]:
        aliases = {mod.filename, mod.name}
        if mod.is_workshop and mod.workshop_id:
            aliases.add(mod.workshop_id)
            aliases.add(f"{mod.workshop_id}/{mod.filename}")
        aliases.update(mod.aliases)
        return {a for a in aliases if a}

    # ─── Auto Sort ────────────────────────────────────────────────────────────

    def auto_sort(self) -> list[Mod]:
        """Sort ACTIVE mods into the correct load order. Returns the full list."""
        active = [m for m in self.mods if m.is_active]
        inactive = [m for m in self.mods if not m.is_active]

        def sort_key(mod: Mod):
            return (1 if mod.force_last else 0, int(mod.category), mod.rank,
                    mod.normalized_name)

        active.sort(key=sort_key)
        self._place_connectors(active)

        for idx, mod in enumerate(active):
            mod.load_order = idx
        for mod in inactive:
            mod.load_order = 9999

        self.mods = active + inactive
        self._check_conflicts()
        return self.mods

    def _connector_targets(self, mod: Mod) -> list[str]:
        text = mod.normalized_name
        return [token for token in MAP_TARGET_TOKENS if token in text]

    def _place_connectors(self, active: list[Mod]):
        """Move every connector directly above the map it patches."""
        maps = [m for m in active if m.category in (ModCategory.MAPS, ModCategory.MAP_ASSETS)]
        for connector in [m for m in active if m.category == ModCategory.MAP_FIXES]:
            targets = self._connector_targets(connector)
            target_map = None
            # A patch that connects two maps must sit ABOVE both of them,
            # so insert it before the first (highest-priority) matching map.
            for token in targets:
                for candidate in maps:
                    if token in candidate.normalized_name:
                        target_map = candidate
                        break
                if target_map:
                    break

            if target_map is not None:
                active.remove(connector)
                active.insert(active.index(target_map), connector)
            else:
                connector.rule_note = "Коннектор без целевой карты — проверьте, нужна ли карта"

    def recompute_active_flags(self):
        """After a manual move: mods above the inactive border become active."""
        count = sum(1 for m in self.mods if m.is_active)
        for i, mod in enumerate(self.mods):
            mod.is_active = i < count
            mod.load_order = i if mod.is_active else 9999
        self._check_conflicts()

    def _check_conflicts(self):
        """Detect order conflicts and remember exactly who conflicts with whom."""
        def flag(mod: Mod, reason: str, others: list[Mod]):
            mod.has_conflict = True
            if reason not in mod.conflict_reason:
                mod.conflict_reason = (
                    f"{mod.conflict_reason}; {reason}" if mod.conflict_reason else reason)
            for other in others:
                if other is not mod and other.name not in mod.conflict_with:
                    mod.conflict_with.append(other.name)

        for mod in self.mods:
            mod.has_conflict = False
            mod.conflict_reason = ""
            mod.conflict_with = []

        active = [m for m in self.mods if m.is_active]

        # Multiple physics mods
        physics = [m for m in active if m.category == ModCategory.PHYSICS]
        if len(physics) > 1:
            for mod in physics:
                flag(mod, "Несколько модов физики — оставьте один", physics)

        # Multiple full graphics suites
        suites = [m for m in active
                  if any(s in m.normalized_name for s in FULL_GRAPHICS_SUITES)]
        if len(suites) > 1:
            for mod in suites:
                flag(mod, "Несколько графических наборов — оставьте один", suites)

        # Connectors must be above the map they patch
        for idx, mod in enumerate(active):
            if mod.category != ModCategory.MAP_FIXES:
                continue
            targets = self._connector_targets(mod)
            if not targets:
                continue
            for other in active[:idx]:
                if other.category in (ModCategory.MAPS, ModCategory.MAP_ASSETS) and \
                        any(t in other.normalized_name for t in targets):
                    flag(mod, "Коннектор должен быть ВЫШЕ карты, которую патчит", [other])
                    break

    # ─── Profile write ────────────────────────────────────────────────────────

    def save_order_to_profile(self) -> tuple[bool, str]:
        """Write the displayed order back to profile.sii. Only active mods are touched."""
        if not self.profile_path:
            return False, "Профиль не выбран"
        profile_sii = self.profile_path / "profile.sii"
        if not profile_sii.exists():
            return False, "profile.sii не найден"

        try:
            content, _kind = decode_sii_file(profile_sii)

            # Build the new active_mods list, preserving original strings verbatim
            new_keys: list[str] = []
            used: set[str] = set()
            for mod in self.mods:
                if not mod.is_active:
                    continue
                key = mod.profile_key
                if not key or key in used:
                    if mod.is_workshop and mod.workshop_id:
                        key = f"workshop/{mod.workshop_id}/{mod.filename}"
                    else:
                        key = f"mod/{mod.filename}"
                new_keys.append(key)
                used.add(key)

            # Keep entries the app could not recognize (never delete user's mods)
            for key in self.profile_active_mods:
                if key not in used:
                    new_keys.append(key)
                    used.add(key)

            lines = content.splitlines()
            out: list[str] = []
            inserted = False
            for line in lines:
                stripped = line.strip()
                if re.match(r'active_mods\s*:\s*\d+\s*$', stripped):
                    out.append(f" active_mods: {len(new_keys)}")
                    out.extend(f' active_mods[{i}]: "{key}"'
                               for i, key in enumerate(new_keys))
                    inserted = True
                    continue
                if re.match(r'active_mods\[\d+\]\s*:', stripped):
                    continue
                out.append(line)

            if not inserted:
                close = max((i for i, l in enumerate(out) if l.strip() == "}"), default=-1)
                block = [f" active_mods: {len(new_keys)}"] + [
                    f' active_mods[{i}]: "{key}"' for i, key in enumerate(new_keys)
                ]
                if close >= 0:
                    out[close:close] = block
                else:
                    out.extend(block)

            # Backup first
            backup_path = profile_sii.with_suffix(".sii.bak")
            shutil.copy2(profile_sii, backup_path)
            invalidate_sii_file(profile_sii)
            write_text_raw(profile_sii, "\n".join(out) + "\n")

            self.profile_active_mods = new_keys
            self._apply_profile_order()
            return True, (
                f"Порядок сохранён: {len(new_keys)} активных модов. "
                f"Бэкап: {backup_path.name}"
            )
        except Exception as e:
            return False, f"Ошибка записи profile.sii: {e}"
