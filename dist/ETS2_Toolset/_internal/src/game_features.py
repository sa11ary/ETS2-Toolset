"""Real game/file features built on top of the safe SII primitives.

Every write feature is a pure function: it takes already-decoded text and
returns ``(edited_text, changed_fields)``.  The caller owns backup-first,
validation and atomic writes.  No feature invents SII keys, no feature touches
memory offsets, and report features never modify anything.

The registry at the bottom is what the UI uses to build the "Фичи" panel, so a
feature can only be exposed after it has a validated implementation here.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Callable

import save_tools

# ─── Generic, conservative SII helpers ───────────────────────────────────────

_UNIT_HEADER = re.compile(
    r'^\s*([A-Za-z_][\w]*(?:\.[\w]+)*)\s*:\s*([\w.]+)\s*\{', re.M)


def _units(text: str, types: tuple[str, ...] = ()) -> list[dict]:
    return [unit for unit in save_tools._unit_spans(text)
            if not types or unit["type"] in types]


def _set_existing_field(text: str, types: tuple[str, ...], keys: tuple[str, ...],
                        value: str, unit_ids: set[str] | None = None) -> tuple[str, int]:
    """Replace a scalar only if that field already exists in the chosen units."""
    lines = text.splitlines(keepends=True)
    changed = 0
    for unit in _units(text, types):
        if unit_ids is not None and unit["id"] not in unit_ids:
            continue
        for index in range(unit["start"], unit["end"] + 1):
            line = lines[index]
            for key in keys:
                if re.match(rf'^\s*{re.escape(key)}\s*:', line):
                    indent = re.match(r"^\s*", line).group(0)
                    newline = "\r\n" if line.endswith("\r\n") else "\n"
                    lines[index] = f"{indent}{key}: {value}{newline}"
                    changed += 1
                    break
    return "".join(lines), changed


def _set_existing_field_in_ids(text: str, unit_ids: set[str],
                               keys: tuple[str, ...], value: str) -> tuple[str, int]:
    lines = text.splitlines(keepends=True)
    changed = 0
    for unit in save_tools._unit_spans(text):
        if unit["id"] not in unit_ids:
            continue
        for index in range(unit["start"], unit["end"] + 1):
            line = lines[index]
            for key in keys:
                if re.match(rf'^\s*{re.escape(key)}\s*:', line):
                    indent = re.match(r"^\s*", line).group(0)
                    newline = "\r\n" if line.endswith("\r\n") else "\n"
                    lines[index] = f"{indent}{key}: {value}{newline}"
                    changed += 1
                    break
    return "".join(lines), changed


def _ids_of_type(text: str, *types: str) -> set[str]:
    # Modded and later-game saves store recruited drivers as ``driver_ai``;
    # older ones use ``driver``.  Both are real drivers, not new unit types.
    expanded = tuple("driver_ai" if item == "driver" else item for item in types)
    return {unit["id"] for unit in _units(text, expanded)}


def _zero_logs(text: str) -> tuple[str, int]:
    return _set_existing_field(
        text, ("profit_log",),
        ("stats_data", "acc_distance_free", "acc_distance_on_job", "history_age"),
        "0")


def _dedupe_array(text: str, key: str) -> tuple[str, int]:
    values = save_tools._array_values(text, key)
    unique = list(dict.fromkeys(values))
    if len(unique) == len(values) and values:
        return text, 0
    if not values:
        return text, 0
    return save_tools._replace_array(text, key, unique)


# ─── Economy and skills ──────────────────────────────────────────────────────

def money_max(text: str) -> tuple[str, int]:
    return save_tools.set_money(text, "999999999")


def money_million(text: str) -> tuple[str, int]:
    current = save_tools.read_money(text)
    amount = save_tools.money_preset(current, mode="add", amount=1_000_000)
    return save_tools.set_money(text, str(amount if amount is not None else 1_000_000))


def money_billion(text: str) -> tuple[str, int]:
    current = save_tools.read_money(text)
    amount = save_tools.money_preset(current, mode="add", amount=1_000_000_000)
    return save_tools.set_money(text, str(amount if amount is not None else 1_000_000_000))


def money_half(text: str) -> tuple[str, int]:
    current = save_tools.read_money(text)
    return save_tools.set_money(text, str(max(0, current // 2)))


def xp_max(text: str) -> tuple[str, int]:
    return save_tools.set_experience(text, "1000000000")


def xp_million(text: str) -> tuple[str, int]:
    current = save_tools.read_player_xp(text)
    return save_tools.set_experience(text, str(current + 1_000_000))


def level_max(text: str) -> tuple[str, int]:
    return save_tools.set_level(text, 100)


def skills_truck_max(text: str) -> tuple[str, int]:
    values = {key: save_tools.MAX_SKILL for key in save_tools.SKILL_KEYS}
    values["adr"] = save_tools.MAX_ADR
    return save_tools.set_skills(text, values)


def skills_bus_max(text: str) -> tuple[str, int]:
    values = {key: save_tools.BUS_SKILL_MAX_LEVEL[key]
              for key in save_tools.BUS_SKILL_KEYS}
    return save_tools.set_skills(text, values)


def skills_professional(text: str) -> tuple[str, int]:
    values = {key: 3 for key in save_tools.SKILL_KEYS}
    values["adr"] = 0
    return save_tools.set_skills(text, values)


def skills_eco(text: str) -> tuple[str, int]:
    values = {key: 1 for key in save_tools.SKILL_KEYS}
    values["long_dist"] = save_tools.MAX_SKILL
    values["mechanical"] = save_tools.MAX_SKILL
    values["adr"] = 0
    return save_tools.set_skills(text, values)


def skills_adr_only(text: str) -> tuple[str, int]:
    return save_tools.set_skills(text, {"adr": save_tools.MAX_ADR})


def skills_reset(text: str) -> tuple[str, int]:
    values = {key: 0 for key in save_tools.SKILL_KEYS}
    values["adr"] = 0
    return save_tools.set_skills(text, values)


def drivers_skills_max(text: str) -> tuple[str, int]:
    ids = _ids_of_type(text, "driver")
    values = {key: save_tools.MAX_SKILL for key in save_tools.SKILL_KEYS}
    values["adr"] = save_tools.MAX_ADR
    return save_tools.set_skills(text, values, driver_ids=ids)


def drivers_adr_max(text: str) -> tuple[str, int]:
    ids = _ids_of_type(text, "driver")
    return save_tools.set_skills(text, {"adr": save_tools.MAX_ADR}, driver_ids=ids)


def drivers_xp_max(text: str) -> tuple[str, int]:
    ids = _ids_of_type(text, "driver")
    return _set_existing_field_in_ids(text, ids, ("experience_points",), "1000000")


def driver_skill_set(text: str, driver_id: str, key: str,
                     value: int) -> tuple[str, int]:
    keys = save_tools.SKILL_KEYS + ("adr",)
    if key not in keys:
        raise ValueError("Неизвестный навык водителя")
    maximum = save_tools.SKILL_MAX_LEVEL[key]
    level = max(0, min(int(value), maximum))
    return save_tools.set_skills(text, {key: level}, driver_ids={driver_id})


def driver_xp_set(text: str, driver_id: str, value: int) -> tuple[str, int]:
    return _set_existing_field_in_ids(text, {driver_id},
                                      ("experience_points",), str(max(0, int(value))))


# ─── Fleet maintenance ───────────────────────────────────────────────────────

def repair_all(text: str) -> tuple[str, int]:
    return save_tools.repair_all_fleet(text)


def repair_unfixable(text: str) -> tuple[str, int]:
    return save_tools.repair_unfixable(text)


def repair_trucks_only(text: str) -> tuple[str, int]:
    ids = _ids_of_type(text, "vehicle")
    return save_tools.repair_all_fleet(text, unit_ids=ids)


def repair_trailers_only(text: str) -> tuple[str, int]:
    ids = _ids_of_type(text, "trailer")
    return save_tools.repair_all_fleet(text, unit_ids=ids)


def repair_one(text: str, unit_id: str) -> tuple[str, int]:
    if unit_id not in _ids_of_type(text, "vehicle", "trailer"):
        raise ValueError("Выбранный транспорт не найден в сохранении")
    return save_tools.repair_all_fleet(text, unit_ids={unit_id})


def refuel_all(text: str) -> tuple[str, int]:
    return save_tools.refuel_all(text)


def refuel_half(text: str) -> tuple[str, int]:
    return _set_existing_field(text, ("vehicle", "trailer"),
                               ("fuel_relative",), "&3f000000")


def refuel_trucks_only(text: str) -> tuple[str, int]:
    return _set_existing_field(text, ("vehicle",), ("fuel_relative",), "&3f800000")


def refuel_trailers_only(text: str) -> tuple[str, int]:
    return _set_existing_field(text, ("trailer",), ("fuel_relative",), "&3f800000")


def refuel_one(text: str, unit_id: str) -> tuple[str, int]:
    if unit_id not in _ids_of_type(text, "vehicle", "trailer"):
        raise ValueError("Выбранный транспорт не найден в сохранении")
    return _set_existing_field_in_ids(text, {unit_id}, ("fuel_relative",),
                                      "&3f800000")


def odometers_all(text: str) -> tuple[str, int]:
    return save_tools.reset_odometers(text)


def odometers_trucks(text: str) -> tuple[str, int]:
    return save_tools.reset_odometers(text, _ids_of_type(text, "vehicle"))


def odometers_trailers(text: str) -> tuple[str, int]:
    return save_tools.reset_odometers(text, _ids_of_type(text, "trailer"))


def odometer_one(text: str, unit_id: str) -> tuple[str, int]:
    if unit_id not in _ids_of_type(text, "vehicle", "trailer"):
        raise ValueError("Выбранный транспорт не найден в сохранении")
    return save_tools.reset_odometers(text, {unit_id})


def profit_logs_reset(text: str) -> tuple[str, int]:
    return _zero_logs(text)


def profit_log_reset_one(text: str, unit_id: str) -> tuple[str, int]:
    """Reset the profit log referenced by one owned truck's ``profit_log``."""
    lines = text.splitlines(keepends=True)
    target = ""
    for unit in _units(text, ("vehicle",)):
        if unit["id"] != unit_id:
            continue
        for index in range(unit["start"], unit["end"] + 1):
            found = re.search(r'^\s*profit_log\s*:\s*([\w.]+)', lines[index])
            if found:
                target = found.group(1)
                break
    if not target:
        return text, 0
    lines = text.splitlines(keepends=True)
    changed = 0
    for unit in _units(text, ("profit_log",)):
        if unit["id"] != target:
            continue
        for index in range(unit["start"], unit["end"] + 1):
            line = lines[index]
            for key in ("stats_data", "acc_distance_free",
                        "acc_distance_on_job", "history_age"):
                if re.match(rf'^\s*{key}\s*:', line):
                    indent = re.match(r"^\s*", line).group(0)
                    newline = "\r\n" if line.endswith("\r\n") else "\n"
                    lines[index] = f"{indent}{key}: 0{newline}"
                    changed += 1
                    break
    return "".join(lines), changed


# ─── Map, garages, crash safety ──────────────────────────────────────────────

def discovery_only(text: str) -> tuple[str, int]:
    """Open discovered road items without changing cities/dealers/recruits."""
    merged = save_tools.read_discovered_items(text)
    if not merged:
        return text, 0
    return save_tools._replace_array(text, "discovered_items",
                                     list(dict.fromkeys(merged)))


def map_full(text: str, game: str = "ets2") -> tuple[str, int]:
    return save_tools.unlock_map(text, game=game)


def map_dedupe(text: str) -> tuple[str, int]:
    # visited_cities and visited_cities_count are PARALLEL arrays.  Deduping
    # them independently desynchronises the count and fails validate_save_edit,
    # so keep one entry per city in both arrays at the same positions.
    total = 0
    edited = text
    cities = save_tools._array_values(edited, "visited_cities")
    counts = save_tools._array_values(edited, "visited_cities_count")
    if cities and len(cities) == len(counts):
        pairs: dict[str, str] = {}
        for city, count in zip(cities, counts):
            pairs.setdefault(city, count)
        if len(pairs) < len(cities):
            edited, a = save_tools._replace_array(
                edited, "visited_cities", list(pairs))
            edited, b = save_tools._replace_array(
                edited, "visited_cities_count", [pairs[city] for city in pairs])
            total += a + b
    for key in ("discovered_items", "unlocked_dealers", "unlocked_recruitments"):
        edited, count = _dedupe_array(edited, key)
        total += count
    return edited, total


def garages_open_all(text: str) -> tuple[str, int]:
    return save_tools.unlock_garages(text)


def garages_repair_placeholders(text: str) -> tuple[str, int]:
    return save_tools.repair_garage_placeholders(text)


def garages_clear_dangling(text: str) -> tuple[str, int]:
    known = {unit["id"] for unit in save_tools._unit_spans(text)}
    lines = text.splitlines(keepends=True)
    changed = 0
    for unit in _units(text, ("garage",)):
        for index in range(unit["start"], unit["end"] + 1):
            match = re.match(r'^(\s*(?:vehicles|drivers)\[\d+\]\s*:\s*)([\w.]+)',
                             lines[index])
            if not match or match.group(2) == "null" or match.group(2) in known:
                continue
            newline = "\r\n" if lines[index].endswith("\r\n") else "\n"
            lines[index] = match.group(1) + "null" + newline
            changed += 1
    return "".join(lines), changed


def crash_repair_all(text: str) -> tuple[str, int]:
    edited, counts = save_tools.repair_crash_risks(text)
    return edited, int(sum(counts.values()))


def paths_absolute(text: str) -> tuple[str, int]:
    return save_tools.repair_absolute_data_paths(text)


def career_mode_truck(text: str, game: str = "ats") -> tuple[str, int]:
    return save_tools.set_vehicle_mode(text, "truck", game)


def career_mode_alt(text: str, game: str = "ats") -> tuple[str, int]:
    mode = save_tools.alt_vehicle_mode(game)
    if not mode:
        return text, 0
    return save_tools.set_vehicle_mode(text, mode, game)


# ─── config.cfg ──────────────────────────────────────────────────────────────

def _config_set(text: str, key: str, value: str) -> tuple[str, int]:
    if key not in save_tools.CONFIG_KEYS:
        raise ValueError("Незнакомый cvar — правка отменена")
    before = save_tools.config_get(text, key)
    return save_tools.config_set(text, key, value), int(before != value)


def _config_set_preset(text: str, key: str, value: str) -> tuple[str, int]:
    if not re.fullmatch(r"[A-Za-z_][\w.]*", key):
        raise ValueError("Некорректный cvar в пресете")
    before = save_tools.config_get(text, key)
    return save_tools.config_set(text, key, value), int(before != value)


def config_console_on(text: str) -> tuple[str, int]:
    edited, a = _config_set(text, "g_developer", "1")
    edited, b = _config_set(edited, "g_console", "1")
    return edited, a + b


def config_console_off(text: str) -> tuple[str, int]:
    edited, a = _config_set(text, "g_developer", "0")
    edited, b = _config_set(edited, "g_console", "0")
    return edited, a + b


def config_plaintext_saves(text: str) -> tuple[str, int]:
    return _config_set(text, "g_save_format", "2")


def config_binary_saves(text: str) -> tuple[str, int]:
    return _config_set(text, "g_save_format", "0")


def config_fps_unlimited(text: str) -> tuple[str, int]:
    edited, a = _config_set(text, "t_limit_fps", "0")
    return _config_set(edited, "t_locked_fps", "0")[0], a


def config_fps_60(text: str) -> tuple[str, int]:
    edited, a = _config_set(text, "t_limit_fps", "1")
    return _config_set(edited, "t_locked_fps", "60")[0], a


def config_fps_120(text: str) -> tuple[str, int]:
    edited, a = _config_set(text, "t_limit_fps", "1")
    return _config_set(edited, "t_locked_fps", "120")[0], a


def config_traffic_off(text: str) -> tuple[str, int]:
    return _config_set(text, "g_traffic", "0.0")


def config_traffic_full(text: str) -> tuple[str, int]:
    return _config_set(text, "g_traffic", "1.0")


def config_page_size_20(text: str) -> tuple[str, int]:
    return _config_set(text, "r_buffer_page_size", "20")


def config_page_size_default(text: str) -> tuple[str, int]:
    return _config_set(text, "r_buffer_page_size", "10")


def config_dedupe(text: str) -> tuple[str, int]:
    """Collapse duplicate ``uset`` lines, keeping the last value for each key."""
    lines = text.splitlines(keepends=True)
    seen: dict[str, int] = {}
    for index, line in enumerate(lines):
        match = re.match(r'^\s*;?\s*uset\s+([\w.]+)\s+', line)
        if match:
            seen[match.group(1)] = index
    drop = set()
    keys = list(seen)
    for key in keys:
        hits = [i for i, line in enumerate(lines)
                if re.match(rf'^\s*;?\s*uset\s+{re.escape(key)}\s+', line)]
        drop.update(hits[:-1])
    if not drop:
        return text, 0
    return "".join(line for i, line in enumerate(lines) if i not in drop), len(drop)


def config_graphics_preset(text: str, name: str) -> tuple[str, int]:
    preset = save_tools.GRAPHICS_PRESETS.get(name)
    if not preset:
        raise ValueError("Неизвестный пресет графики")
    edited, changed = text, 0
    for key, value in preset.items():
        # Preset keys come from the game's own documented cvar table; they are
        # safe even though they are not part of the small manual-edit whitelist.
        edited, count = _config_set_preset(edited, key, str(value))
        changed += count
    return edited, changed


def config_fps_preset(text: str, name: str) -> tuple[str, int]:
    preset = save_tools.FPS_PRESETS.get(name)
    if not preset:
        raise ValueError("Неизвестный FPS-пресет")
    edited, changed = text, 0
    for key, value in preset.items():
        edited, count = _config_set_preset(edited, key, str(value))
        changed += count
    return edited, changed


# ─── profile.sii ─────────────────────────────────────────────────────────────

def _active_mods(text: str) -> list[str]:
    return re.findall(r'active_mods\[\d+\]\s*:\s*"([^"]+)"', text)


def _set_active_mods(text: str, keys: list[str]) -> tuple[str, int]:
    keys = list(dict.fromkeys(str(key) for key in keys))
    lines = text.splitlines(keepends=True)
    scalar = next((i for i, line in enumerate(lines)
                   if re.match(r'^\s*active_mods\s*:\s*\d+\s*$', line)), None)
    indexed = [i for i, line in enumerate(lines)
               if re.match(r'^\s*active_mods\[\d+\]\s*:', line)]
    if scalar is None and not indexed:
        return text, 0
    first = scalar if scalar is not None else indexed[0]
    last = max(indexed) if indexed else scalar
    indent = re.match(r"^\s*", lines[first]).group(0)
    newline = "\r\n" if lines[first].endswith("\r\n") else "\n"
    replacement = [f"{indent}active_mods: {len(keys)}{newline}"]
    replacement += [f'{indent}active_mods[{i}]: "{key}"{newline}'
                    for i, key in enumerate(keys)]
    lines[first:last + 1] = replacement
    return "".join(lines), len(keys)


def profile_language_ru(text: str) -> tuple[str, int]:
    return save_tools.set_language_profile(text, "ru_ru")


def profile_language_en(text: str) -> tuple[str, int]:
    return save_tools.set_language_profile(text, "en_gb")


def profile_mods_dedupe(text: str) -> tuple[str, int]:
    keys = _active_mods(text)
    unique = list(dict.fromkeys(keys))
    if len(unique) == len(keys):
        return text, 0
    return _set_active_mods(text, unique)


def profile_mods_sort(text: str) -> tuple[str, int]:
    keys = sorted(_active_mods(text), key=str.lower)
    return _set_active_mods(text, keys)


def profile_mods_reverse(text: str) -> tuple[str, int]:
    return _set_active_mods(text, list(reversed(_active_mods(text))))


def profile_mods_clear(text: str) -> tuple[str, int]:
    return _set_active_mods(text, [])


def profile_mods_set(text: str, keys: list[str]) -> tuple[str, int]:
    return _set_active_mods(text, keys)


def profile_mods_activate(text: str, key: str) -> tuple[str, int]:
    keys = _active_mods(text)
    if key in keys:
        return text, 0
    return _set_active_mods(text, keys + [key])


def profile_mods_deactivate(text: str, key: str) -> tuple[str, int]:
    keys = _active_mods(text)
    if key not in keys:
        return text, 0
    return _set_active_mods(text, [item for item in keys if item != key])


# ─── Read-only reports ───────────────────────────────────────────────────────

def report_inventory(text: str) -> str:
    counts: dict[str, int] = {}
    for unit in save_tools._unit_spans(text):
        counts[unit["type"]] = counts.get(unit["type"], 0) + 1
    labels = (("vehicle", "Грузовики"), ("trailer", "Прицепы"),
              ("bus", "Автобусы"), ("car", "Легковые"), ("driver", "Водители"))
    lines = [f"{label}: {counts.get(key, 0)}" for key, label in labels]
    return "Инвентарь:\n" + "\n".join(lines)


def report_duplicate_ids(text: str) -> str:
    seen: dict[str, int] = {}
    for unit in save_tools._unit_spans(text):
        seen[unit["id"]] = seen.get(unit["id"], 0) + 1
    duplicates = sorted(key for key, count in seen.items() if count > 1)
    return ("Повторных ID нет" if not duplicates else
            "Повторяющиеся ID:\n" + "\n".join(duplicates[:40]))


def report_garages(text: str) -> str:
    opened, total = save_tools.garage_unlock_stats(text)
    broken = len(save_tools._garage_ids_needing_open(text))
    return (f"Открыто гаражей: {opened} из {total}\n"
            f"Требуют починки: {broken}\n"
            f"Битых data_path: {save_tools.broken_data_path_count(text)}")


def report_map(text: str) -> str:
    cities = save_tools._array_values(text, "visited_cities")
    dealers = save_tools._array_values(text, "unlocked_dealers")
    discovered = save_tools.read_discovered_items(text)
    return (f"Посещено городов: {len(cities)}\n"
            f"Открыто дилеров: {len(dealers)}\n"
            f"Точек discovery: {len(discovered)}")


def report_skills(text: str) -> str:
    skills = save_tools.read_skills(text)
    return "Навыки:\n" + "\n".join(
        f"  {key}: {value}" for key, value in sorted(skills.items()))


def report_drivers(text: str) -> str:
    ids = sorted(_ids_of_type(text, "driver"))
    return (f"Водителей в сохранении: {len(ids)}\n"
            + "\n".join(f"  {item}" for item in ids[:30]))


def report_config(text: str) -> str:
    keys = ("g_developer", "g_console", "g_save_format", "t_limit_fps",
            "t_locked_fps", "g_traffic", "r_buffer_page_size", "g_lang")
    return "config.cfg:\n" + "\n".join(
        f"  {key} = {save_tools.config_get(text, key, '—')}" for key in keys)


def report_mods(text: str) -> str:
    keys = _active_mods(text)
    duplicates = len(keys) - len(set(keys))
    return (f"Активных модов: {len(keys)}\n"
            f"Дубликатов: {duplicates}\n"
            + "\n".join(f"  {key}" for key in keys[:30]))


def report_crash_risks(text: str) -> str:
    _, counts = save_tools.repair_crash_risks(text)
    return ("Риски краша:\n"
            f"  битые data_path: {counts.get('data_paths', 0)}\n"
            f"  пустые гаражи: {counts.get('garages', 0)}")


# ─── Registry ────────────────────────────────────────────────────────────────

@dataclass(frozen=True)
class Feature:
    key: str
    name: str
    group: str
    kind: str          # save | config | profile | report
    fn: Callable
    hint: str = ""


FEATURES: tuple[Feature, ...] = (
    #Economy / skills
    Feature("money_max", "Деньги: максимум", "Карьера", "save", money_max),
    Feature("money_million", "Деньги: +1 млн", "Карьера", "save", money_million),
    Feature("money_billion", "Деньги: +1 млрд", "Карьера", "save", money_billion),
    Feature("money_half", "Деньги: оставить половину", "Карьера", "save", money_half),
    Feature("xp_max", "Опыт: максимум", "Карьера", "save", xp_max),
    Feature("xp_million", "Опыт: +1 млн", "Карьера", "save", xp_million),
    Feature("level_max", "Уровень: 100", "Карьера", "save", level_max),
    Feature("skills_truck_max", "Навыки фур: максимум", "Навыки", "save", skills_truck_max),
    Feature("skills_bus_max", "Навыки автобусов: максимум", "Навыки", "save", skills_bus_max),
    Feature("skills_professional", "Навыки: профи (3)", "Навыки", "save", skills_professional),
    Feature("skills_eco", "Навыки: эко-дальнобой", "Навыки", "save", skills_eco),
    Feature("skills_adr_only", "Только ADR 7", "Навыки", "save", skills_adr_only),
    Feature("skills_reset", "Сбросить навыки", "Навыки", "save", skills_reset),
    Feature("drivers_skills_max", "Водители: все навыки", "Водители", "save", drivers_skills_max),
    Feature("drivers_adr_max", "Водители: ADR 7", "Водители", "save", drivers_adr_max),
    Feature("drivers_xp_max", "Водители: опыт 1 млн", "Водители", "save", drivers_xp_max),
    #Fleet
    Feature("repair_all", "Починить весь автопарк", "Автопарк", "save", repair_all),
    Feature("repair_unfixable", "Убрать неремонтируемый износ", "Автопарк", "save", repair_unfixable),
    Feature("repair_trucks", "Починить только фуры", "Автопарк", "save", repair_trucks_only),
    Feature("repair_trailers", "Починить только прицепы", "Автопарк", "save", repair_trailers_only),
    Feature("refuel_all", "Заправить всё", "Автопарк", "save", refuel_all),
    Feature("refuel_half", "Топливо: половина бака", "Автопарк", "save", refuel_half),
    Feature("refuel_trucks", "Заправить только фуры", "Автопарк", "save", refuel_trucks_only),
    Feature("refuel_trailers", "Заправить только прицепы", "Автопарк", "save", refuel_trailers_only),
    Feature("odometers_all", "Одометры: всё в ноль", "Автопарк", "save", odometers_all),
    Feature("odometers_trucks", "Одометры фур в ноль", "Автопарк", "save", odometers_trucks),
    Feature("odometers_trailers", "Одометры прицепов в ноль", "Автопарк", "save", odometers_trailers),
    Feature("profit_logs_reset", "Сбросить всю статистику рейсов", "Автопарк", "save", profit_logs_reset),
    #Map / safety
    Feature("discovery_only", "Только discovery карты", "Карта", "save", discovery_only),
    Feature("map_dedupe", "Убрать дубли карты", "Карта", "save", map_dedupe),
    Feature("garages_open_all", "Открыть все гаражи", "Гаражи", "save", garages_open_all),
    Feature("garages_repair", "Починить пустые гаражи", "Гаражи", "save", garages_repair_placeholders),
    Feature("garages_clear", "Убрать висячие ссылки гаражей", "Гаражи", "save", garages_clear_dangling),
    Feature("crash_repair", "Авто-починка рисков краша", "Безопасность", "save", crash_repair_all),
    Feature("paths_absolute", "Сделать data_path абсолютными", "Безопасность", "save", paths_absolute),
    Feature("career_truck", "Режим: грузовики", "Карьера", "save", career_mode_truck),
    Feature("career_alt", "Режим: автобусы/авто", "Карьера", "save", career_mode_alt),
    #Config
    Feature("console_on", "Включить консоль ( ~ )", "Config", "config", config_console_on),
    Feature("console_off", "Выключить консоль", "Config", "config", config_console_off),
    Feature("plaintext_saves", "SII в текстовом формате", "Config", "config", config_plaintext_saves),
    Feature("binary_saves", "SII в бинарном формате", "Config", "config", config_binary_saves),
    Feature("fps_unlimited", "FPS: без лимита", "Config", "config", config_fps_unlimited),
    Feature("fps_60", "FPS: 60", "Config", "config", config_fps_60),
    Feature("fps_120", "FPS: 120", "Config", "config", config_fps_120),
    Feature("traffic_off", "Трафик: выключить", "Config", "config", config_traffic_off),
    Feature("traffic_full", "Трафик: 100%", "Config", "config", config_traffic_full),
    Feature("page_size_20", "Буфер страниц: 20", "Config", "config", config_page_size_20),
    Feature("page_size_default", "Буфер страниц: 10", "Config", "config", config_page_size_default),
    Feature("config_dedupe", "Убрать дубли cvar", "Config", "config", config_dedupe),
    Feature("graphics_low", "Графика: низкая", "Config", "config",
            lambda text: config_graphics_preset(text, "Низкие")),
    Feature("graphics_ultra", "Графика: ультра", "Config", "config",
            lambda text: config_graphics_preset(text, "Ультра")),
    Feature("fps_best", "Пресет: лучший FPS", "Config", "config",
            lambda text: config_fps_preset(text, "Лучший FPS")),
    Feature("fps_quality", "Пресет: лучшее качество", "Config", "config",
            lambda text: config_fps_preset(text, "Лучшее качество")),
    #Profile
    Feature("lang_ru", "Язык профиля: русский", "Профиль", "profile", profile_language_ru),
    Feature("lang_en", "Язык профиля: английский", "Профиль", "profile", profile_language_en),
    Feature("mods_dedupe", "Моды: убрать дубли", "Профиль", "profile", profile_mods_dedupe),
    Feature("mods_sort", "Моды: сортировка A–Z", "Профиль", "profile", profile_mods_sort),
    Feature("mods_reverse", "Моды: обратный порядок", "Профиль", "profile", profile_mods_reverse),
    Feature("mods_clear", "Моды: очистить список", "Профиль", "profile", profile_mods_clear),
    #Reports
    Feature("report_inventory", "Отчёт: инвентарь", "Отчёты", "report", report_inventory),
    Feature("report_duplicates", "Отчёт: повторные ID", "Отчёты", "report", report_duplicate_ids),
    Feature("report_garages", "Отчёт: гаражи", "Отчёты", "report", report_garages),
    Feature("report_map", "Отчёт: карта", "Отчёты", "report", report_map),
    Feature("report_skills", "Отчёт: навыки", "Отчёты", "report", report_skills),
    Feature("report_drivers", "Отчёт: водители", "Отчёты", "report", report_drivers),
    Feature("report_config", "Отчёт: config.cfg", "Отчёты", "report", report_config),
    Feature("report_mods", "Отчёт: активные моды", "Отчёты", "report", report_mods),
    Feature("report_crash", "Отчёт: риски краша", "Отчёты", "report", report_crash_risks),
)

FEATURE_BY_KEY = {feature.key: feature for feature in FEATURES}


def feature_groups() -> list[str]:
    seen: dict[str, None] = {}
    for feature in FEATURES:
        seen.setdefault(feature.group, None)
    return list(seen)
