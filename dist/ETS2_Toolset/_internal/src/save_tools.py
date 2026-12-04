"""
Safe, key-based edits for plaintext ETS2/ATS game.sii and config.cfg.

Every edit function takes save text and returns a new text; the UI makes a
backup before writing.  Indexed SII arrays are rewritten as whole blocks so a
scalar count can never disagree with the number of ``key[i]`` entries -- a
mismatch here is a reliable way to crash the game inside the dealership menu.
"""

import re
import sys
import struct
import zlib
from pathlib import Path

NUMBER = r"-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
SKILL_KEYS = ("long_dist", "heavy", "fragile", "urgent", "mechanical")
# def.scs -> def/skill_data.sii: every truck skill has max_rank: 6.  ADR stays
# a 0..7 bit mask because writing a larger value can break dealer screens.
MAX_SKILL = 6
MAX_ADR = 7

# Exact Russian strings from locale/ru_ru/localization.sui (game skill screen).
# The SII keys stay untouched; only the visible labels are game-accurate.
SKILL_LABELS = {
    "long_dist": "Дальние дистанции",
    "heavy": "Дорогостоящий груз",
    "fragile": "Хрупкий груз",
    "urgent": "Срочные заказы",
    "mechanical": "Эко-вождение",
    "adr": "Опасные грузы",
}
SKILL_MAX_LEVEL = {**{key: MAX_SKILL for key in SKILL_KEYS}, "adr": MAX_ADR}

# Coach/bus skills are a separate table with only 3 ranks each.  The keys are
# taken from the game binary (long_duty_skill_data, tight_schedule_skill_data,
# ...); the English titles are the ones published by SCS for Coach Mode.  No
# Russian localization for these strings is present in ATS locale.scs, so the
# UI must not invent a translation.
BUS_SKILL_KEYS = ("long_duty", "tight_schedule", "satisfaction_decrease",
                  "low_acceleration", "satisfaction_increase", "bus_ecodriving")
BUS_SKILL_LABELS = {
    "long_duty": "Longer Duties",
    "tight_schedule": "Demanding Timetables",
    "satisfaction_decrease": "Premium Service",
    "low_acceleration": "Cushioned Journey",
    "satisfaction_increase": "Passenger Favourite",
    "bus_ecodriving": "Ecodriving",
}
BUS_SKILL_MAX_LEVEL = {key: 3 for key in BUS_SKILL_KEYS}

# ATS car mode has no truck-style skill ranks.  SCS documents progression as
# Courier Rating (last 25 jobs), customer reviews and Perfect Delivery Streak.
# The rating labels come straight from the game locale (cjob_rating_0..5).
CAR_RATING_LABELS = ("Ужасно", "Плохо", "Неудовлетворительно",
                     "Удовлетворительно", "Хорошо", "Идеально")
CAR_RATING_TIERS = (0.0, 2.6, 3.6, 4.6)
CAR_PERFECT_STREAKS = (2, 5, 10, 20)

def skills_for_mode(mode: str) -> tuple[tuple[str, ...], dict[str, str], dict[str, int]]:
    """Return (keys, labels, max levels) for the current career mode.

    Car mode intentionally has no editable keys: SCS does not expose a
    truck-style skill table for it.
    """
    if mode == "bus":
        return BUS_SKILL_KEYS, BUS_SKILL_LABELS, BUS_SKILL_MAX_LEVEL
    if mode == "car":
        return (), {}, {}
    return SKILL_KEYS + ("adr",), SKILL_LABELS, SKILL_MAX_LEVEL


MAX_MONEY = 2 ** 63 - 1

# Stock-like graphics presets.  Every value below is a documented SCS cvar;
# g_gfx_quality stays -1 ("custom") so the game never overwrites our values.
GRAPHICS_PRESETS = {
    "Низкие": {
        "g_gfx_quality": "-1", "g_gfx_advanced": "0",
        "g_veg_detail": "0", "g_grass_density": "0",
        "g_reflection": "0", "g_rain_reflection": "0",
        "r_texture_detail": "1", "r_anisotropy_factor": "0",
        "r_sun_shadow_quality": "0", "r_sun_shadow_texture_size": "512",
        "r_fake_shadows": "0", "r_ssao": "0", "r_sunshafts": "0",
        "r_cloud_shadows": "0", "r_mirror_scale_x": "0.5",
        "r_mirror_scale_y": "0.5", "r_mirror_view_distance": "80",
        "r_mlaa": "0", "r_scale_x": "0.75", "r_scale_y": "0.75",
    },
    "Средние": {
        "g_gfx_quality": "-1", "g_gfx_advanced": "0",
        "g_veg_detail": "1", "g_grass_density": "1",
        "g_reflection": "1", "g_rain_reflection": "1",
        "r_texture_detail": "0", "r_anisotropy_factor": "0.25",
        "r_sun_shadow_quality": "1", "r_sun_shadow_texture_size": "1024",
        "r_fake_shadows": "1", "r_ssao": "0", "r_sunshafts": "1",
        "r_cloud_shadows": "1", "r_mirror_scale_x": "0.75",
        "r_mirror_scale_y": "0.75", "r_mirror_view_distance": "100",
        "r_mlaa": "1", "r_scale_x": "1", "r_scale_y": "1",
    },
    "Высокие": {
        "g_gfx_quality": "-1", "g_gfx_advanced": "1",
        "g_veg_detail": "2", "g_grass_density": "2",
        "g_reflection": "2", "g_rain_reflection": "2",
        "r_texture_detail": "0", "r_anisotropy_factor": "0.5",
        "r_sun_shadow_quality": "2", "r_sun_shadow_texture_size": "2048",
        "r_fake_shadows": "2", "r_ssao": "1", "r_sunshafts": "1",
        "r_cloud_shadows": "1", "r_mirror_scale_x": "1",
        "r_mirror_scale_y": "1", "r_mirror_view_distance": "120",
        "r_mlaa": "1", "r_scale_x": "1", "r_scale_y": "1",
    },
    "Ультра": {
        "g_gfx_quality": "-1", "g_gfx_advanced": "1",
        "g_veg_detail": "2", "g_grass_density": "2",
        "g_reflection": "3", "g_rain_reflection": "3",
        "r_texture_detail": "0", "r_anisotropy_factor": "1",
        "r_sun_shadow_quality": "4", "r_sun_shadow_texture_size": "4096",
        "r_fake_shadows": "2", "r_ssao": "1", "r_sunshafts": "1",
        "r_cloud_shadows": "1", "r_mirror_scale_x": "1",
        "r_mirror_scale_y": "1", "r_mirror_view_distance": "160",
        "r_mlaa": "1", "r_scale_x": "1", "r_scale_y": "1",
    },
}

# FPS section.  These do not change visual quality by themselves, except for
# vsync; this makes the two presets predictable and easy to combine with a
# graphics preset above.
FPS_PRESETS = {
    "Лучший FPS": {
        "r_vsync": "0", "t_limit_fps": "60", "t_locked_fps": "60",
        "g_fps": "1", "g_ignore_low_fps": "1",
    },
    "Лучшее качество": {
        "r_vsync": "1", "t_limit_fps": "60", "t_locked_fps": "60",
        "g_fps": "0", "g_ignore_low_fps": "1",
    },
}

# The 30-fps report is caused by the background/VSync limits, not by the save.
FPS_UNLOCK = {
    "r_vsync": "0", "t_limit_fps": "60", "t_locked_fps": "60",
}

# Exact values from the game's own def.scs -> economy.data.xp_levels.
# level_xp[i] is the XP needed to advance FROM level i TO level i + 1.
# After level 30 the game keeps using the last value (7300 XP per level).
LEVEL_XP_STEPS = (
    200, 500, 700, 900, 1100, 1300, 1500, 1700, 1900, 2100,
    2300, 2500, 2700, 2900, 3100, 3300, 3500, 3700, 4000, 4300,
    4600, 4900, 5200, 5500, 5800, 6100, 6400, 6700, 7000, 7300,
)
MAX_LEVEL = 151


def xp_for_level(level) -> int:
    """Total XP required to display the requested in-game level."""
    target = max(1, min(MAX_LEVEL, _clean_int(level, 1)))
    total = sum(LEVEL_XP_STEPS[:target])
    if target > len(LEVEL_XP_STEPS):
        total += (target - len(LEVEL_XP_STEPS)) * LEVEL_XP_STEPS[-1]
    return total


def level_from_xp(xp) -> int:
    """Inverse of :func:`xp_for_level`; used to show the current level."""
    value = max(0, _clean_int(xp, 0))
    total = 0
    for level, step in enumerate(LEVEL_XP_STEPS, start=1):
        total += step
        if value < total:
            return level - 1
    extra = (value - total) // LEVEL_XP_STEPS[-1]
    return min(len(LEVEL_XP_STEPS) + extra, MAX_LEVEL)


WEAR_KEYS = ("chassis_wear", "engine_wear", "transmission_wear", "cabin_wear",
             "body_wear", "paint_wear", "wear")

# Company type tokens that really are truck/car dealerships in ETS2/ATS saves.
DEALER_TYPE_TOKENS = (
    "dlr", "dealer", "volvo", "scania", "daf", "iveco", "man", "mercedes",
    "renault", "freightliner", "international", "kenworth", "mack",
    "peterbilt", "westernstar", "western_star",
)

_IGNORED_CITY_PARTS = {
    "company", "companies", "vehicle", "truck", "dealer", "ets2",
    "ats", "road", "garage", "null", "",
}


def write_text_raw(path: Path, content: str):
    """Write SII/config text without Windows newline translation.

    ``Path.write_text`` turns every ``\\n`` into ``\\r\\n``.  Saves decoded from
    disk already contain ``\\r\\n``, so that silently doubled every line break.
    """
    with open(path, "w", encoding="utf-8", newline="") as handle:
        handle.write(content)


def _clean_int(value, default: int = 0) -> int:
    text = str(value).strip().replace(",", "").replace("\u00a0", "")
    m = re.search(r"-?\d+", text)
    return int(m.group(0)) if m else default


def _safe_token(value: str) -> str:
    """Keep generated SII values plain identifiers, never arbitrary text."""
    return re.fullmatch(r"[\w.]+", value.strip()) is not None


def _sanitized_number(value) -> str:
    text = str(value).strip().replace(",", "").replace("\u00a0", "")
    return text if re.fullmatch(NUMBER, text) else "0"


def set_money(content: str, amount: str) -> tuple[str, int]:
    return re.subn(r'(money_account:\s*)' + NUMBER,
                   lambda m: m.group(1) + _sanitized_number(amount), content)


def read_money(content: str) -> int:
    """Return the player's current balance, never a placeholder default."""
    match = re.search(r'^\s*money_account:\s*(' + NUMBER + r')', content, re.M)
    return _clean_int(match.group(1), 0) if match else 0


def parse_money_input(value) -> int | None:
    """Parse a money field, including colloquial ``1кк`` / ``1kk`` amounts.

    Returns ``None`` for blank or malformed input so the UI never turns an
    empty placeholder into a real ``money_account: 0`` edit.
    """
    text = str(value).strip().replace("\u00a0", "").replace(" ", "")
    text = text.replace("'", "").lower()
    if not text:
        return None
    multiplier = 1
    for suffix in ("кк", "kk", "м", "m"):
        if text.endswith(suffix):
            multiplier = 1_000_000
            text = text[:-len(suffix)]
            break
    else:
        if text.endswith(("к", "k")):
            multiplier = 1_000
            text = text[:-1]
    if not text:
        return None
    # Comma is a thousands separator when it precedes exactly three digits.
    if re.fullmatch(r"-?\d{1,3}(?:,\d{3})+", text):
        text = text.replace(",", "")
    else:
        text = text.replace(",", ".")
    if not re.fullmatch(r"-?\d+(?:\.\d+)?", text):
        return None
    amount = float(text) * multiplier
    if amount < 0 or amount > MAX_MONEY:
        return None
    return int(round(amount))


def format_grouped_spaces(value) -> str:
    """Whole numbers with plain space groups, never a thousands comma."""
    text = str(value).strip().replace("\u00a0", "").replace(" ", "").replace(",", "")
    if not re.fullmatch(r"-?\d+", text):
        return text
    number = int(text)
    sign = "-" if number < 0 else ""
    return sign + f"{abs(number):,}".replace(",", " ")


def parse_int_input(value) -> int | None:
    """Parse an integer field that may contain live space separators."""
    text = str(value).strip().replace("\u00a0", "").replace(" ", "")
    text = text.replace(",", "")
    return int(text) if re.fullmatch(r"-?\d+", text) else None


def _money_base(value) -> int | None:
    """Parse a preset operand; ints bypass float rounding near 2**63."""
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        number = int(value)
        return number if 0 <= number <= MAX_MONEY else None
    return parse_money_input(value)


def money_preset(current=None, mode: str = "add", amount=None,
                 fallback=None) -> int | None:
    """Calculate the value for a quick money button (pure, no file IO).

    ``mode`` is ``add``, ``set`` or ``clear``.  ``current`` is the text of the
    money entry; when it is blank or malformed ``fallback`` (the balance read
    from the loaded save) is used instead.  ``None`` means "leave/clear the
    field" and must never be written as ``money_account: 0``.
    """
    mode = str(mode).strip().lower()
    if mode == "clear":
        return None
    if mode not in ("add", "set"):
        return None
    value = _money_base(amount)
    if value is None:
        return None
    if mode == "set":
        return value
    base = _money_base(current)
    if base is None:
        base = _money_base(fallback)
    if base is None:
        return None
    return min(MAX_MONEY, base + value)


def set_experience(content: str, xp: str) -> tuple[str, int]:
    return re.subn(r'(experience_points:\s*)' + NUMBER,
                   lambda m: m.group(1) + _sanitized_number(xp), content)


def read_player_xp(content: str) -> int:
    """Player XP lives in the economy unit; AI driver XP must be ignored."""
    units = _unit_spans(content)
    for unit in units:
        if unit["type"] != "economy":
            continue
        lines = content.splitlines(keepends=True)
        block = "".join(lines[unit["start"]:unit["end"] + 1])
        m = re.search(r'^\s*experience_points:\s*(\d+)', block, re.M)
        if m:
            return int(m.group(1))
    m = re.search(r'^\s*experience_points:\s*(\d+)', content, re.M)
    return int(m.group(1)) if m else 0


def current_level(content: str) -> int:
    return level_from_xp(read_player_xp(content))


def set_level(content: str, level) -> tuple[str, int]:
    """Set the player's LEVEL by writing the exact XP threshold to economy."""
    xp = str(xp_for_level(level))
    lines = content.splitlines(keepends=True)
    total = 0
    for unit in reversed(_unit_spans(content)):
        if unit["type"] != "economy":
            continue
        start, end = unit["start"], unit.get("end", len(lines) - 1)
        block = "".join(lines[start:end + 1])
        block, count = re.subn(r'(^\s*experience_points:\s*)' + NUMBER,
                               lambda m: m.group(1) + xp, block, flags=re.M)
        if count:
            lines[start:end + 1] = block.splitlines(keepends=True)
            total += count
    if total == 0:
        # Never mass-rewrite fields if the economy unit is missing: those other
        # values usually belong to AI drivers.
        return re.subn(r'(?<![A-Za-z0-9_])(experience_points:\s*)' + NUMBER,
                       lambda m: m.group(1) + xp, content, count=1)
    return "".join(lines), total


def _apply_skills(text: str, values: dict[str, int],
                  keys: tuple[str, ...] | None = None,
                  max_levels: dict[str, int] | None = None) -> tuple[str, int]:
    total = 0
    allowed = keys if keys is not None else SKILL_KEYS + ("adr",)
    caps = max_levels if max_levels is not None else SKILL_MAX_LEVEL
    for key in allowed:
        if key not in values:
            continue
        # ADR is a 0..7 bit mask; every other rank is capped by its own table.
        cap = caps.get(key, MAX_SKILL)
        value = max(0, min(cap, _clean_int(values[key])))
        text, n = re.subn(
            rf'(?<![A-Za-z0-9_]){re.escape(key)}:\s*\d+',
            lambda m, v=value: m.group(0).split(":")[0] + ": " + str(v),
            text)
        total += n
    return text, total


def has_skill_keys(content: str, keys: tuple[str, ...]) -> bool:
    """True when at least one of the keys exists in the save already."""
    return any(re.search(rf'(?<![A-Za-z0-9_]){re.escape(key)}:\s*\d+', content)
               for key in keys)


def set_skills(content: str, values: dict[str, int],
               driver_ids: set[str] | None = None,
               keys: tuple[str, ...] | None = None,
               max_levels: dict[str, int] | None = None) -> tuple[str, int]:
    """Raise only keys that already exist in the save; never add new fields."""
    if driver_ids is not None:
        return _apply_in_units(
            content, driver_ids,
            lambda text: _apply_skills(text, values, keys, max_levels),
            ("driver", "driver_ai"))
    return _apply_skills(content, values, keys, max_levels)


def read_skills(content: str, keys: tuple[str, ...] | None = None) -> dict[str, int]:
    """Read the player's skills/ADR from the economy unit of a save.

    AI drivers carry the same fields, so a plain global search would report a
    hired driver's skills as the player's.  Missing keys stay at zero.
    """
    keys = keys if keys is not None else SKILL_KEYS + ("adr",)
    result = {key: 0 for key in keys}

    def from_block(block: str) -> dict[str, int]:
        found: dict[str, int] = {}
        for key in keys:
            m = re.search(rf'^\s*{key}:\s*(\d+)', block, re.M)
            if m:
                found[key] = int(m.group(1))
        return found

    lines = content.splitlines(keepends=True)
    for unit in _unit_spans(content):
        if unit["type"] != "economy":
            continue
        start, end = unit["start"], unit.get("end", len(lines) - 1)
        found = from_block("".join(lines[start:end + 1]))
        if found:
            result.update(found)
            return result
    # Simple synthetic saves may not have an economy unit at all.
    result.update(from_block(content))
    return result


def character_preset_values(content: str, level_target=1,
                            skill_target: dict[str, int] | None = None,
                            adr_target=0) -> tuple[int, dict[str, int]]:
    """Combine a preset with the save: only ever raise level/skills/ADR.

    Returns the level to write and one dict usable with :func:`set_skills`.
    Skills are clamped to 0..10 and ADR to 0..7 before and after merging.
    """
    targets = dict(skill_target or {})
    current_skills = read_skills(content)
    level = max(current_level(content), max(1, min(MAX_LEVEL, _clean_int(level_target, 1))))
    values: dict[str, int] = {}
    for key in SKILL_KEYS:
        current = max(0, min(MAX_SKILL, _clean_int(current_skills.get(key, 0))))
        target = max(0, min(MAX_SKILL, _clean_int(targets.get(key, 0))))
        values[key] = max(current, target)
    current_adr = max(0, min(MAX_ADR, _clean_int(current_skills.get("adr", 0))))
    target_adr = max(0, min(MAX_ADR, _clean_int(adr_target)))
    values["adr"] = max(current_adr, target_adr)
    return level, values


def _array_values(content: str, key: str) -> list[str]:
    return re.findall(rf'^\s*{re.escape(key)}\s*\[\d+\]\s*:\s*([^\r\n]+)',
                      content, re.M)


def _array_bounds(lines: list[str], key: str):
    """Return (start, stop, indent) for one scalar + contiguous indexed array."""
    start = None
    pattern = re.compile(rf'^\s*{re.escape(key)}\s*:\s*\S')
    for i, line in enumerate(lines):
        if pattern.match(line):
            start = i
            break
    if start is None:
        return None
    indexed = re.compile(rf'^\s*{re.escape(key)}\s*\[\d+\]\s*:')
    stop = start + 1
    while stop < len(lines) and indexed.match(lines[stop]):
        stop += 1
    indent = re.match(r'^(\s*)', lines[start]).group(1)
    return start, stop, indent


def _replace_array(content: str, key: str, values: list[str]) -> tuple[str, int]:
    """Replace a whole indexed array, preserving every surrounding key."""
    lines = content.splitlines(keepends=True)
    bounds = _array_bounds(lines, key)
    if bounds is None:
        return content, 0
    start, stop, indent = bounds
    newline = "\r\n" if lines[start].endswith("\r\n") else "\n"
    block = [f"{indent}{key}: {len(values)}{newline}"]
    block += [f"{indent}{key}[{i}]: {value}{newline}"
              for i, value in enumerate(values)]
    lines[start:stop] = block
    return "".join(lines), len(block)


def _city_names(content: str) -> list[str]:
    """City tokens the save itself knows about (companies + visited cities)."""
    names: list[str] = []
    for value in _array_values(content, "companies"):
        parts = [p for p in value.strip().split(".")
                 if p and p.lower() not in _IGNORED_CITY_PARTS]
        if parts and _safe_token(parts[-1]):
            names.append(parts[-1])
    names += [v.strip() for v in _array_values(content, "visited_cities")
              if _safe_token(v.strip())]
    return list(dict.fromkeys(names))


def _dealer_city_names(content: str) -> list[str]:
    """Only cities with a real dealer company in the save, plus existing ones."""
    names = [v.strip() for v in _array_values(content, "unlocked_dealers")
             if _safe_token(v.strip())]
    for value in _array_values(content, "companies"):
        parts = [p for p in value.strip().split(".") if p]
        if len(parts) < 4 or not _safe_token(parts[-1]):
            continue
        company_type = parts[-2].lower()
        if any(token in company_type for token in DEALER_TYPE_TOKENS):
            names.append(parts[-1])
    return list(dict.fromkeys(names))


def _recruitment_city_names(content: str) -> list[str]:
    """Recruitment agencies have no separate company type in saves; add only
    cities the player has already visited and that also have a dealer."""
    names = [v.strip() for v in _array_values(content, "unlocked_recruitments")
             if _safe_token(v.strip())]
    visited = {v.strip() for v in _array_values(content, "visited_cities")}
    names += [city for city in _dealer_city_names(content) if city in visited]
    return list(dict.fromkeys(names))


def _visited_counts(content: str) -> dict[str, int]:
    cities = _array_values(content, "visited_cities")
    counts = _array_values(content, "visited_cities_count")
    result: dict[str, int] = {}
    for index, city in enumerate(cities):
        city = city.strip()
        if not city or city in result:
            continue
        result[city] = max(1, _clean_int(counts[index], 1) if index < len(counts) else 1)
    return result


def unlock_cities(content: str, enabled: bool) -> tuple[str, int]:
    if not enabled:
        content, a = _replace_array(content, "visited_cities", [])
        content, b = _replace_array(content, "visited_cities_count", [])
        return content, a + b

    names = _city_names(content)
    counts = _visited_counts(content)
    content, a = _replace_array(content, "visited_cities", names)
    content, b = _replace_array(
        content, "visited_cities_count", [counts.get(name, 1) for name in names])
    return content, a + b


def unlock_dealers(content: str, enabled: bool) -> tuple[str, int]:
    return _replace_array(
        content, "unlocked_dealers", _dealer_city_names(content) if enabled else [])


def unlock_recruitments(content: str, enabled: bool) -> tuple[str, int]:
    return _replace_array(
        content, "unlocked_recruitments",
        _recruitment_city_names(content) if enabled else [])


# Real ATS 1.62 saves were checked across several profiles.  A garage that the
# player owns always has slots: status 6 = tiny (1), 2 = small (3), 3 = large
# (5).  A closed garage is ``status: 0`` with zero slots.  Writing bare
# ``status: 1`` leaves a garage with no slots at all; the game then aborts in
# the garage management screen.  Opening a garage therefore means writing the
# smallest valid owned state (6) together with its one empty vehicle/driver
# slot.  Never touch a garage that already has slots.
_GARAGE_STATUS = re.compile(r'(?m)^[ \t]*status:[ \t]*(\d+)[ \t]*\r?$')
_GARAGE_VEHICLES = re.compile(r'(?m)^[ \t]*vehicles:[ \t]*(\d+)[ \t]*\r?$')
_GARAGE_DRIVERS = re.compile(r'(?m)^[ \t]*drivers:[ \t]*(\d+)[ \t]*\r?$')
_VALID_GARAGE_STATUS = (2, 3, 6)


def _garage_state(block: str) -> tuple[int | None, int, int]:
    status = _GARAGE_STATUS.search(block)
    vehicles = _GARAGE_VEHICLES.search(block)
    drivers = _GARAGE_DRIVERS.search(block)
    return (int(status.group(1)) if status else None,
            int(vehicles.group(1)) if vehicles else 0,
            int(drivers.group(1)) if drivers else 0)


def _garage_is_open(block: str) -> bool:
    status, vehicles, _drivers = _garage_state(block)
    return status in _VALID_GARAGE_STATUS or (status == 1 and vehicles > 0)


def _set_zero_field(lines: list[str], key: str, values: tuple[str, ...],
                    current: str = r"0") -> bool:
    pattern = re.compile(r'([ \t]*)' + re.escape(key) +
                         r':[ \t]*' + current + r'[ \t]*(\r?)')
    for index, line in enumerate(lines):
        match = pattern.fullmatch(line.rstrip("\n"))
        if match is None:
            continue
        indent, carriage = match.group(1), match.group(2)
        eol = carriage + "\n"
        lines[index:index + 1] = [value.format(indent=indent) + eol
                                  for value in values]
        return True
    return False


def _open_garage_block(block: str) -> tuple[str, int]:
    status, vehicles, drivers = _garage_state(block)
    if status not in (0, 1) or vehicles != 0 or drivers != 0:
        return block, 0
    if _GARAGE_STATUS.search(block) is None or "profit_log:" not in block:
        return block, 0
    lines = block.splitlines(keepends=True)
    changed = (
        _set_zero_field(lines, "status", ("{indent}status: 6",), r"[01]")
        and _set_zero_field(lines, "vehicles",
                            ("{indent}vehicles: 1", "{indent}vehicles[0]: null"))
        and _set_zero_field(lines, "drivers",
                            ("{indent}drivers: 1", "{indent}drivers[0]: null"))
    )
    return ("".join(lines), 1) if changed else (block, 0)


def _garage_ids_needing_open(content: str, placeholders_only: bool = False) -> set[str]:
    lines = content.splitlines(keepends=True)
    result: set[str] = set()
    for unit in _unit_spans(content):
        if unit["type"] != "garage":
            continue
        block = "".join(lines[unit["start"]:unit.get("end", len(lines) - 1) + 1])
        status, vehicles, drivers = _garage_state(block)
        if placeholders_only:
            needs_work = status == 1 and vehicles == 0 and drivers == 0
        else:
            needs_work = not _garage_is_open(block)
        if needs_work:
            result.add(unit["id"])
    return result


def unlock_garages(content: str) -> tuple[str, int]:
    """Open every still-closed garage with a valid tiny-garage slot layout."""
    ids = _garage_ids_needing_open(content)
    if not ids:
        return content, 0
    return _apply_in_units(content, ids, _open_garage_block, types=("garage",))


def repair_garage_placeholders(content: str) -> tuple[str, int]:
    """Fix saves written by older builds that set ``status: 1`` with no slots."""
    ids = _garage_ids_needing_open(content, placeholders_only=True)
    if not ids:
        return content, 0
    return _apply_in_units(content, ids, _open_garage_block, types=("garage",))


def garage_unlock_stats(content: str) -> tuple[int, int]:
    """Return (already open, total garages) for the current save."""
    lines = content.splitlines(keepends=True)
    opened = total = 0
    for unit in _unit_spans(content):
        if unit["type"] != "garage":
            continue
        total += 1
        block = "".join(lines[unit["start"]:unit.get("end", len(lines) - 1) + 1])
        if _garage_is_open(block):
            opened += 1
    return opened, total


# SCS resolves accessory definitions only from absolute paths.  A relative
# ``data_path: "def/..."`` makes the game log "expected absolute path" and can
# crash when the garage/vehicle menu loads those definitions.  Earlier builds
# of the truck shop wrote relative paths, so saves made by them need repair.
_BROKEN_DATA_PATH = re.compile(r'(?m)^(\s*data_path:\s*")(?!/)(?=def/)')


def broken_data_path_count(content: str) -> int:
    """Count accessory paths that the game will refuse to open."""
    return len(_BROKEN_DATA_PATH.findall(content or ""))


def repair_absolute_data_paths(content: str) -> tuple[str, int]:
    """Add the required leading slash to relative accessory definition paths."""
    return _BROKEN_DATA_PATH.subn(lambda m: m.group(1) + "/", content or "")


def repair_crash_risks(content: str) -> tuple[str, dict[str, int]]:
    """Repair the two save states known to abort the game's garage menu.

    Both fixes are text-only and fail closed: unknown units and any garage that
    already has slots are left byte-for-byte unchanged.
    """
    fixed, paths = repair_absolute_data_paths(content or "")
    fixed, garages = repair_garage_placeholders(fixed)
    return fixed, {"data_paths": paths, "garages": garages}


def read_discovered_items(content: str) -> list[str]:
    """Map item hashes already discovered in one save."""
    return [v.strip() for v in _array_values(content, "discovered_items")
            if re.fullmatch(r"\d+", v.strip())]


_FULL_DISCOVERY_CACHE: dict[str, list[str]] = {}


def _discovery_resource(name: str) -> Path | None:
    candidates: list[Path] = []
    if getattr(sys, "frozen", False):
        bundle = getattr(sys, "_MEIPASS", "")
        if bundle:
            candidates += [Path(bundle) / "src" / "data" / name,
                           Path(bundle) / "data" / name]
        exe_dir = Path(sys.executable).parent
        candidates += [exe_dir / "src" / "data" / name,
                       exe_dir / "data" / name]
    candidates.append(Path(__file__).resolve().parent / "data" / name)
    for path in candidates:
        if path.is_file():
            return path
    return None


def full_discovered_ids(game: str) -> list[str]:
    """Complete 100% discovery list for the original ATS/ETS2 1.62 map.

    The list is stored as compressed uint64 values so it can be shipped inside
    both PyInstaller builds without a 15 MB plain-text file.
    """
    key = "ats" if str(game).strip().lower().startswith("ats") else "ets2"
    if key in _FULL_DISCOVERY_CACHE:
        return list(_FULL_DISCOVERY_CACHE[key])
    path = _discovery_resource(
        "ats_discovered_1.62.bin" if key == "ats" else "ets2_discovered_1.62.bin")
    if path is None:
        return []
    try:
        raw = zlib.decompress(path.read_bytes())
        if len(raw) % 8:
            return []
        ids = [str(value[0]) for value in struct.iter_unpack("<Q", raw)]
    except Exception:
        return []
    _FULL_DISCOVERY_CACHE[key] = ids
    return list(ids)


def unlock_map(content: str,
               reference_items: list[str] | None = None,
               game: str | None = None) -> tuple[str, int]:
    """Open the whole map, including map discovery, not just city names.

    A full discovery list for the active game is merged with the save's own
    hashes and any other saves supplied by the caller.  This covers original
    maps and keeps discovery from an already-explored modded profile.
    """
    content, a = unlock_cities(content, True)
    content, b = unlock_dealers(content, True)
    content, c = unlock_recruitments(content, True)
    merged = read_discovered_items(content)
    if game:
        merged += full_discovered_ids(game)
    if reference_items:
        merged += list(reference_items)
    if merged:
        merged = list(dict.fromkeys(merged))
        content, d = _replace_array(content, "discovered_items", merged)
    else:
        d = 0
    return content, a + b + c + d


def map_breakdown(full_ids=None, current_ids=None, reference_items=None,
                  source_path: str = "") -> dict:
    """Pure counts behind the "Карта: детали" label.

    Local/modded items are the ids found in other local saves but missing from
    the bundled base map.  ``total`` is the union that ``unlock_map`` writes.
    """
    base = {str(v).strip() for v in (full_ids or []) if str(v).strip()}
    current = {str(v).strip() for v in (current_ids or []) if str(v).strip()}
    local = {str(v).strip() for v in (reference_items or []) if str(v).strip()}
    return {
        "base": len(base),
        "current": len(current),
        "mods": len(local - base),
        "total": len(base | current | local),
        "source": str(source_path or ""),
    }


_UNIT_HEADER = re.compile(
    r'\s*([A-Za-z_][\w]*(?:\.[\w]+)*)\s*:\s*([\w.]+)\s*\{')


def _unit_spans(content: str) -> list[dict]:
    """Light SII unit scanner used to scope fleet edits to owned vehicles."""
    lines = content.splitlines(keepends=True)
    units: list[dict] = []
    stack: list[tuple[dict, int]] = []
    depth = 0
    strip_quotes = re.compile(r'"(?:\\.|[^"\\])*"').sub
    for i, line in enumerate(lines):
        clean = strip_quotes('""', line).split("//")[0]
        match = _UNIT_HEADER.match(line)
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


def _apply_in_units(content: str, unit_ids: set[str] | None,
                    transform, types: tuple[str, ...] = ("vehicle", "trailer")
                    ) -> tuple[str, int]:
    if unit_ids is None:
        return transform(content)
    lines = content.splitlines(keepends=True)
    total = 0
    for unit in reversed(_unit_spans(content)):
        if unit["type"] not in types or unit["id"] not in unit_ids:
            continue
        start, end = unit["start"], unit.get("end", len(lines) - 1)
        block = "".join(lines[start:end + 1])
        edited, count = transform(block)
        if count:
            lines[start:end + 1] = edited.splitlines(keepends=True)
            total += count
    return "".join(lines), total


def _zero_fields(text: str, keys: tuple[str, ...]) -> tuple[str, int]:
    total = 0
    for key in keys:
        text, n = re.subn(rf'(?<![A-Za-z0-9_]){key}:\s*{NUMBER}',
                          lambda m, k=key: k + ": 0", text)
        total += n
    return text, total


def _reset_odometers_block(text: str) -> tuple[str, int]:
    return _zero_fields(text, ("odometer", "integrity_odometer",
                               "trip_distance_km"))


def reset_odometers(content: str,
                    unit_ids: set[str] | None = None) -> tuple[str, int]:
    return _apply_in_units(content, unit_ids, _reset_odometers_block)


def _repair_block(text: str) -> tuple[str, int]:
    """Zero 'unfixable' wear (part replacement) as well as normal wear."""
    text, total = _zero_fields(
        text, ("engine_wear_unfixable", "transmission_wear_unfixable",
               "cabin_wear_unfixable", "chassis_wear_unfixable",
               "body_wear_unfixable", "paint_wear_unfixable"))
    text, n = re.subn(r'(wheels_wear_unfixable\[\d+\]:\s*)' + NUMBER,
                      lambda m: m.group(1) + "0", text)
    return text, total + n


def repair_unfixable(content: str,
                     unit_ids: set[str] | None = None) -> tuple[str, int]:
    return _apply_in_units(content, unit_ids, _repair_block)


def _repair_all_block(text: str) -> tuple[str, int]:
    text, a = _repair_block(text)
    text, b = re.subn(
        rf'(?<![A-Za-z0-9_])(?:chassis|engine|transmission|cabin|body|paint)'
        rf'_wear:\s*{NUMBER}',
        lambda m: m.group(0).split(":")[0] + ": 0", text)
    text, c = re.subn(rf'(wheels_wear\[\d+\]:\s*){NUMBER}',
                      lambda m: m.group(1) + "0", text)
    return text, a + b + c


def repair_all_fleet(content: str,
                     unit_ids: set[str] | None = None) -> tuple[str, int]:
    """Repair only real fleet vehicles, never dealer/used-truck offers."""
    return _apply_in_units(content, unit_ids, _repair_all_block)


def _refuel_block(text: str) -> tuple[str, int]:
    """Fuel is sometimes stored as a hex float (&3f800000 == 1.0)."""
    text, n = re.subn(r'(fuel_relative:\s*)' + NUMBER,
                      lambda m: m.group(1) + "1", text)
    text, m = re.subn(r'(fuel_relative:\s*)&[0-9a-fA-F]+',
                      lambda x: x.group(1) + "&3f800000", text)
    return text, n + m


def refuel_all(content: str,
               unit_ids: set[str] | None = None) -> tuple[str, int]:
    return _apply_in_units(content, unit_ids, _refuel_block)


# ─── Validation ───────────────────────────────────────────────────────────────

def _brace_balance(text: str) -> int:
    # Regex stripping is done in C and is fast enough for a 10 MB save.
    stripped = re.sub(r'"(?:\\.|[^"\\])*"', "", text)
    stripped = re.sub(r"//[^\r\n]*", "", stripped)
    return stripped.count("{") - stripped.count("}")


ARRAY_KEYS = ("visited_cities", "visited_cities_count", "unlocked_dealers",
              "unlocked_recruitments", "discovered_items", "companies",
              "cars", "buses")


def _array_state(text: str, key: str) -> tuple[int | None, int]:
    scalar = re.search(rf'^\s*{re.escape(key)}\s*:\s*(\d+)', text, re.M)
    indexed = re.findall(rf'^\s*{re.escape(key)}\s*\[\d+\]\s*:', text, re.M)
    return (int(scalar.group(1)) if scalar else None), len(indexed)


def validate_save_edit(original: str, edited: str) -> tuple[bool, str]:
    """Cheap structural check before a tuner edit is allowed to touch disk."""
    if not edited.lstrip("\ufeff").startswith("SiiNunit"):
        return False, "В файле нет заголовка SiiNunit — правка отменена"
    if _brace_balance(edited) != 0:
        return False, "Нарушен баланс фигурных скобок — правка отменена"
    states = {}
    for key in ARRAY_KEYS:
        old_scalar, old_count = _array_state(original, key)
        new_scalar, new_count = _array_state(edited, key)
        states[key] = (new_scalar, new_count)
        if old_count and not new_count:
            return False, f"Массив {key} пропал — правка отменена"
        if new_scalar is not None and new_scalar != new_count:
            return False, (f"Счётчик {key} ({new_scalar}) не совпадает с числом "
                           f"элементов ({new_count}) — правка отменена")

    if len(edited) < len(original) * 0.8:
        return False, "Файл стал подозрительно коротким — правка отменена"

    if states["visited_cities"][1] != states["visited_cities_count"][1]:
        return False, ("Разная длина visited_cities и visited_cities_count — "
                       "правка отменена")
    return True, ""


# ─── Career vehicle mode ────────────────────────────────────────────────────

VEHICLE_MODES = {
    "ets2": ("truck", "bus"),
    "ats": ("truck", "car"),
}
VEHICLE_MODE_LABELS = {
    "truck": "Грузовик", "bus": "Автобусы", "car": "Легковые авто",
}
_MODE_FLAG_BITS = {"truck": 1, "bus": 16, "car": 32}
# ATS 1.62 saves with all career modes available use exactly this mask.  It is
# only ever OR-ed in, so existing unlock bits are preserved.
_ALL_MODE_FLAGS = 689


def alt_vehicle_mode(game: str) -> str:
    """Non-truck career mode supported by ``game`` ('' when unknown)."""
    modes = VEHICLE_MODES.get(str(game).strip().lower(), ())
    return modes[1] if len(modes) > 1 else ""


def read_vehicle_mode(content: str) -> str:
    """Read the active career mode from the player unit, not from AI drivers."""
    lines = content.splitlines(keepends=True)
    for unit in reversed(_unit_spans(content)):
        if unit["type"] != "player":
            continue
        start, end = unit["start"], unit.get("end", len(lines) - 1)
        block = "".join(lines[start:end + 1])
        match = re.search(r'^\s*my_vehicles_mode\s*:\s*(\w+)', block, re.M)
        if match:
            return match.group(1).lower()
    return ""


def set_vehicle_mode(content: str, mode: str, game: str = "ats") -> tuple[str, int]:
    """Switch the active ETS2 bus / ATS car career mode in the player unit.

    Only the player's two mode fields and the mode flag mask are touched; the
    vehicle arrays, money, skills and every other unit stay byte-for-byte the
    same.  Unsupported game/mode pairs are a no-op.
    """
    game = str(game).strip().lower()
    mode = str(mode).strip().lower()
    if mode not in VEHICLE_MODES.get(game, ()):
        return content, 0

    def update_flags(match: re.Match) -> str:
        current = _clean_int(match.group(2))
        value = current | _MODE_FLAG_BITS[mode]
        if mode != "truck":
            value |= _ALL_MODE_FLAGS
        return match.group(1) + str(value)

    lines = content.splitlines(keepends=True)
    total = 0
    for unit in reversed(_unit_spans(content)):
        if unit["type"] != "player":
            continue
        start, end = unit["start"], unit.get("end", len(lines) - 1)
        block = "".join(lines[start:end + 1])
        block, mine = re.subn(r'(^\s*my_vehicles_mode\s*:\s*)\S+',
                              lambda m: m.group(1) + mode, block, flags=re.M)
        block, assigned = re.subn(r'(^\s*assigned_vehicles_mode\s*:\s*)\S+',
                                  lambda m: m.group(1) + mode, block, flags=re.M)
        block, flags = re.subn(r'(^\s*vehicle_mode_flags\s*:\s*)(\d+)',
                               update_flags, block, flags=re.M)
        count = mine + assigned + flags
        if count:
            lines[start:end + 1] = block.splitlines(keepends=True)
            total += count
    return "".join(lines), total


# ─── config.cfg ──────────────────────────────────────────────────────────────

CONFIG_KEYS = {
    "g_developer": "0",
    "g_console": "0",
    "t_limit_fps": "0",
    "t_locked_fps": "0",
    "g_traffic": "1.0",
    "r_buffer_page_size": "10",
    "g_save_format": "2",
    "g_lang": "en_gb",
}


def config_get(content: str, key: str, default: str = "") -> str:
    m = re.search(rf'^\s*(?:;?\s*)uset\s+{re.escape(key)}\s+"([^"]*)"',
                  content, re.M)
    return m.group(1) if m else default


def config_set(content: str, key: str, value: str) -> str:
    pattern = rf'^([ \t]*;?[ \t]*uset[ \t]+{re.escape(key)}[ \t]+")[^"]*(")'
    if re.search(pattern, content, re.M):
        return re.sub(pattern, lambda m: m.group(1) + str(value) + m.group(2),
                      content, flags=re.M)
    return content.rstrip("\r\n") + f'\nuset {key} "{value}"\n'


def set_language_profile(content: str, language: str) -> tuple[str, int]:
    """g_lang lives in profile.sii; values: ru_ru / en_gb."""
    content, n = re.subn(r'(g_lang:\s*")[^"]*(")',
                         lambda m: m.group(1) + language + m.group(2), content)
    return content, n


def format_diagnostic_report(data: dict) -> str:
    """Format the copied diagnostics report (pure; all IO done by the caller)."""
    def value(key: str, default: str = "—") -> str:
        raw = data.get(key)
        text = str(raw).strip() if raw is not None else ""
        return text or default

    lines = [
        f"{value('app', 'ETS2 Toolset')} — диагностика",
        "=" * 52,
        f"Приложение: {value('app', 'ETS2 Toolset')}",
        f"Версия: {value('version')}",
        f"Режим запуска: {value('mode')}",
        f"ОС: {value('os')}",
        f"Платформа: {value('platform')}",
        f"Игра: {value('game')}",
        f"Путь документации: {value('docs_path')}",
        f"Текущее сохранение: {value('save_path')}",
        f"Текущий профиль: {value('profile')}",
        "",
        "ПЛАГИНЫ (CargoControl.dll):",
    ]
    plugins = data.get("plugins") or []
    if plugins:
        for plugin in plugins:
            lines.append(f"  {str(plugin.get('game', '?'))}: "
                         f"{plugin.get('path', '—')}")
            lines.append(f"    SHA-256: {plugin.get('sha256') or 'не найден'}")
    else:
        lines.append("  не найдены")
    lines += ["", "КАРТА:"]
    map_info = data.get("map") or {}
    lines += [
        f"  Базовая карта: {map_info.get('base', 0)}",
        f"  Моды/локальные сохранения: {map_info.get('mods', 0)}",
        f"  Итого после объединения: {map_info.get('total', 0)}",
        f"  Источник: {map_info.get('source') or '—'}",
        "",
        "game.log.txt (последние ошибки):",
    ]
    errors = data.get("log_errors") or []
    if errors:
        lines += [f"  {line}" for line in errors]
    else:
        lines.append("  ошибок нет")
    lines += ["", f"Обнаружено профилей: {data.get('profile_count', 0)}"]
    return "\n".join(lines) + "\n"
