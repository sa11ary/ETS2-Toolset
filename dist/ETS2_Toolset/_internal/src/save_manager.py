"""
ETS2 Manager - Save File / Truck Repair Backend
Handles reading and modifying ETS2/ATS save game files (game.sii).

SCS saves arrive inside an AES ``ScsC`` container even when the inner payload
is plain text.  The decoder is transparent; repairs write a plain-text SII
file, which both games accept.
"""

import os
import re
import shutil
import struct
import threading
import time
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Optional

from sii_decode import (
    SiiDecodeError,
    decode_sii_file,
    invalidate_sii_file,
    remember_sii_file,
)


# ETS2 encrypted SII magic bytes
SII_MAGIC = b'SiiNunit'
SCS_ENCRYPTED_MAGIC = b'\x53\x49\x49\x4E'  # 'SIIN'


def _discovery_from_save(path_text: str) -> tuple[list[str], str]:
    """Top-level worker for ProcessPoolExecutor (must be picklable)."""
    from save_tools import read_discovered_items
    try:
        text, _kind = decode_sii_file(Path(path_text))
        return read_discovered_items(text), path_text
    except Exception:
        return [], path_text


WEAR_FIELDS = [
    "chassis_wear",
    "engine_wear",
    "transmission_wear",
    "cabin_wear",
    "wheels_wear",
    "body_wear",
    "paint_wear",
    "wear",          # общий износ в некоторых версиях игры
]

# Fixed/unfixable damage is stored as separate fields in modern saves.
ALL_WEAR_FIELDS: list[str] = []
for _field in WEAR_FIELDS:
    ALL_WEAR_FIELDS.append(_field)
    if not _field.endswith("_unfixable"):
        ALL_WEAR_FIELDS.append(_field + "_unfixable")

ARRAY_WEAR_FIELDS = {"wheels_wear", "wheels_wear_unfixable"}

# Negative lookbehind: 'wear' must not match inside 'chassis_wear', etc.
FIELD_PREFIX = r"(?<![A-Za-z0-9_])"
NUMBER = r"-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
SII_VALUE = r"(?:&[0-9a-fA-F]+|" + NUMBER + r")"

_WEAR_KEYS = "|".join(sorted(ALL_WEAR_FIELDS, key=len, reverse=True))
WEAR_VALUE_RE = re.compile(
    rf'{FIELD_PREFIX}(?P<prefix>(?P<key>{_WEAR_KEYS})'
    rf'(?P<index>\[\d+\])?\s*:\s*)(?P<value>{SII_VALUE})'
)
FUEL_RE = re.compile(
    rf'{FIELD_PREFIX}(?P<prefix>fuel(?:_relative)?(?![A-Za-z0-9_])\s*:\s*)'
    rf'(?P<value>{SII_VALUE})'
)


def parse_sii_number(raw: str) -> float:
    """SII stores floats either as decimals or as &3f800000 hex floats."""
    raw = raw.strip()
    if raw.startswith("&") and len(raw) == 9:
        try:
            return struct.unpack(">f", bytes.fromhex(raw[1:]))[0]
        except Exception:
            return 0.0
    try:
        return float(raw)
    except ValueError:
        return 0.0


def _decode_sii_string(raw: str) -> str:
    """Turn SII ``\\xNN`` byte escapes into the real UTF-8 profile name."""
    out = bytearray()
    i = 0
    simple = {"n": "\n", "r": "\r", "t": "\t", '"': '"', "\\": "\\"}
    while i < len(raw):
        if raw[i] == "\\" and i + 1 < len(raw):
            nxt = raw[i + 1]
            if nxt == "x" and i + 3 < len(raw):
                try:
                    out.append(int(raw[i + 2:i + 4], 16))
                    i += 4
                    continue
                except ValueError:
                    pass
            if nxt in simple:
                out.extend(simple[nxt].encode("utf-8"))
                i += 2
                continue
        out.extend(raw[i].encode("utf-8", errors="replace"))
        i += 1
    return out.decode("utf-8", errors="replace")


def _zero_wear(match: re.Match) -> str:
    """Zero one wear value, but keep a bare array count like wheels_wear: 3."""
    key = match.group("key")
    index = match.group("index")
    value = match.group("value")
    if (key in ARRAY_WEAR_FIELDS and not index
            and re.fullmatch(r"\d+", value) and int(value) <= 64):
        return match.group(0)
    return match.group("prefix") + "0"


@dataclass
class _ParsedSave:
    """Cached line/unit index for one exact ``current_content`` string."""
    content: str
    lines: list[str]
    units: list[dict]
    accessory_paths: dict[str, str]
    primary_paths: dict[str, str]
    owned_ids: set[str] = None  # type: ignore[assignment]
    owned_driver_ids: set[str] = None  # type: ignore[assignment]
    has_owner_unit: bool = False


@dataclass
class VehicleState:
    """One vehicle unit (truck, bus, car or trailer) found inside game.sii."""
    unit_id: str = ""
    unit_type: str = "vehicle"
    label: str = "Транспорт"
    is_truck: bool = False
    is_trailer: bool = False
    wears: dict[str, float] = None  # type: ignore[assignment]
    fuel: float = 0.0

    @property
    def worst_wear(self) -> float:
        return max(self.wears.values()) if self.wears else 0.0

    @property
    def condition_pct(self) -> int:
        return max(0, 100 - int(self.worst_wear * 100))

    @property
    def short_label(self) -> str:
        return self.label or self.unit_id or "Транспорт"


@dataclass
class TruckState:
    model: str = "Неизвестно"
    chassis_wear: float = 0.0
    engine_wear: float = 0.0
    transmission_wear: float = 0.0
    cabin_wear: float = 0.0
    wheels_wear: float = 0.0
    odometer_km: float = 0.0
    fuel_pct: float = 0.0

    @property
    def worst_wear(self) -> float:
        return max(
            self.chassis_wear, self.engine_wear,
            self.transmission_wear, self.cabin_wear,
            self.wheels_wear,
        )

    @property
    def condition_pct(self) -> int:
        return max(0, 100 - int(self.worst_wear * 100))


_BRAND_NAMES = {
    "intnational": "International",
    "international": "International",
    "westernstar": "Western Star",
    "man": "MAN",
    "daf": "DAF",
    "scs": "SCS",
    "vw": "Volkswagen",
    "mercedes": "Mercedes",
    "mercedesbenz": "Mercedes-Benz",
}


class SaveManager:
    def __init__(self, ets2_docs_path: Optional[Path] = None, game: str = "ets2"):
        self.game = game if game in ("ets2", "ats") else "ets2"
        self.ets2_docs_path = ets2_docs_path or self._detect_ets2_path()
        self.current_save_path: Optional[Path] = None
        self.current_content: Optional[str] = None
        self.is_encrypted: bool = False
        self.save_format: str = ""
        self.last_error: str = ""
        self.profile_roots: dict[str, Path] = {}
        self.backup_retention: int = 10

        # Parsing a 10-20 MB game.sii costs seconds.  These caches are keyed by
        # object identity of the immutable text, so a write always invalidates
        # them, while repeated UI refreshes are effectively free.
        self._parsed: Optional[_ParsedSave] = None
        self._vehicles_content: Optional[str] = None
        self._vehicles_cache: Optional[list[VehicleState]] = None

        # Reading every local save to build a mod-aware map reference costs
        # tens of seconds on large profiles.  Decode them in parallel and keep
        # the merged result until a save signature changes.
        self._map_reference_cache: dict[tuple[str, str, str],
                                        tuple[tuple[tuple[str, int, int], ...],
                                              list[str], str]] = {}
        self._map_reference_lock = threading.Lock()

    # ─── Path Detection ──────────────────────────────────────────────────────

    def set_game(self, game: str, docs_path: Optional[Path] = None):
        self.game = game
        self.ets2_docs_path = docs_path or self._detect_ets2_path()
        with self._map_reference_lock:
            self._map_reference_cache.clear()
        self.clear_current()

    def clear_current(self):
        """Forget the loaded save so another profile can never show old trucks."""
        self.current_save_path = None
        self.current_content = None
        self.is_encrypted = False
        self.save_format = ""
        self.last_error = ""
        self._parsed = None
        self._vehicles_content = None
        self._vehicles_cache = None
        with self._map_reference_lock:
            self._map_reference_cache.clear()

    def _detect_ets2_path(self) -> Optional[Path]:
        name = "Euro Truck Simulator 2" if self.game == "ets2" else "American Truck Simulator"
        path = Path.home() / "Documents" / name
        return path if path.exists() else None

    def _profile_roots(self) -> list[Path]:
        if not self.ets2_docs_path:
            return []
        docs = self.ets2_docs_path
        roots = [docs / "profiles", docs / "steam_profiles"]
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

    def get_profiles(self) -> list[tuple[str, str]]:
        """Returns (profile_id, display_name) for every game profile folder."""
        self.profile_roots = {}
        result = []
        for root in self._profile_roots():
            for d in sorted(root.iterdir()):
                if not d.is_dir() or d.name in self.profile_roots:
                    continue
                if not ((d / "profile.sii").exists() or (d / "save").exists()):
                    continue
                self.profile_roots[d.name] = d
                name = self._get_profile_name(d)
                result.append((d.name, name or d.name))
        return result

    def _get_profile_name(self, profile_dir: Path) -> Optional[str]:
        try:
            profile_sii = profile_dir / "profile.sii"
            if profile_sii.exists():
                content, _kind = decode_sii_file(profile_sii)
                m = re.search(r'profile_name:\s*"([^"]+)"', content)
                if m:
                    return _decode_sii_string(m.group(1))
        except Exception:
            pass
        return None

    def get_saves(self, profile_id: str) -> list[tuple[str, str]]:
        """Returns list of (save_path, save_name) for a profile."""
        if not self.ets2_docs_path:
            return []
        profile_dir = getattr(self, "profile_roots", {}).get(profile_id)
        if profile_dir is None and self.ets2_docs_path:
            profile_dir = self.ets2_docs_path / "profiles" / profile_id
        if profile_dir is None:
            return []
        saves_dir = profile_dir / "save"
        if not saves_dir.exists():
            return []
        result = []
        for d in saves_dir.iterdir():
            if d.is_dir():
                sii = d / "game.sii"
                if sii.exists():
                    # Keep the exact folder name: that is what the game shows
                    # in its load menu and what the user expects to pick.
                    display = d.name
                    try:
                        mtime = sii.stat().st_mtime
                    except OSError:
                        mtime = 0
                    result.append((str(sii), display, d.name, mtime))

        def priority(item) -> tuple[int, float, str]:
            _path, _display, folder, mtime = item
            if folder == "autosave":
                return 0, -mtime, folder
            if folder == "quicksave":
                return 1, -mtime, folder
            return 2, -mtime, folder

        result.sort(key=priority)
        return [(path, display) for path, display, _folder, _mtime in result]

    # ─── Save Loading ────────────────────────────────────────────────────────

    def _set_content(self, content: str):
        if content is self.current_content:
            return
        self.current_content = content
        self._parsed = None
        self._vehicles_content = None
        self._vehicles_cache = None

    def load_save(self, save_path: str) -> bool:
        """Load a save, transparently decrypting the ScsC container if needed."""
        path = Path(save_path)
        self.last_error = ""
        if not path.exists():
            self.last_error = f"Файл не найден: {path}"
            return False

        self.current_save_path = path
        self.last_repair: dict[str, int] = {}
        try:
            text, kind = decode_sii_file(path)
        except SiiDecodeError as exc:
            self.last_error = str(exc)
            self.is_encrypted = True
            self.save_format = ""
            return False
        # Old builds could write relative accessory paths and slot-less
        # status-1 garages; both make the game abort in the garage menu.
        # Repair them before any UI reads the save, keeping the backup-first
        # write path and the original backup name intact.
        repaired = False
        try:
            from save_tools import repair_crash_risks
            fixed, changes = repair_crash_risks(text)
            # Only pay for the full-save validator when something actually
            # needs repairing.  On a clean save it just scanned 20 MB twice.
            if any(changes.values()):
                repair_backup = f".sii.before-repair-{time.time_ns()}.bak"
                from save_tools import validate_save_edit
                valid, _reason = validate_save_edit(text, fixed)
                if valid and self._write_edited_content(
                        fixed, backup_suffix=repair_backup):
                    self.last_repair = changes
                    text = fixed
                    repaired = True
        except Exception:
            # A repair must never prevent the user from opening a save.
            pass
        self.is_encrypted = False if repaired else kind == "encrypted-text"
        self.save_format = "text" if repaired else kind
        self._set_content(text)
        return True

    def _is_encrypted(self, data: bytes) -> bool:
        """True for any save that is not immediately readable text."""
        if data.startswith((b"SiiNunit", b"\xef\xbb\xbfSiiNunit")):
            return False
        return True

    def _decrypt_sii(self, data: bytes) -> Optional[str]:
        """Compatibility wrapper around the shared SII decoder."""
        from sii_decode import decode_sii
        try:
            text, _kind = decode_sii(data)
            return text
        except SiiDecodeError:
            self.last_error = "Не удалось расшифровать сохранение"
            return None

    # ─── Parsed save index ───────────────────────────────────────────────────

    @staticmethod
    def _scan_units_uncached(lines: list[str]) -> list[dict]:
        """Find every SII unit block and its line span, including nested ones."""
        units: list[dict] = []
        stack: list[tuple[dict, int]] = []
        depth = 0
        strip_quotes = re.compile(r'"(?:\\.|[^"\\])*"').sub
        header = re.compile(r'\s*([A-Za-z_][\w]*(?:\.[\w]+)*)\s*:\s*([\w.]+)\s*\{')
        for i, line in enumerate(lines):
            clean = strip_quotes('""', line).split("//")[0]
            match = header.match(line)
            if match and "{" in clean:
                stack.append(({"type": match.group(1), "id": match.group(2),
                               "start": i}, depth))
            depth += clean.count("{") - clean.count("}")
            while stack and depth <= stack[-1][1]:
                item, _base = stack.pop()
                item["end"] = i
                units.append(item)
            depth = max(0, depth)
        return units

    def _ensure_parsed(self) -> Optional[_ParsedSave]:
        content = self.current_content
        if not content:
            return None
        if self._parsed is not None and self._parsed.content is content:
            return self._parsed

        lines = content.splitlines(keepends=True)
        units = self._scan_units_uncached(lines)
        accessory_paths: dict[str, str] = {}
        primary_paths: dict[str, str] = {}
        data_path_re = re.compile(r'^\s*data_path:\s*"([^"]+)"', re.MULTILINE)
        accessory_ref_re = re.compile(r'^\s*accessories\[\d+\]:\s*([\w.]+)', re.MULTILINE)

        for unit in units:
            block = "".join(lines[unit["start"]:unit["end"] + 1])
            match = data_path_re.search(block)
            if match:
                accessory_paths[unit["id"]] = match.group(1)

        for unit in units:
            if unit["type"] not in ("vehicle", "trailer"):
                continue
            block = "".join(lines[unit["start"]:unit["end"] + 1])
            refs = accessory_ref_re.findall(block)
            paths = [accessory_paths[ref] for ref in refs if ref in accessory_paths]
            primary = next((p for p in paths if p.endswith("/data.sii")), None)
            if primary is None and paths:
                primary = paths[0]
            if primary:
                primary_paths[unit["id"]] = primary

        # A game.sii also contains every used-truck offer sitting in a dealer.
        # Those units have wear fields too, so parsing all of them makes an
        # empty profile look like it owns 18 trucks.  Only units owned by the
        # player (player arrays / garage slots) are real fleet vehicles.
        vehicle_ids = {u["id"] for u in units if u["type"] in ("vehicle", "trailer")}
        driver_ids = {u["id"] for u in units if u["type"] == "driver"}
        owned_ids: set[str] = set()
        owned_driver_ids: set[str] = set()
        has_owner_unit = False
        ref_re = re.compile(r'^\s*([A-Za-z_][\w]*)(?:\[\d+\])?:\s*([\w.]+)', re.M)
        for unit in units:
            if unit["type"] not in ("player", "garage", "player_vehicles"):
                continue
            has_owner_unit = True
            block = "".join(lines[unit["start"]:unit["end"] + 1])
            keys = ("trucks", "cars", "buses", "trailers", "vehicles"
                    ) if unit["type"] in ("player", "garage") else ("vehicle", "trailer")
            for key, value in ref_re.findall(block):
                if key not in keys or value == "null":
                    continue
                if value in vehicle_ids:
                    owned_ids.add(value)
                elif value in driver_ids and key == "drivers":
                    owned_driver_ids.add(value)
            if unit["type"] == "player":
                for key, value in ref_re.findall(block):
                    if key == "drivers" and value in driver_ids:
                        owned_driver_ids.add(value)
        if not has_owner_unit:
            # No player/garage unit at all: a simple save may still list its
            # vehicles directly.  Dealer offer units are not property even in
            # that case, so never count units referenced by an "offer" unit.
            offer_references: set[str] = set()
            offer_ref_re = re.compile(
                r'\b(truck|trailer|vehicle|car):\s*([\w.]+)', re.M)
            for unit in units:
                if "offer" not in unit["type"].lower():
                    continue
                block = "".join(lines[unit["start"]:unit["end"] + 1])
                for key, value in offer_ref_re.findall(block):
                    if value in vehicle_ids:
                        offer_references.add(value)
            owned_ids = vehicle_ids - offer_references
            owned_driver_ids = set(driver_ids)

        self._parsed = _ParsedSave(content, lines, units,
                                   accessory_paths, primary_paths,
                                   owned_ids, owned_driver_ids,
                                   has_owner_unit)
        return self._parsed

    def _scan_units(self) -> list[dict]:
        parsed = self._ensure_parsed()
        return parsed.units if parsed else []

    def owned_vehicle_ids(self) -> set[str]:
        parsed = self._ensure_parsed()
        return set(parsed.owned_ids) if parsed else set()

    def owned_car_bus_ids(self) -> set[str]:
        """Unit ids the player owns specifically as cars/buses (not trucks)."""
        parsed = self._ensure_parsed()
        if parsed is None:
            return set()
        found: set[str] = set()
        ref_re = re.compile(
            r'^\s*(cars|buses)(?:\[\d+\])?:\s*([\w.]+)', re.M)
        for unit in parsed.units:
            if unit["type"] not in ("player", "garage"):
                continue
            block = "".join(parsed.lines[unit["start"]:unit["end"] + 1])
            for _key, value in ref_re.findall(block):
                if value != "null":
                    found.add(value)
        return found & parsed.owned_ids

    def owned_driver_ids(self) -> set[str]:
        parsed = self._ensure_parsed()
        return set(parsed.owned_driver_ids) if parsed else set()

    def find_map_reference(self, exclude_path: Optional[str] = None
                           ) -> tuple[list[str], str]:
        """Merge discovery from every local save as a mod-aware template.

        Decoding a 10-20 MB save is CPU/IO heavy, so all saves are read by a
        small thread pool.  Results are cached against file size/mtime and are
        invalidated whenever this app writes a save or switches game.
        """
        jobs: list[Path] = []
        for profile_id, _name in self.get_profiles():
            for path, _display in self.get_saves(profile_id):
                if exclude_path and str(path) == str(exclude_path):
                    continue
                jobs.append(Path(path))

        signature: list[tuple[str, int, int]] = []
        readable: list[Path] = []
        for path in jobs:
            try:
                stat = path.stat()
                signature.append((str(path), stat.st_mtime_ns, stat.st_size))
            except OSError:
                signature.append((str(path), -1, -1))
                continue
            readable.append(path)

        key = (self.game, str(self.ets2_docs_path or ""), str(exclude_path or ""))
        with self._map_reference_lock:
            cached = self._map_reference_cache.get(key)
            if cached and cached[0] == tuple(signature):
                return list(cached[1]), cached[2]

        workers = min(8, max(2, os.cpu_count() or 2), max(1, len(readable)))
        decoded: list[tuple[list[str], str]] = []
        if readable and workers > 1:
            try:
                with ProcessPoolExecutor(max_workers=workers) as pool:
                    decoded = list(pool.map(_discovery_from_save,
                                            [str(path) for path in readable]))
            except Exception:
                decoded = []
        if not decoded:
            decoded = [_discovery_from_save(str(path)) for path in readable]

        merged: list[str] = []
        seen: set[str] = set()
        best_count = 0
        best_path = ""
        for items, path in decoded:
            if len(items) > best_count:
                best_count, best_path = len(items), path
            for item in items:
                if item not in seen:
                    seen.add(item)
                    merged.append(item)

        with self._map_reference_lock:
            self._map_reference_cache[key] = (tuple(signature), merged, best_path)
        return list(merged), best_path

    @staticmethod
    def _pretty_model(raw: str) -> str:
        chunks = [c for c in raw.replace(".", " ").replace("_", " ").split() if c]
        pretty: list[str] = []
        for chunk in chunks:
            spaced = re.sub(r'(?<=[A-Za-z])(?=\d)', ' ', chunk)
            for part in spaced.split():
                is_acronym = (part.isalpha() and len(part) <= 4
                              and not any(v in part.lower() for v in "aeiouy"))
                has_short_code = (any(c.isdigit() for c in part) and len(part) <= 5)
                if is_acronym or has_short_code:
                    pretty.append(part.upper())
                else:
                    pretty.append(part[:1].upper() + part[1:])
        return " ".join(pretty)

    @classmethod
    def _label_from_data_path(cls, path: str, is_trailer: bool) -> str:
        tail = path.split("/def/vehicle/", 1)[-1]
        parts = [p for p in tail.split("/") if p]
        category = parts[0] if parts else ""
        model = parts[1] if len(parts) > 1 and category in (
            "truck", "bus", "car", "trailer", "trailer_owned") else (parts[0] if parts else "")
        chunks = [c for c in model.replace(".", " ").replace("_", " ").split() if c]
        if not chunks:
            return "Прицеп" if is_trailer else "Транспорт"
        brand = _BRAND_NAMES.get(chunks[0].lower())
        if brand is None:
            brand = cls._pretty_model(chunks[0])
        name = " ".join([brand] + [cls._pretty_model(c) for c in chunks[1:]])
        if is_trailer:
            return "Прицеп " + name
        if category == "bus":
            return "Автобус " + name
        if category == "car":
            return "Авто " + name
        return name

    def _label_for_unit(self, unit: dict, parsed: _ParsedSave,
                        block: str, is_trailer: bool) -> str:
        path = parsed.primary_paths.get(unit["id"], "")
        if path:
            return self._label_from_data_path(path, is_trailer)
        match = re.search(r'\btype:\s*"?([\w.]+)"?', block)
        raw = match.group(1) if match else unit["id"]
        parts = [p for p in raw.replace(".", " ").replace("_", " ").split() if p]
        while parts and parts[0].lower() in ("vehicle", "trailer", "truck"):
            parts.pop(0)
        name = self._pretty_model(" ".join(parts)) or self._pretty_model(
            unit["id"].split(".")[-1])
        if is_trailer:
            return "Прицеп " + name
        return name or "Транспорт"

    # ─── Individual vehicles ─────────────────────────────────────────────────

    def read_vehicles(self) -> list[VehicleState]:
        """Read every truck/bus/car and every trailer with its wear fields."""
        parsed = self._ensure_parsed()
        if parsed is None:
            return []
        if self._vehicles_cache is not None and self._vehicles_content is parsed.content:
            return list(self._vehicles_cache)

        vehicles: list[VehicleState] = []
        for unit in parsed.units:
            # Real SCS saves use "vehicle" for trucks/cars and "trailer" for
            # trailers.  Other unit types merely mention trailers in refs.
            if unit["type"] not in ("vehicle", "trailer"):
                continue
            if unit["id"] not in parsed.owned_ids:
                continue
            block = "".join(parsed.lines[unit["start"]:unit["end"] + 1])
            wears: dict[str, float] = {}
            for field in ALL_WEAR_FIELDS:
                if field in ARRAY_WEAR_FIELDS:
                    values = [parse_sii_number(v) for v in re.findall(
                        rf'{FIELD_PREFIX}{field}\[\d+\]:\s*({SII_VALUE})', block)]
                    if values:
                        wears[field] = min(1.0, max(0.0, max(values)))
                    continue
                m = re.search(rf'{FIELD_PREFIX}{field}:\s*({SII_VALUE})', block)
                if m:
                    wears[field] = min(1.0, max(0.0, parse_sii_number(m.group(1))))
            if not wears:
                continue

            path = parsed.primary_paths.get(unit["id"], "")
            is_trailer = unit["type"] == "trailer" or "trailer" in path.lower()
            label = self._label_for_unit(unit, parsed, block, is_trailer)
            fuel_match = FUEL_RE.search(block)
            fuel = (min(1.0, max(0.0, parse_sii_number(fuel_match.group("value"))))
                    if fuel_match else 0.0)
            vehicles.append(VehicleState(
                unit_id=unit["id"],
                unit_type=unit["type"],
                label=label,
                is_truck=not is_trailer,
                is_trailer=is_trailer,
                wears=wears,
                fuel=fuel,
            ))

        vehicles.sort(key=lambda v: (1 if v.is_trailer else 0, v.label.lower()))
        self._vehicles_content = parsed.content
        self._vehicles_cache = vehicles
        return list(vehicles)

    # ─── Truck State Reading ─────────────────────────────────────────────────

    def read_truck_state(self) -> Optional[TruckState]:
        """Parse truck wear values from loaded save content."""
        if not self.current_content:
            return None

        state = TruckState()

        m = re.search(r'current_truck:\s*"([^"]+)"', self.current_content)
        if not m:
            m = re.search(r'current_truck:\s*([\w.]+)', self.current_content)
        if m:
            state.model = (m.group(1)
                           .replace("vehicle.vehicle.", "")
                           .replace("vehicle.", "")
                           .replace("truck.", "")
                           .replace(".", " ").title())

        for field in WEAR_FIELDS:
            pattern = rf'{FIELD_PREFIX}{field}:\s*({NUMBER})'
            m = re.search(pattern, self.current_content)
            if m and hasattr(state, field):
                setattr(state, field, min(1.0, max(0.0, float(m.group(1)))))

        m = re.search(r'odometer:\s*(' + NUMBER + r')', self.current_content)
        if m:
            state.odometer_km = float(m.group(1))

        return state

    # ─── Repair ──────────────────────────────────────────────────────────────

    def _write_edited_content(self, content: str,
                              backup_suffix: str = ".sii.bak") -> bool:
        """Back up, write plain-text SII, and keep every cache in sync."""
        if not self.current_save_path:
            self.last_error = "Файл сохранения не загружен"
            return False
        backup = self.current_save_path.with_suffix(backup_suffix)
        try:
            shutil.copy2(self.current_save_path, backup)
            from save_tools import write_text_raw
            write_text_raw(self.current_save_path, content)
            remember_sii_file(self.current_save_path, content, "text")
            self._set_content(content)
            with self._map_reference_lock:
                self._map_reference_cache.clear()
            self.is_encrypted = False
            self.save_format = "text"
            self._backup_name = backup.name
            self._trim_backups()
            return True
        except Exception as exc:
            self.last_error = f"Ошибка записи файла: {exc}"
            try:
                shutil.copy2(backup, self.current_save_path)
            except Exception:
                pass
            return False

    def _trim_backups(self):
        """Keep only the newest repair backups; never touch the main .sii.bak."""
        if not self.current_save_path:
            return
        try:
            keep = max(1, min(50, int(getattr(self, "backup_retention", 10))))
            pattern = self.current_save_path.name + ".before-repair-*.bak"
            backups = sorted(
                self.current_save_path.parent.glob(pattern),
                key=lambda item: item.stat().st_mtime_ns, reverse=True)
            for stale in backups[keep:]:
                stale.unlink()
        except Exception:
            pass

    def repair_vehicle(self, unit_id: str, refuel: bool = False) -> tuple[bool, str]:
        """Repair ONE vehicle unit only, leaving every other vehicle untouched."""
        if not self.current_content or not self.current_save_path:
            return False, "Файл сохранения не загружен"

        parsed = self._ensure_parsed()
        if parsed is None:
            return False, "Файл сохранения не загружен"
        unit = next((u for u in parsed.units if u["id"] == unit_id), None)
        if unit is None:
            return False, f"Машина «{unit_id}» не найдена в сохранении"

        block_lines = parsed.lines[unit["start"]:unit["end"] + 1]
        block = "".join(block_lines)
        label = self._label_for_unit(
            unit, parsed, block, unit["type"] == "trailer")

        changed = 0
        new_lines: list[str] = []
        for line in block_lines:
            line, count = WEAR_VALUE_RE.subn(_zero_wear, line)
            changed += count
            if refuel:
                line, count = FUEL_RE.subn(lambda m: m.group("prefix") + "1", line)
                changed += count
            new_lines.append(line)

        content = (self.current_content[:self._line_offset(parsed, unit["start"])] +
                   "".join(new_lines) +
                   self.current_content[self._line_offset(parsed, unit["end"] + 1):])

        if not self._write_edited_content(content):
            return False, self.last_error
        extra = " + заправка" if refuel else ""
        return True, (f"«{label}» починена{extra}: сброшено {changed} значений.\n"
                      f"Бэкап: {self._backup_name}")

    @staticmethod
    def _line_offset(parsed: _ParsedSave, line_index: int) -> int:
        return sum(len(line) for line in parsed.lines[:line_index])

    def repair_truck(self, unit_id: Optional[str] = None,
                     refuel: bool = False) -> tuple[bool, str]:
        """Repair one vehicle by id, or every vehicle/trailer when id is None."""
        if unit_id is not None:
            return self.repair_vehicle(unit_id, refuel)

        if not self.current_content or not self.current_save_path:
            return False, "Файл сохранения не загружен"

        parsed = self._ensure_parsed()
        if parsed is None:
            return False, "Файл сохранения не загружен"
        content = self.current_content
        repaired_count = 0
        owned_units = [u for u in parsed.units
                       if u["type"] in ("vehicle", "trailer")
                       and u["id"] in parsed.owned_ids]
        if not parsed.has_owner_unit and not owned_units:
            # Simple saves (and unit tests) can put wear fields directly in the
            # root block, without any vehicle unit to scope the edit to.
            content, repaired_count = WEAR_VALUE_RE.subn(_zero_wear, content)
        # Dealer "used truck offers" carry wear fields too.  Repair only the
        # units the player actually owns, from newest line to oldest so cached
        # offsets cannot shift.
        for unit in sorted(owned_units, key=lambda u: u["start"], reverse=True):
            start = self._line_offset(parsed, unit["start"])
            end = self._line_offset(parsed, unit["end"] + 1)
            block, count = WEAR_VALUE_RE.subn(_zero_wear, content[start:end])
            if count:
                content = content[:start] + block + content[end:]
                repaired_count += count
        if repaired_count == 0:
            return False, "Поля износа не найдены в файле сохранения"

        if not self._write_edited_content(content):
            return False, self.last_error
        return True, (f"Починено! Сброшено {repaired_count} значений износа.\n"
                      f"Бэкап: {self._backup_name}")

    def write_content(self, content: str, backup_suffix: str = ".sii.bak") -> tuple[bool, str]:
        """Write edited save text with a backup, keeping current_content in sync."""
        if not self.current_save_path:
            return False, "Сохранение не загружено"
        if self.current_content:
            from save_tools import validate_save_edit
            valid, reason = validate_save_edit(self.current_content, content)
            if not valid:
                self.last_error = reason
                return False, reason
        if not self._write_edited_content(content):
            return False, self.last_error
        return True, f"Готово. Бэкап: {self._backup_name}"

    def enable_plaintext_saves(self) -> tuple[bool, str]:
        """Set g_save_format 2 in config.cfg (not required for the tool now)."""
        if not self.ets2_docs_path:
            return False, "Папка игры не найдена"

        config_path = self.ets2_docs_path / "config.cfg"
        if not config_path.exists():
            return False, "config.cfg не найден"

        shutil.copy2(config_path, config_path.with_suffix(".cfg.bak"))

        try:
            content = config_path.read_text(encoding="utf-8", errors="ignore")
            pattern = r'^[ \t]*;?[ \t]*uset[ \t]+g_save_format[ \t]+"[^"]*"[ \t]*$'
            new_line = 'uset g_save_format "2"'
            if re.search(pattern, content, flags=re.MULTILINE):
                content = re.sub(pattern, new_line, content, flags=re.MULTILINE)
            else:
                content = content.rstrip("\r\n") + "\n" + new_line + "\n"

            from save_tools import write_text_raw
            write_text_raw(config_path, content)
            return True, ("g_save_format успешно изменён на \"2\". "
                          "Приложение также умеет читать зашифрованные сохранения.")
        except Exception as exc:
            return False, f"Ошибка: {exc}"
