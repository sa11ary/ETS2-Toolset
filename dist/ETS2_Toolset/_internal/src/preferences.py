"""Small, validated preference store for ETS2 Toolset.

Every value has a safe default and a strict type/range.  A damaged or hand
edited settings file can never crash the UI: :func:`normalize_preferences`
silently drops invalid values and keeps the default.
"""

from __future__ import annotations

DEFAULTS: dict[str, object] = {
    # appearance / feel
    "ui_scale": 1.0,
    "hide_glows": False,
    "instant_buttons": False,
    "reduce_motion": False,
    "instant_scroll": False,
    "scroll_step": 96,
    "scroll_duration": 240,
    "keyboard_shortcuts": True,
    "always_on_top": False,
    "remember_geometry": True,
    "remember_tab": False,
    "remember_profile": False,
    "status_clock": False,
    "show_tips": True,
    "accent_nav": True,
    "compact_cards": False,
    "tooltip_delay": 400,
    # startup / safety
    "auto_load_save": False,
    "toast_ms": 4600,
    "toast_top": False,
    "confirm_edits": False,
    "backup_retention": 10,
    "log_on_start": False,
    "version_on_start": False,
    "game_running_warning": True,
    "save_age_days": 0,
    "auto_refresh": False,
    "refresh_interval_s": 60,
    # lists and sorting
    "mod_sort": "priority",
    "mod_active_only": False,
    "mod_conflicts_only": False,
    "mod_show_version": True,
    "plugin_sort": "file",
    "plugin_enabled_first": False,
    "plugin_show_size": True,
    "trailer_damaged_only": False,
    "recent_limit": 8,
    "order_history_limit": 20,
    # game tooling
    "money_format": "space",
    "money_quick": True,
    "skill_presets": True,
    "graphics_custom": True,
    "overlay_custom_cities": False,
    "overlay_history": True,
    "overlay_hotkey": "F8",
    "order_auto_match": True,
    "log_tail_lines": 200,
    # performance / diagnostics
    "mod_scan_debounce_ms": 320,
    "save_cache": True,
    "catalog_cache": True,
    "low_memory": False,
    "copy_diagnostics": True,
    "backup_browser": True,
    "profile_backup": True,
    "config_backup": True,
    "quick_folders": True,
    "crash_log_button": True,
    "sound_notifications": False,
}

LIMITS: dict[str, tuple[int, int]] = {
    "scroll_step": (24, 240),
    "scroll_duration": (0, 600),
    "tooltip_delay": (0, 2000),
    "backup_retention": (1, 50),
    "save_age_days": (0, 365),
    "refresh_interval_s": (15, 900),
    "recent_limit": (1, 30),
    "order_history_limit": (1, 100),
    "log_tail_lines": (10, 500),
    "mod_scan_debounce_ms": (0, 2000),
    "toast_ms": (1200, 20000),
}

CHOICES: dict[str, tuple[str, ...]] = {
    "mod_sort": ("priority", "name", "category"),
    "plugin_sort": ("file", "name"),
    "money_format": ("space", "raw"),
    "overlay_hotkey": ("F8", "F7", "F6", "F9", "Ctrl+R"),
}

# (section title, [(key, label, kind, extra), ...])
GROUPS: tuple[tuple[str, tuple], ...] = (
    ("ВИД И УДОБСТВО", (
        ("ui_scale", "Масштаб интерфейса", "float", (0.8, 1.3)),
        ("hide_glows", "Скрыть декоративное свечение", "switch", None),
        ("instant_buttons", "Кнопки без анимации", "switch", None),
        ("reduce_motion", "Минимум движения", "switch", None),
        ("status_clock", "Часы в статусе", "switch", None),
        ("show_tips", "Подсказки в списках", "switch", None),
        ("accent_nav", "Акцент на активной вкладке", "switch", None),
        ("compact_cards", "Компактные карточки", "switch", None),
        ("tooltip_delay", "Задержка подсказки, мс", "int", None),
    )),
    ("ПРОКРУТКА И УПРАВЛЕНИЕ", (
        ("instant_scroll", "Мгновенная прокрутка", "switch", None),
        ("scroll_step", "Шаг колеса, px", "int", None),
        ("scroll_duration", "Длительность скролла, мс", "int", None),
        ("keyboard_shortcuts", "Горячие клавиши Ctrl+1..0", "switch", None),
        ("always_on_top", "Поверх всех окон", "switch", None),
    )),
    ("ЗАПУСК И БЕЗОПАСНОСТЬ", (
        ("remember_geometry", "Помнить размер окна", "switch", None),
        ("remember_tab", "Помнить вкладку", "switch", None),
        ("remember_profile", "Помнить профиль", "switch", None),
        ("auto_load_save", "Открывать последнее сохранение", "switch", None),
        ("toast_ms", "Время уведомления, мс", "int", None),
        ("toast_top", "Уведомления сверху", "switch", None),
        ("confirm_edits", "Подтверждать правки сохранения", "switch", None),
        ("backup_retention", "Хранить бэкапов", "int", None),
        ("log_on_start", "Проверять log при старте", "switch", None),
        ("version_on_start", "Проверять версию при старте", "switch", None),
        ("game_running_warning", "Предупреждать об игре", "switch", None),
        ("save_age_days", "Предупреждать о старом сохранении, дней", "int", None),
        ("auto_refresh", "Автообновление списков", "switch", None),
        ("refresh_interval_s", "Интервал обновления, сек", "int", None),
    )),
    ("СПИСКИ", (
        ("mod_sort", "Сортировка модов", "combo", None),
        ("mod_active_only", "Только активные моды", "switch", None),
        ("mod_conflicts_only", "Только конфликты модов", "switch", None),
        ("mod_show_version", "Показывать версии модов", "switch", None),
        ("plugin_sort", "Сортировка плагинов", "combo", None),
        ("plugin_enabled_first", "Включённые плагины сверху", "switch", None),
        ("plugin_show_size", "Размер плагинов", "switch", None),
        ("trailer_damaged_only", "Только повреждённые прицепы", "switch", None),
        ("recent_limit", "Недавних сохранений", "int", None),
        ("order_history_limit", "История заказов", "int", None),
    )),
    ("ИГРА", (
        ("money_format", "Формат денег", "combo", None),
        ("money_quick", "Быстрые суммы (+1к/+1м)", "switch", None),
        ("skill_presets", "Пресеты навыков", "switch", None),
        ("graphics_custom", "Свои cvar в Графике", "switch", None),
        ("overlay_custom_cities", "Свои города маршрутов", "switch", None),
        ("overlay_history", "История маршрутов", "switch", None),
        ("overlay_hotkey", "Клавиша оверлея", "combo", None),
        ("order_auto_match", "Авто-подбор заказа", "switch", None),
        ("log_tail_lines", "Строк лога", "int", None),
    )),
    ("ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС", (
        ("mod_scan_debounce_ms", "Задержка поиска модов, мс", "int", None),
        ("save_cache", "Кэш сохранений", "switch", None),
        ("catalog_cache", "Кэш каталога фур", "switch", None),
        ("low_memory", "Экономия памяти", "switch", None),
        ("copy_diagnostics", "Копирование диагностики", "switch", None),
        ("backup_browser", "Просмотр бэкапов", "switch", None),
        ("profile_backup", "Архив профиля", "switch", None),
        ("config_backup", "Бэкап config.cfg", "switch", None),
        ("quick_folders", "Быстрые папки", "switch", None),
        ("crash_log_button", "Кнопка game.crash.txt", "switch", None),
        ("sound_notifications", "Звук уведомлений", "switch", None),
    )),
)


def normalize_preferences(raw: dict | None) -> dict[str, object]:
    """Return a complete preference dict with only verified values."""
    result = dict(DEFAULTS)
    if not isinstance(raw, dict):
        return result
    for key, default in DEFAULTS.items():
        if key not in raw:
            continue
        value = raw[key]
        if isinstance(default, bool):
            if isinstance(value, bool):
                result[key] = value
        elif isinstance(default, int):
            if isinstance(value, int) and not isinstance(value, bool):
                low, high = LIMITS.get(key, (-10**9, 10**9))
                result[key] = max(low, min(high, value))
        elif isinstance(default, float):
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                low, high = (0.8, 1.3) if key == "ui_scale" else (0.1, 10.0)
                result[key] = max(low, min(high, float(value)))
        elif isinstance(default, str):
            if isinstance(value, str) and value in CHOICES.get(key, (value,)):
                result[key] = value
    return result
