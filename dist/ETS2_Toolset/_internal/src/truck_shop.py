"""Safe, text-only "buy all trucks" save editing.

Nothing here guesses memory offsets or writes binary save structures.  The
input is already-decoded SII text; the output is validated text that the normal
SaveManager backup/write path can apply.

The first version is deliberately conservative:

* truck models are added only when the save already contains a complete
  template (owned truck or dealer offer) that can be cloned;
* accessories are upgraded one-for-one only when the installed game's own
  definitions are present and the resulting set passes compatibility checks;
* dealer offers stay untouched;
* a truck is placed only into an existing free garage slot;
* money is not deducted.
"""

from __future__ import annotations

import hashlib
import os
import pickle
import posixpath
import re
import struct
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

import save_tools

_UNIT_HEADER = re.compile(
    r'^\s*([A-Za-z_][\w]*(?:\.[\w]+)*)\s*:\s*([\w.]+)\s*\{', re.M)
_DATA_PATH = re.compile(r'^\s*data_path:\s*"([^"]+)"', re.M)
_ACCESSORY_TYPES = {
    "vehicle_accessory", "vehicle_addon_accessory", "vehicle_wheel_accessory",
    "vehicle_paint_job_accessory", "vehicle_drv_plate_accessory",
}
_WHEEL_DIRS = {
    "f_tire", "r_tire", "f_hub", "r_hub", "f_disc", "r_disc",
    "f_nuts", "r_nuts", "f_cover", "r_cover",
}
_CORE_DIRS = {
    "chassis", "cabin", "engine", "transmission", "interior",
    "head_light", "paint_job", "mirror",
}
# Slots that define how strong a truck actually is.  Everything else is an
# addon and must never outrank the engine when a configuration is assembled.
# Cabins come before chassis: SCS marks long chassis incompatible with a day
# cabin, so picking chassis first would freeze the truck in the base config.
_POWER_SLOTS = ("engine", "cabin", "chassis", "transmission", "interior",
                "head_light", "paint_job")
_WHEEL_OFFSETS = (0, 2)
_SPEC_KEYS = ("torque", "power", "hp", "horsepower", "max_torque", "max_power")
_CATALOG_LOCK = threading.Lock()
_CATALOG_CACHE: dict[tuple, "TruckCatalog"] = {}
_CATALOG_VERSION = 6
_CATALOG_CACHE_ENABLED = True


def set_catalog_cache_enabled(enabled: bool):
    """Disable on-disk/in-memory catalog reuse; rebuilding stays deterministic."""
    global _CATALOG_CACHE_ENABLED, _CATALOG_CACHE
    _CATALOG_CACHE_ENABLED = bool(enabled)
    if not _CATALOG_CACHE_ENABLED:
        with _CATALOG_LOCK:
            _CATALOG_CACHE.clear()


def _preview_model_key(basename: str, models: dict[str, str]) -> str | None:
    """Map a preview file name (``kenworth_t680``) to a catalog model key."""
    candidate = basename.replace("_", ".")
    while candidate not in models and "." in candidate:
        head, tail = candidate.rsplit(".", 1)
        # Only drop short variant suffixes (lonestar_a, lt_b, ...), never a
        # meaningful model number such as cascadia2019 or t680_2022.
        if len(tail) > 2 or not tail.isalpha():
            break
        candidate = head
    return candidate if candidate in models else None


def _catalog_cache_path(signature: tuple) -> Path:
    base = (Path(sys.executable).parent if getattr(sys, "frozen", False)
            else Path(__file__).resolve().parent)
    key = hashlib.sha1(repr(signature).encode("utf-8")).hexdigest()[:20]
    return base / ".truck_catalog" / f"{key}.pkl"


def _load_cached_catalog(signature: tuple) -> "TruckCatalog | None":
    path = _catalog_cache_path(signature)
    try:
        with path.open("rb") as handle:
            version, catalog = pickle.load(handle)
        if version == _CATALOG_VERSION and catalog.signature == signature:
            return catalog
    except Exception:
        pass
    return None


def _save_cached_catalog(signature: tuple, catalog: "TruckCatalog") -> None:
    path = _catalog_cache_path(signature)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        temporary = path.with_suffix(".tmp")
        with temporary.open("wb") as handle:
            pickle.dump((_CATALOG_VERSION, catalog), handle,
                        protocol=pickle.HIGHEST_PROTOCOL)
        temporary.replace(path)
    except Exception:
        pass


# ─── Game definition catalog ─────────────────────────────────────────────────

@dataclass
class Definition:
    path: str
    unit_type: str
    unit_id: str
    values: dict[str, str]
    arrays: dict[str, list[str]]

    @property
    def price(self) -> int:
        try:
            return int(float(self.values.get("price", "0")))
        except (TypeError, ValueError):
            return 0

    @property
    def unlock(self) -> int:
        try:
            return int(float(self.values.get("unlock", "0")))
        except (TypeError, ValueError):
            return 0

    @property
    def score(self) -> tuple[int, int, str]:
        return (self.unlock, self.price, self.path)

    @property
    def spec(self) -> int:
        """Best documented power/torque number, or 0 when the def omits it."""
        best = 0
        for key in _SPEC_KEYS:
            raw = self.values.get(key)
            if raw is None:
                continue
            try:
                best = max(best, int(float(raw)))
            except (TypeError, ValueError):
                continue
        return best

    @property
    def power_score(self) -> tuple[int, int, int, str]:
        """Rank parts by real capability first, then price/unlock/path.

        SCS definitions price engines by output, so price is a useful tie
        breaker for chassis/cabin/transmission where no numeric spec exists.
        """
        return (self.spec, self.price, self.unlock, self.path)

    @property
    def group(self) -> tuple[str, ...]:
        return AccItem("", self.unit_type, self.path).group

    @property
    def group_base(self) -> tuple[str, ...]:
        group = self.group
        return group[:2] if group and group[0] == "wheel" else group


@dataclass
class TruckCatalog:
    game: str
    root: Path
    defs: dict[str, Definition] = field(default_factory=dict)
    models: dict[str, str] = field(default_factory=dict)  # model -> data path
    previews: dict[str, str] = field(default_factory=dict)  # model -> preview SII
    paths: set[str] = field(default_factory=set)
    signature: tuple = ()

    def defs_for_model(self, model: str) -> list[Definition]:
        prefix = f"def/vehicle/truck/{model}/"
        return [d for path, d in self.defs.items() if path.startswith(prefix)]

    def defs_in_dir(self, directory: str, unit_type: str = "") -> list[Definition]:
        prefix = directory.rstrip("/") + "/"
        return [d for path, d in self.defs.items()
                if path.startswith(prefix) and "/" not in path[len(prefix):]
                and (not unit_type or d.unit_type == unit_type)]

    @classmethod
    def from_install(cls, game: str, exe_path: str | os.PathLike[str] | None) -> "TruckCatalog":
        exe = Path(exe_path) if exe_path else None
        if exe is None:
            raise RuntimeError("Игра не найдена — неоткуда взять каталог грузовиков")
        root = exe.parents[2] if exe.parent.name == "win_x64" else exe.parent
        if not root.is_dir():
            raise RuntimeError(f"Папка игры не найдена: {root}")
        archives = sorted(root.glob("*.scs"))
        archives += sorted((root / "dlc").glob("*.scs")) if (root / "dlc").is_dir() else []
        signature = (
            game, str(root).lower(),
            tuple((a.name, a.stat().st_size, int(a.stat().st_mtime))
                  for a in archives if a.is_file()),
        )
        with _CATALOG_LOCK:
            if _CATALOG_CACHE_ENABLED:
                cached = _CATALOG_CACHE.get(signature)
                if cached is not None:
                    return cached
                cached = _load_cached_catalog(signature)
                if cached is not None:
                    _CATALOG_CACHE[signature] = cached
                    return cached
            catalog = cls._build(game, root, archives, signature)
            if _CATALOG_CACHE_ENABLED:
                _save_cached_catalog(signature, catalog)
                _CATALOG_CACHE[signature] = catalog
            return catalog

    @classmethod
    def _build(cls, game: str, root: Path, archives: list[Path],
               signature: tuple) -> "TruckCatalog":
        from scs_archive import ScsArchive

        catalog = cls(game=game, root=root, signature=signature)
        model_paths: dict[str, str] = {}
        preview_paths: dict[str, str] = {}
        preview_texts: dict[str, str] = {}
        archive_of: dict[str, Path] = {}
        for archive_path in archives:
            try:
                archive = ScsArchive(archive_path)
            except Exception:
                continue
            try:
                for path in archive.paths:
                    normal = path.lstrip("/")
                    archive_of.setdefault(normal, archive_path)
                    catalog.paths.add(normal)
                    match = re.match(
                        r"^def/vehicle/truck/([^/]+)/data\.sii$", normal)
                    if match:
                        model_paths.setdefault(match.group(1), normal)
                    preview = re.match(
                        r"^def/initial_save/preview/([^/]+)\.sui$", normal)
                    if preview:
                        preview_paths.setdefault(preview.group(1), normal)
            finally:
                archive.close()

        needed: set[str] = set(model_paths.values())
        needed.update(preview_paths.values())
        for model, data_path in model_paths.items():
            prefix = data_path.rsplit("/", 1)[0] + "/"
            needed.update(p for p in catalog.paths if p.startswith(prefix))
        for wheel_dir in _WHEEL_DIRS:
            needed.update(p for p in catalog.paths
                          if p.startswith(f"def/vehicle/{wheel_dir}/"))

        open_archives: dict[Path, object] = {}
        try:
            for path in sorted(needed):
                archive_path = archive_of.get(path)
                if archive_path is None:
                    continue
                archive = open_archives.get(archive_path)
                if archive is None:
                    try:
                        archive = ScsArchive(archive_path)
                    except Exception:
                        continue
                    open_archives[archive_path] = archive
                try:
                    raw = archive.read(path)
                except Exception:
                    continue
                text = _decode_definition(raw)
                if text is None:
                    continue
                text = _expand_includes(text, path, archive, catalog.paths)
                definition = _parse_definition(text, path)
                if definition is not None:
                    catalog.defs[path] = definition
                preview = re.match(
                    r"^def/initial_save/preview/([^/]+)\.sui$", path)
                if preview:
                    preview_texts[preview.group(1)] = text
        finally:
            for archive in open_archives.values():
                try:
                    archive.close()
                except Exception:
                    pass
        catalog.models = model_paths
        for basename, text in preview_texts.items():
            model = _preview_model_key(basename, model_paths)
            if model:
                catalog.previews.setdefault(model, text)
        return catalog


def _decode_definition(raw: bytes) -> str | None:
    if not raw:
        return None
    head = raw[:4096].lstrip()
    if head.startswith(b"SiiNunit") or head.startswith(b"siiNunit"):
        return raw.decode("utf-8", "replace")
    # Game preview files are plain SII without a SiiNunit wrapper.  They start
    # with a unit header such as ``vehicle: start.truck`` followed by a brace.
    try:
        plain = raw.decode("utf-8")
        if re.match(r"^[\w.]+\s*:\s*[\w.]+\s*\{", plain.lstrip("\ufeff")):
            return plain
    except UnicodeDecodeError:
        pass
    try:
        from sii_decode import decode_sii, SiiDecodeError
        text, _kind = decode_sii(raw)
        return text
    except Exception:
        return None


def _expand_includes(text: str, path: str, archive, paths: set[str],
                     depth: int = 0) -> str:
    if depth > 4 or "@include" not in text:
        return text

    def replace(match: re.Match[str]) -> str:
        name = match.group(1).lstrip("/")
        candidates = [name]
        if not name.startswith("def/"):
            candidates.insert(0, posixpath.normpath(
                posixpath.join(posixpath.dirname(path), name)))
        for candidate in candidates:
            if candidate not in paths:
                continue
            try:
                raw = archive.read(candidate)
            except Exception:
                continue
            child = _decode_definition(raw)
            if child is None:
                continue
            return _expand_includes(child, candidate, archive, paths, depth + 1)
        return ""

    return re.sub(r'@include\s+"([^"]+)"', replace, text)


def _parse_definition(text: str, path: str) -> Definition | None:
    header = re.search(
        r'^\s*([A-Za-z_][\w.]*)\s*:\s*([\w.]+)\s*\{?\s*$', text, re.M)
    if header is None:
        return None
    values: dict[str, str] = {}
    arrays: dict[str, list[str]] = {}
    for match in re.finditer(
            r'^\s*([A-Za-z_]\w*)\s*\[\s*\]\s*:\s*(?:"([^"]*)"|(\S+))', text, re.M):
        arrays.setdefault(match.group(1), []).append(match.group(2) or match.group(3) or "")
    for match in re.finditer(
            r'^\s*([A-Za-z_]\w*)\s*:\s*(?:"([^"]*)"|(\S+))', text, re.M):
        key = match.group(1)
        if key in arrays or key in values:
            continue
        values[key] = match.group(2) if match.group(2) is not None else match.group(3)
    return Definition(path, match_group(header, 1), match_group(header, 2),
                      values, arrays)


def match_group(match: re.Match[str], index: int) -> str:
    return match.group(index)


_SAVE_TYPE_BY_DEF = {
    "accessory_truck_data": "vehicle_accessory",
    "accessory_engine_data": "vehicle_accessory",
    "accessory_transmission_data": "vehicle_accessory",
    "accessory_cabin_data": "vehicle_accessory",
    "accessory_chassis_data": "vehicle_accessory",
    "accessory_interior_data": "vehicle_accessory",
    "accessory_head_lights_data": "vehicle_accessory",
    "accessory_rim_data": "vehicle_wheel_accessory",
    "accessory_wheel_data": "vehicle_wheel_accessory",
    "accessory_paint_job_data": "vehicle_paint_job_accessory",
    "simple_paint_job_data": "vehicle_paint_job_accessory",
}


def _definition_save_type(definition: Definition) -> str:
    """Map a definition's unit type to the unit type used inside a save."""
    path = definition.path
    if "/accessory/codrv_plate/" in path or "/accessory/drv_plate/" in path:
        return "vehicle_drv_plate_accessory"
    if definition.unit_type in _SAVE_TYPE_BY_DEF:
        return _SAVE_TYPE_BY_DEF[definition.unit_type]
    if definition.unit_type.startswith("accessory_addon"):
        return "vehicle_addon_accessory"
    return definition.unit_type


# ─── SII helpers ─────────────────────────────────────────────────────────────

def _scan_units(text: str) -> list[dict]:
    return save_tools._unit_spans(text)


def _lines(text: str) -> list[str]:
    return text.splitlines(keepends=True)


def _block(lines: list[str], unit: dict) -> str:
    return "".join(lines[unit["start"]:unit["end"] + 1])


def _array_items(block: str, key: str) -> list[str]:
    return re.findall(rf'^\s*{re.escape(key)}\s*\[\d+\]\s*:\s*([^\r\n]+)',
                      block, re.M)


def _replace_array(block: str, key: str, values: list[str]) -> str:
    lines = block.splitlines(keepends=True)
    scalar = re.compile(rf'^\s*{re.escape(key)}\s*:\s*\d+\s*(?:[^\r\n]*)$')
    indexed = re.compile(rf'^\s*{re.escape(key)}\s*\[\d+\]\s*:')
    start = next((i for i, line in enumerate(lines) if scalar.match(line)), None)
    if start is None:
        raise ValueError(f"в блоке нет массива {key}")
    stop = start + 1
    while stop < len(lines) and indexed.match(lines[stop]):
        stop += 1
    indent = re.match(r"^(\s*)", lines[start]).group(1)
    newline = "\r\n" if lines[start].endswith("\r\n") else "\n"
    replacement = [f"{indent}{key}: {len(values)}{newline}"]
    replacement += [f"{indent}{key}[{i}]: {value}{newline}"
                    for i, value in enumerate(values)]
    lines[start:stop] = replacement
    return "".join(lines)


def _set_array_item(block: str, key: str, index: int, value: str) -> str:
    lines = block.splitlines(keepends=True)
    pattern = re.compile(rf'^(\s*{re.escape(key)}\s*\[){index}(\]\s*:\s*)([^\r\n]+)')
    for i, line in enumerate(lines):
        match = pattern.match(line)
        if match:
            newline = "\r\n" if line.endswith("\r\n") else "\n"
            lines[i] = f"{match.group(1)}{index}{match.group(2)}{value}{newline}"
            return "".join(lines)
    raise ValueError(f"в блоке нет элемента {key}[{index}]")


def _newline_of(text: str) -> str:
    return "\r\n" if "\r\n" in text[:4096] else "\n"


def _first_line_id(lines: list[str]) -> str | None:
    match = re.search(r"\b_?nameless\.[0-9A-Fa-f]+", "".join(lines[:2]))
    return match.group(0) if match else None


_MODEL_DISPLAY_NAMES = {
    "intnational": "International",
    "international": "International",
    "westernstar": "Western Star",
    "western_star": "Western Star",
    "man": "MAN",
    "daf": "DAF",
    "vw": "Volkswagen",
    "mercedes": "Mercedes-Benz",
    "mercedesbenz": "Mercedes-Benz",
}


def model_display_name(model: str) -> str:
    """Readable card title from a catalog model token."""
    parts = [part for part in str(model).split(".") if part]
    if not parts:
        return "Грузовик"
    brand = _MODEL_DISPLAY_NAMES.get(parts[0].lower(), parts[0].capitalize())
    rest = " ".join(part.capitalize() for part in parts[1:])
    return f"{brand} {rest}".strip()


@dataclass
class TruckOption:
    model: str
    name: str
    owned: bool
    template: bool

    @property
    def can_buy(self) -> bool:
        return self.template and not self.owned


def _accessory_index(lines: list[str],
                     units: list[dict]) -> tuple[dict[str, str], dict[str, dict]]:
    paths: dict[str, str] = {}
    found: dict[str, dict] = {}
    for unit in units:
        if unit["type"] not in _ACCESSORY_TYPES:
            continue
        match = _DATA_PATH.search(_block(lines, unit))
        if match:
            paths[unit["id"]] = match.group(1)
            found[unit["id"]] = unit
    return paths, found


def _owned_vehicle_ids(lines: list[str], units: list[dict],
                       by_id: dict[str, dict]) -> set[str]:
    owned: set[str] = set()
    for unit in units:
        if unit["type"] not in ("player", "garage", "player_vehicles"):
            continue
        block = _block(lines, unit)
        keys = ("vehicle", "trailer") if unit["type"] == "player_vehicles" else (
            "trucks", "cars", "buses", "trailers", "vehicles")
        for key, value in re.findall(
                r'^\s*(\w+)(?:\[\d+\])?:\s*([\w.]+)', block, re.M):
            if key in keys and value != "null" and value in by_id:
                owned.add(value)
    return owned


def _vehicle_model(block: str, accessory_paths: dict[str, str]) -> str:
    for ref in _array_items(block, "accessories"):
        path = accessory_paths.get(ref.strip(), "")
        match = re.match(r"^/?def/vehicle/truck/([^/]+)/data\.sii$", path)
        if match:
            return match.group(1)
    return ""


def inventory(text: str, catalog: "TruckCatalog") -> list[TruckOption]:
    """Catalog models with their real ownership state in this save."""
    lines = _lines(text)
    units = _scan_units(text)
    by_id = {unit["id"]: unit for unit in units}
    accessory_paths, _accessories = _accessory_index(lines, units)
    owned_ids = _owned_vehicle_ids(lines, units, by_id)
    owned_models: set[str] = set()
    templates: set[str] = set()
    for unit in units:
        if unit["type"] != "vehicle":
            continue
        block = _block(lines, unit)
        model = _vehicle_model(block, accessory_paths)
        if not model:
            continue
        if unit["id"] in owned_ids:
            owned_models.add(model)
        refs = _array_items(block, "accessories")
        if model in catalog.models and refs and all(
                ref.strip() in accessory_paths for ref in refs):
            templates.add(model)
    return [TruckOption(model, model_display_name(model), model in owned_models,
                        model in templates)
            for model in sorted(catalog.models)]


# ─── Configuration selection ────────────────────────────────────────────────

@dataclass
class AccItem:
    old_id: str
    unit_type: str
    path: str
    slot_name: str = ""
    offset: str = ""
    extra: dict[str, str] = field(default_factory=dict)

    @property
    def group(self) -> tuple[str, ...]:
        path = self.path.lstrip("/")
        parts = path.split("/")
        if len(parts) < 3 or parts[0] != "def" or parts[1] != "vehicle":
            return ("other", path)
        if parts[2] == "truck":
            # def/vehicle/truck/<model>/...
            if len(parts) >= 5 and parts[4] == "accessory":
                return ("acc", parts[5] if len(parts) > 5 else "")
            if len(parts) >= 5 and parts[4] == "codrv_plate":
                return ("plate", "codrv_plate")
            return ("core", parts[4] if len(parts) > 4 else "")
        if parts[2] in _WHEEL_DIRS:
            return ("wheel", parts[2], self.offset)
        return ("common", parts[2])


def _configuration_ids(catalog: TruckCatalog, model: str,
                       items: list[AccItem]) -> set[str]:
    ids = set()
    data_def = catalog.defs.get(catalog.models.get(model, ""))
    if data_def:
        ids.add(data_def.unit_id)
    for item in items:
        definition = catalog.defs.get(item.path.lstrip("/"))
        if definition:
            ids.add(definition.unit_id)
    return ids


_PATTERN_CACHE: dict[str, re.Pattern[str]] = {}


def _compiled_pattern(pattern: str) -> re.Pattern[str] | None:
    pattern = pattern.strip().lstrip("/")
    if not pattern:
        return None
    compiled = _PATTERN_CACHE.get(pattern)
    if compiled is None:
        compiled = re.compile("^" + re.escape(pattern).replace(r"\*", ".*") + "$")
        _PATTERN_CACHE[pattern] = compiled
    return compiled


def _matches_def_pattern(pattern: str, unit_id: str, path: str) -> bool:
    """SCS compatibility lists use wildcards, e.g. ``*.standard.fdisc``."""
    compiled = _compiled_pattern(pattern)
    return bool(compiled and (compiled.match(unit_id) or compiled.match(path)))


def _configuration_valid(catalog: TruckCatalog, model: str,
                         items: list[AccItem]) -> bool:
    selected_ids = _configuration_ids(catalog, model, items)
    selected_paths = {item.path.lstrip("/") for item in items}
    groups = [item.group for item in items]
    if len(set(groups)) != len(groups):
        return False  # one part per slot group; wheel groups include their offset
    for item in items:
        definition = catalog.defs.get(item.path.lstrip("/"))
        if definition is None:
            # Unknown (e.g. mod-provided) parts are preserved as-is; they are
            # never upgraded and never block a known compatible replacement.
            continue
        for conflict in definition.arrays.get("conflict_with", []):
            if any(_matches_def_pattern(conflict, uid, path)
                   for uid in selected_ids for path in selected_paths):
                return False
        suitable = definition.arrays.get("suitable_for", [])
        if suitable and not any(
                _matches_def_pattern(pattern, uid, uid)
                for pattern in suitable for uid in selected_ids):
            if not any(_matches_def_pattern(pattern, path, path)
                       for pattern in suitable for path in selected_paths):
                return False
        # ``defaults``, ``fallback`` and ``overrides`` are game-side fallbacks
        # or forced pairings, not hard compatibility requirements: real saves
        # routinely contain a part with its overridden neighbour still stock.
    return True


_NEW_ITEM_COUNTER = [0]


def _new_item_token() -> str:
    """Unique placeholder for an accessory slot missing from the template."""
    _NEW_ITEM_COUNTER[0] += 1
    return f"__new__{_NEW_ITEM_COUNTER[0]}"


def _definition_item(definition: Definition, old_id: str,
                     offset: str = "", slot_name: str = "",
                     extra: dict[str, str] | None = None) -> AccItem:
    return AccItem(old_id, _definition_save_type(definition),
                   "/" + definition.path.lstrip("/"), slot_name, offset,
                   dict(extra or {}))


def _template_power(catalog: TruckCatalog, model: str,
                    items: list[AccItem]) -> tuple[int, int]:
    """How strong the template itself is: core capability, then part count."""
    core = 0
    for item in items:
        definition = catalog.defs.get(item.path.lstrip("/"))
        if definition is None:
            continue
        if definition.unit_type == "accessory_engine_data":
            core += definition.spec * 100 + definition.price
        elif definition.unit_type in (
                "accessory_chassis_data", "accessory_cabin_data",
                "accessory_transmission_data"):
            core += definition.price
    return core, len(items)


def _upgrade_configuration(catalog: TruckCatalog, model: str,
                           items: list[AccItem]) -> tuple[list[AccItem], int]:
    """Build the strongest compatible configuration available for a model.

    The old implementation only rewrote ``data_path`` on parts that happened
    to exist in a template.  A truck cloned from a sparse save therefore came
    out as "base + steering wheel".  Here every mechanical slot is filled from
    the installed game's own definitions, ranked by real capability, and a
    missing slot gets a brand new accessory unit instead of being skipped.
    """
    items = list(items)
    changed = 0
    prefix = f"def/vehicle/truck/{model}/"

    # One candidate pool for all slots: ~25k definitions are scanned once, not
    # once per truck.  Sorting by power_score puts the strongest engine first.
    pool: dict[tuple[str, tuple[str, ...]], list[Definition]] = {}
    for definition in catalog.defs.values():
        pool.setdefault((_definition_save_type(definition), definition.group_base),
                        []).append(definition)
    for definitions in pool.values():
        definitions.sort(key=lambda d: d.power_score, reverse=True)

    def candidates_for(save_type: str, group: tuple[str, ...],
                       path_prefix: str, offset: str = "") -> list[Definition]:
        return [d for d in pool.get((save_type, group[:2]), ())
                if d.path.startswith(path_prefix)
                and AccItem("", save_type, "/" + d.path,
                            offset=offset).group == group]

    def replacement(group: tuple[str, ...], candidate: Definition,
                    save_type: str, offset: str = "", slot_name: str = "",
                    extra: dict[str, str] | None = None) -> AccItem:
        old = next((item for item in items if item.group == group), None)
        return _definition_item(candidate,
                                old.old_id if old is not None else _new_item_token(),
                                offset, slot_name, extra)

    def trial_with(replacements: dict[tuple[str, ...], AccItem]) -> list[AccItem]:
        trial = list(items)
        for group, item in replacements.items():
            index = next((i for i, current in enumerate(trial)
                          if current.group == group), None)
            if index is None:
                trial.append(item)
            else:
                trial[index] = item
        return trial

    def apply(save_type: str, group: tuple[str, ...], path_prefix: str,
              offset: str = "", slot_name: str = "",
              extra: dict[str, str] | None = None) -> bool:
        nonlocal items, changed
        candidates = candidates_for(save_type, group, path_prefix, offset)
        if not candidates:
            return False
        index = next((i for i, item in enumerate(items)
                      if item.group == group), None)
        current_path = items[index].path.lstrip("/") if index is not None else ""
        for candidate in candidates:
            if candidate.path == current_path:
                # Already the best candidate in a sorted pool.
                break
            trial = trial_with({group: replacement(group, candidate, save_type,
                                                   offset, slot_name, extra)})
            if not _configuration_valid(catalog, model, trial):
                continue
            items = trial
            changed += 1
            return True
        return False

    def apply_pair(save_type: str, first: tuple[str, ...],
                   second: tuple[str, ...]) -> bool:
        """Upgrade two mutually incompatible slots in one coordinated step.

        SCS marks long chassis incompatible with day/small cabins.  Upgrading
        either slot alone always fails; trying the strongest few pairs together
        is what turns a base truck into a real long-haul configuration.
        """
        nonlocal items, changed
        first_candidates = candidates_for(save_type, first, prefix)[:10]
        second_candidates = candidates_for(save_type, second, prefix)[:16]
        if not first_candidates or not second_candidates:
            return False
        current = {group: next((item.path.lstrip("/") for item in items
                                if item.group == group), "")
                   for group in (first, second)}
        for primary in first_candidates:
            if primary.path == current[first]:
                break
            for secondary in second_candidates:
                if secondary.path == current[second]:
                    break
                trial = trial_with({
                    first: replacement(first, primary, save_type),
                    second: replacement(second, secondary, save_type),
                })
                if _configuration_valid(catalog, model, trial):
                    items = trial
                    changed += 2
                    return True
        return False

    # The base model must be present exactly once; it is also the anchor for
    # suitable_for/conflict_with checks on every other part.
    if not any(item.group == ("core", "data") for item in items):
        base = catalog.defs.get(catalog.models.get(model, ""))
        if base is not None and apply("vehicle_accessory", ("core", "data"),
                                      catalog.models[model]):
            pass

    # Cabins and chassis must be chosen together; afterwards the remaining
    # slots settle around them.  Three passes let interiors follow the cabin.
    apply("vehicle_accessory", ("core", "engine"), prefix)
    apply_pair("vehicle_accessory", ("core", "cabin"), ("core", "chassis"))
    for _pass in range(3):
        for slot in _POWER_SLOTS:
            save_type = ("vehicle_paint_job_accessory" if slot == "paint_job"
                         else "vehicle_accessory")
            apply(save_type, ("core", slot), prefix)

    # Wheels are physical slots: keep every (direction, offset) pair seen in
    # the template and add the standard front/rear pairs when absent.
    for directory in sorted(_WHEEL_DIRS):
        seen = {item.group[2] for item in items
                if item.group[:2] == ("wheel", directory)}
        offsets = sorted(seen) if seen else (
            _WHEEL_OFFSETS if directory.startswith("r_") else (0,))
        for offset in offsets:
            apply("vehicle_wheel_accessory", ("wheel", directory, offset),
                  f"def/vehicle/{directory}/", str(offset))

    # The game's own initial-save preview is the authoritative list of fitted
    # addons.  Merge any missing cosmetic slot from it, never duplicating one.
    preview = _preview_template(catalog, model)
    if preview is not None:
        for item in preview["items"]:
            if item.group[0] != "acc":
                continue
            if any(existing.group == item.group for existing in items):
                continue
            apply(item.unit_type, item.group,
                  item.path.lstrip("/").rsplit("/", 1)[0] + "/",
                  item.offset, item.slot_name, dict(item.extra))

    return items, changed


# ─── Purchase plan ───────────────────────────────────────────────────────────

@dataclass
class AddedTruck:
    model: str
    vehicle_id: str
    garage: str
    slot: int
    accessories: int
    upgrades: int


@dataclass
class PurchaseReport:
    game: str
    added: list[AddedTruck] = field(default_factory=list)
    skipped: dict[str, str] = field(default_factory=dict)
    upgrades: int = 0
    free_slots: int = 0
    catalog_models: int = 0

    @property
    def ok(self) -> bool:
        return bool(self.added)

    def summary(self) -> str:
        lines = [f"Игра: {self.game.upper()}",
                 f"Моделей в каталоге: {self.catalog_models}",
                 f"Добавлено грузовиков: {len(self.added)}",
                 f"Улучшено/добавлено аксессуаров: {self.upgrades}"]
        if self.skipped:
            lines.append("")
            lines.append("Пропущено:")
            for model, reason in sorted(self.skipped.items()):
                lines.append(f"  • {model}: {reason}")
        return "\n".join(lines)


@dataclass
class PurchasePlan:
    text: str
    report: PurchaseReport
    backup_required: bool = True


def _clean_vehicle_block(block: str) -> str:
    block, _ = save_tools._repair_all_block(block)
    block, _ = save_tools._reset_odometers_block(block)
    wear_keys = (
        "engine_wear", "transmission_wear", "cabin_wear", "chassis_wear",
        "body_wear", "paint_wear",
        "engine_wear_unfixable", "transmission_wear_unfixable",
        "cabin_wear_unfixable", "chassis_wear_unfixable",
        "body_wear_unfixable", "paint_wear_unfixable",
        "wheels_wear", "wheels_wear_unfixable", "fuel_relative",
    )
    for key in wear_keys:
        pattern = rf'(?m)^(\s*{re.escape(key)}(?:\[\d+\])?:\s*)[^\r\n]+'
        replacement = "&3f800000" if key == "fuel_relative" else "0"
        block = re.sub(pattern, lambda m, value=replacement: m.group(1) + value, block)
    return block


def _clone_accessory(lines: list[str], unit: dict,
                     new_id: str, new_path: str) -> str:
    block = _block(lines, unit)
    block = re.sub(r'(^\s*' + re.escape(unit["type"]) + r'\s*:\s*)[\w.]+',
                   lambda m: m.group(1) + new_id, block, count=1, flags=re.M)
    block = re.sub(r'(^\s*data_path:\s*)"[^"]*"',
                   lambda m: m.group(1) + f'"{new_path}"',
                   block, count=1, flags=re.M)
    return block


def _clone_vehicle(lines: list[str], unit: dict, new_id: str,
                   new_refs: list[str]) -> str:
    block = _block(lines, unit)
    return _clone_vehicle_block(block, new_id, new_refs)


def _clone_vehicle_block(block: str, new_id: str, new_refs: list[str]) -> str:
    block = re.sub(r'(^\s*vehicle\s*:\s*)[\w.]+',
                   lambda m: m.group(1) + new_id, block, count=1, flags=re.M)
    lines = block.splitlines(keepends=True)
    scalar = re.compile(r'^\s*accessories\s*:\s*\d+\s*(?:[^\r\n]*)$')
    indexed = re.compile(r'^\s*accessories\s*\[\s*\d*\s*\]\s*:')
    start = next((i for i, line in enumerate(lines)
                  if scalar.match(line) or indexed.match(line)), None)
    if start is None:
        raise ValueError("В шаблоне нет списка аксессуаров")
    stop = start + 1
    while stop < len(lines) and indexed.match(lines[stop]):
        stop += 1
    indent = re.match(r"^(\s*)", lines[start]).group(1)
    newline = "\r\n" if lines[start].endswith("\r\n") else "\n"
    # Preview files use ``accessories[]:`` without a scalar count.  Always emit
    # the canonical ``accessories: N`` + indexed form the save validator needs.
    replacement = [f"{indent}accessories: {len(new_refs)}{newline}"]
    replacement += [f"{indent}accessories[{i}]: {ref}{newline}"
                    for i, ref in enumerate(new_refs)]
    lines[start:stop] = replacement
    return _clean_vehicle_block("".join(lines))


def _clone_accessory_block(block: str, unit_type: str, new_id: str,
                           new_path: str) -> str:
    block = re.sub(r'(^\s*' + re.escape(unit_type) + r'\s*:\s*)[\w.]+',
                   lambda m: m.group(1) + new_id, block, count=1, flags=re.M)
    block = re.sub(r'(^\s*data_path:\s*)"[^"]*"',
                   lambda m: m.group(1) + f'"{new_path}"',
                   block, count=1, flags=re.M)
    return block


def _synthesize_accessory(item: AccItem, new_id: str) -> str:
    """Minimal valid SII unit for a slot the template did not contain.

    Every field comes from the installed game's definition (path) or from the
    template's own slot metadata.  No guessed memory values and no invented
    definition paths are ever written.
    """
    path = "/" + item.path.lstrip("/")
    out = [f"{item.unit_type} : {new_id} {{\n"]
    if item.offset:
        out.append(f" offset: {item.offset}\n")
    if item.slot_name:
        out.append(f" slot_name: {item.slot_name}\n")
    for key, value in item.extra.items():
        out.append(f" {key}: {value}\n")
    if item.unit_type == "vehicle_wheel_accessory" and "paint_color" not in item.extra:
        out.append(" paint_color: (1, 1, 1)\n")
    if item.unit_type == "vehicle_paint_job_accessory":
        out.append(" mask_r_color: (1, 0, 0)\n")
        out.append(" mask_g_color: (0, 1, 0)\n")
        out.append(" mask_b_color: (0, 0, 1)\n")
        out.append(" flake_color: (0, 1, 0)\n")
        out.append(" flip_color: (1, 0, 0)\n")
        out.append(" base_color: (&3f5099d0, &3f5099d0, &3f5099d0)\n")
    out.append(f' data_path: "{path}"\n')
    out.append(" refund: 0\n")
    out.append("}\n")
    return "".join(out)


def _preview_template(catalog: "TruckCatalog", model: str) -> dict | None:
    """Convert a game's own initial-save preview into a clone-ready template."""
    raw = catalog.previews.get(model)
    if not raw:
        return None
    # Preview files put the opening brace on its own line; the save scanner
    # expects it on the header line.
    text = re.sub(r'(?m)^(\s*[\w.]+\s*:\s*[\w.]+)\s*\r?\n\s*\{',
                  r"\1 {", raw)
    lines = _lines(text)
    units = _scan_units(text)
    vehicles = [unit for unit in units if unit["type"] == "vehicle"]
    if len(vehicles) != 1:
        return None
    vehicle = vehicles[0]
    block = _block(lines, vehicle)
    refs = [value.strip() for value in re.findall(
        r'^\s*accessories\s*\[\s*\d*\s*\]\s*:\s*([^\r\n]+)', block, re.M)]
    if not refs:
        return None
    by_id = {unit["id"]: unit for unit in units}
    accessory_blocks = {ref: _block(lines, by_id[ref]) for ref in refs
                        if ref in by_id and by_id[ref]["type"] in _ACCESSORY_TYPES}
    if len(accessory_blocks) != len(refs):
        return None
    items: list[AccItem] = []
    for ref in refs:
        unit = by_id[ref]
        acc_block = accessory_blocks[ref]
        match = _DATA_PATH.search(acc_block)
        if match is None:
            return None
        path = match.group(1)
        if path.lstrip("/") not in catalog.paths:
            return None
        slot = re.search(r'^\s*slot_name:\s*(\S+)', acc_block, re.M)
        offset = re.search(r'^\s*offset:\s*(\S+)', acc_block, re.M)
        extra = {}
        for key in ("slot_hookup", "paint_color"):
            found = re.search(rf'^\s*{key}:\s*([^\r\n]+)', acc_block, re.M)
            if found:
                extra[key] = found.group(1).strip()
        items.append(AccItem(ref, unit["type"], path,
                             slot.group(1) if slot else "",
                             offset.group(1) if offset else "", extra))
    if not any(item.path.rstrip("/").endswith("data.sii") for item in items):
        return None
    return {"vehicle": None, "items": items, "block": block,
            "accessory_blocks": accessory_blocks, "source": "preview"}


def prepare_purchase(text: str, game: str, catalog: TruckCatalog,
                     only_models: set[str] | None = None) -> PurchasePlan:
    """Build, but do not write, the edited save text.

    ``only_models`` limits the plan to one (or several) catalog models for a
    per-truck purchase.  Everything else -- cloning, upgrades, validation and
    the backup-first write path -- is identical to the buy-all flow.
    """
    if not text.lstrip("\ufeff").startswith("SiiNunit"):
        raise ValueError("Сохранение не в текстовом формате SII")
    lines = _lines(text)
    units = _scan_units(text)
    by_id = {unit["id"]: unit for unit in units}
    if len(by_id) != len(units):
        raise ValueError("В сохранении есть повторяющиеся ID — правка отменена")

    players = [unit for unit in units if unit["type"] == "player"]
    if len(players) != 1:
        raise ValueError("Нужен ровно один блок player")
    player = players[0]

    accessory_paths, accessory_units = _accessory_index(lines, units)
    owned = _owned_vehicle_ids(lines, units, by_id)

    templates: dict[str, tuple[tuple, dict]] = {}
    for unit in units:
        if unit["type"] != "vehicle":
            continue
        block = _block(lines, unit)
        refs = _array_items(block, "accessories")
        if not refs or any(ref not in accessory_paths for ref in refs):
            continue
        paths = [accessory_paths[ref] for ref in refs]
        data_path = next((p for p in paths if p.endswith("/data.sii")), None)
        if data_path is None:
            continue
        match = re.match(r"^/?def/vehicle/truck/([^/]+)/data\.sii$", data_path)
        if not match:
            continue
        model = match.group(1)
        items = []
        for ref, path in zip(refs, paths):
            acc_unit = accessory_units[ref]
            acc_block = _block(lines, acc_unit)
            slot = re.search(r'^\s*slot_name:\s*(\S+)', acc_block, re.M)
            offset = re.search(r'^\s*offset:\s*(\S+)', acc_block, re.M)
            extra = {}
            for key in ("slot_hookup", "paint_color"):
                found = re.search(rf'^\s*{key}:\s*([^\r\n]+)', acc_block, re.M)
                if found:
                    extra[key] = found.group(1).strip()
            items.append(AccItem(ref, acc_unit["type"], path,
                                 slot.group(1) if slot else "",
                                 offset.group(1) if offset else "", extra))
        score = (*_template_power(catalog, model, items),
                 1 if unit["id"] in owned else 0, unit["id"])
        if model not in templates or score > templates[model][0]:
            templates[model] = (score, {
                "vehicle": unit, "items": items, "block": block,
                "source": "save"})

    # A save without an owned truck of a given model used to be a hard skip.
    # The game ships its own initial-save preview for most models; when every
    # definition in that preview exists in the installed game it is a safe,
    # verified template and can be cloned exactly like a save-owned truck.
    for model in catalog.models:
        preview = _preview_template(catalog, model)
        if preview is None:
            continue
        score = (*_template_power(catalog, model, preview["items"]),
                 0, f"preview:{model}")
        # The game's initial-save preview is often a much fuller, coherent
        # configuration than a save template.  Compare them by real power and
        # fitted-part count instead of silently keeping the first template.
        if model not in templates or score > templates[model][0]:
            templates[model] = (score, preview)

    report = PurchaseReport(
        game=game, free_slots=0, catalog_models=len(catalog.models))
    free_slots: list[tuple[str, int]] = []
    for unit in units:
        if unit["type"] != "garage":
            continue
        block = _block(lines, unit)
        status = re.search(r'^\s*status:\s*(\d+)', block, re.M)
        if status is None or int(status.group(1)) < 2:
            continue
        for index, value in enumerate(_array_items(block, "vehicles")):
            if value.strip() == "null":
                free_slots.append((unit["id"], index))
    report.free_slots = len(free_slots)

    owned_models: set[str] = set()
    for unit in units:
        if unit["type"] == "vehicle" and unit["id"] in owned:
            model = _vehicle_model(_block(lines, unit), accessory_paths)
            if model:
                owned_models.add(model)

    wanted = set(only_models) if only_models is not None else None
    if wanted is not None:
        unknown = sorted(wanted - set(catalog.models))
        if unknown:
            raise ValueError(f"Модели нет в каталоге игры: {', '.join(unknown)}")
        already = sorted(wanted & owned_models)
        if already:
            raise ValueError(f"Модель уже куплена: {', '.join(already)}")
        no_template = sorted(wanted - set(templates))
        if no_template:
            raise ValueError(
                f"Для модели нет безопасного шаблона в игре и сохранении: "
                f"{', '.join(no_template)}")
        targets = sorted(wanted)
    else:
        # Never buy a second copy of a model the player already owns.
        targets = sorted(model for model in templates
                         if model in catalog.models and model not in owned_models)
        for model in sorted(owned_models):
            if model in templates:
                report.skipped[model] = "уже куплена"
        for model in sorted(set(templates) - set(targets) - owned_models):
            report.skipped[model] = "нет данных в установленной игре"
        for model in sorted(set(catalog.models) - set(templates)):
            report.skipped[model] = "нет шаблона в игре или сохранении"
        if not targets:
            raise ValueError(
                "Все доступные модели уже куплены или кликать нечего")

    if len(targets) > len(free_slots):
        if wanted is not None:
            raise ValueError("Нет свободных мест в купленных гаражах")
        targets = targets[:len(free_slots)]
        for model in sorted(set(templates) - set(targets)):
            if model in catalog.models:
                report.skipped[model] = "нет свободного места в гаражах"
    if not targets:
        raise ValueError("Нет свободных мест в купленных гаражах")

    nameless = _first_line_id(lines) or "_nameless.shop.0000"
    prefix = nameless.split(".")[1] if "." in nameless else "shop"
    used_ids = set(by_id)
    counter = 0

    def new_id() -> str:
        nonlocal counter
        while True:
            counter += 1
            candidate = f"_nameless.{prefix}.ff{counter // 0x10000:02x}.{counter % 0x10000:04x}"
            if candidate not in used_ids:
                used_ids.add(candidate)
                return candidate

    newline = _newline_of(text)
    new_units: list[str] = []
    new_vehicle_ids: list[str] = []
    new_profit_ids: list[str] = []
    new_accessory_ids: set[str] = set()
    replace_ops: list[tuple[str, str]] = []
    slot_ops: list[tuple[str, int, str]] = []
    added_accessory_counts: dict[str, int] = {}

    for model in targets:
        template = templates[model][1]
        items, upgrades = _upgrade_configuration(catalog, model, template["items"])
        if not _configuration_valid(catalog, model, items):
            items, upgrades = template["items"], 0
        report.upgrades += upgrades

        remap: dict[str, str] = {}
        new_refs: list[str] = []
        for item in items:
            fresh = new_id()
            remap[item.old_id] = fresh
            new_refs.append(fresh)
            if item.old_id.startswith("__new__"):
                new_units.append(_synthesize_accessory(item, fresh))
            elif template.get("source") == "preview":
                block = template["accessory_blocks"][item.old_id]
                new_units.append(_clone_accessory_block(
                    block, item.unit_type, fresh, "/" + item.path.lstrip("/")))
            else:
                source = accessory_units[item.old_id]
                new_units.append(
                    _clone_accessory(lines, source, fresh,
                                     "/" + item.path.lstrip("/")))
            new_accessory_ids.add(fresh)

        vehicle_id = new_id()
        if template.get("source") == "preview":
            new_units.append(
                _clone_vehicle_block(template["block"], vehicle_id, new_refs))
        else:
            new_units.append(
                _clone_vehicle(lines, template["vehicle"], vehicle_id, new_refs))
        profit_id = new_id()
        profit = (
            f"profit_log : {profit_id} {{\n"
            f" stats_data: 0\n"
            f" acc_distance_free: 0\n"
            f" acc_distance_on_job: 0\n"
            f" history_age: nil\n"
            f"}}{newline}"
        )
        new_units.append(profit)
        new_vehicle_ids.append(vehicle_id)
        new_profit_ids.append(profit_id)
        added_accessory_counts[vehicle_id] = len(new_refs)

        garage_id, slot = free_slots.pop(0)
        slot_ops.append((garage_id, slot, vehicle_id))
        report.added.append(AddedTruck(model, vehicle_id, garage_id, slot,
                                       len(new_refs), upgrades))

    player_block = _block(lines, player)
    player_block = _replace_array(
        player_block, "trucks",
        _array_items(player_block, "trucks") + new_vehicle_ids)
    player_block = _replace_array(
        player_block, "truck_profit_logs",
        _array_items(player_block, "truck_profit_logs") + new_profit_ids)
    replace_ops.append((player["id"], player_block))

    by_id_units = {unit["id"]: unit for unit in units}
    garage_changes: dict[str, list[tuple[int, str]]] = {}
    for garage_id, slot, vehicle_id in slot_ops:
        garage_changes.setdefault(garage_id, []).append((slot, vehicle_id))
    for garage_id, changes in garage_changes.items():
        unit = by_id_units[garage_id]
        block = _block(lines, unit)
        for slot, vehicle_id in changes:
            block = _set_array_item(block, "vehicles", slot, vehicle_id)
        replace_ops.append((garage_id, block))

    root_close = max(i for i, line in enumerate(lines) if line.strip() == "}")
    operations: list[tuple[int, int, list[str]]] = []
    for unit_id, block in replace_ops:
        unit = by_id_units[unit_id]
        operations.append((unit["start"], unit["end"],
                           block.splitlines(keepends=True)))
    insertion: list[str] = []
    for block in new_units:
        insertion.extend(block.splitlines(keepends=True))
        # Preview units may end without a newline; keep every header on its own
        # line so the scanner can find the cloned vehicle.
        if insertion and not insertion[-1].endswith(("\n", "\r")):
            insertion[-1] += newline
    operations.append((root_close, root_close - 1, insertion))

    edited_lines = list(lines)
    for start, end, replacement in sorted(operations, reverse=True):
        edited_lines[start:end + 1] = replacement
    edited = "".join(edited_lines)

    _validate_purchase(text, edited, set(new_vehicle_ids),
                       new_accessory_ids, set(new_profit_ids),
                       {garage for garage, _slot, _v in slot_ops},
                       added_accessory_counts)
    return PurchasePlan(edited, report)


def _validate_purchase(original: str, edited: str, vehicles: set[str],
                       accessories: set[str], profits: set[str],
                       garages: set[str], counts: dict[str, int]) -> None:
    valid, reason = save_tools.validate_save_edit(original, edited)
    if not valid:
        raise ValueError(reason)
    lines = _lines(edited)
    units = _scan_units(edited)
    by_id: dict[str, dict] = {}
    for unit in units:
        if unit["id"] in by_id:
            raise ValueError("после правки появились повторяющиеся ID")
        by_id[unit["id"]] = unit
    for unit_id in vehicles | accessories | profits:
        if unit_id not in by_id:
            raise ValueError(f"новый объект {unit_id} не найден после правки")

    player = next((u for u in units if u["type"] == "player"), None)
    if player is None:
        raise ValueError("после правки нет блока player")
    pblock = _block(lines, player)
    trucks = [v.strip() for v in _array_items(pblock, "trucks")]
    logs = [v.strip() for v in _array_items(pblock, "truck_profit_logs")]
    if len(trucks) != len(set(trucks)) or len(logs) != len(set(logs)):
        raise ValueError("дубли в списках владения")
    if not vehicles <= set(trucks) or not profits <= set(logs):
        raise ValueError("новые грузовики не привязаны к игроку")
    scalar_trucks = re.search(r'^\s*trucks:\s*(\d+)', pblock, re.M)
    scalar_logs = re.search(r'^\s*truck_profit_logs:\s*(\d+)', pblock, re.M)
    if not scalar_trucks or int(scalar_trucks.group(1)) != len(trucks):
        raise ValueError("счётчик trucks не совпадает со списком")
    if not scalar_logs or int(scalar_logs.group(1)) != len(logs):
        raise ValueError("счётчик truck_profit_logs не совпадает со списком")

    used_garage: dict[str, int] = {}
    for unit in units:
        if unit["type"] != "garage":
            continue
        gblock = _block(lines, unit)
        refs = [v.strip() for v in _array_items(gblock, "vehicles")]
        for vehicle in vehicles:
            if vehicle in refs:
                used_garage[vehicle] = used_garage.get(vehicle, 0) + refs.count(vehicle)
        scalar = re.search(r'^\s*vehicles:\s*(\d+)', gblock, re.M)
        if scalar and int(scalar.group(1)) != len(refs):
            raise ValueError(f"счётчик vehicles в гараже {unit['id']} не совпадает")
    if any(used_garage.get(vehicle, 0) != 1 for vehicle in vehicles):
        bad = {v: used_garage.get(v, 0) for v in vehicles
               if used_garage.get(v, 0) != 1}
        raise ValueError(f"новый грузовик не привязан ровно к одному гаражу: {bad}")

    for vehicle in vehicles:
        unit = by_id[vehicle]
        vblock = _block(lines, unit)
        refs = [v.strip() for v in _array_items(vblock, "accessories")]
        scalar = re.search(r'^\s*accessories:\s*(\d+)', vblock, re.M)
        if not scalar or int(scalar.group(1)) != len(refs):
            raise ValueError(f"счётчик accessories у {vehicle} не совпадает")
        if counts.get(vehicle) != len(refs):
            raise ValueError("число аксессуаров изменилось при клонировании")
        if len(refs) != len(set(refs)):
            raise ValueError("аксессуары нового грузовика дублируются")
        if any(ref not in by_id or by_id[ref]["type"] not in _ACCESSORY_TYPES
               for ref in refs):
            raise ValueError("есть ссылка на несуществующий аксессуар")
        data_paths = [_DATA_PATH.search(_block(lines, by_id[ref])).group(1)
                      for ref in refs if _DATA_PATH.search(_block(lines, by_id[ref]))]
        if sum(1 for path in data_paths if path.endswith("/data.sii")) != 1:
            raise ValueError("у грузовика нет ровно одной базовой модели")
    for accessory in accessories:
        owners = sum(
            1 for unit in units if unit["type"] == "vehicle"
            and accessory in [v.strip() for v in _array_items(
                _block(lines, unit), "accessories")])
        if owners != 1:
            raise ValueError("новый аксессуар используется более одного раза")
