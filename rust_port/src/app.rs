//! egui/eframe front-end for the Rust port.
//!
//! This is a 1:1 interaction port of the Python customtkinter UI: same sidebar
//! entries (drawn as vector icons), page titles/subtitles, cards, buttons,
//! inputs and flows.  All edits still go through backup-first validation; the
//! Python EXEs remain untouched.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use egui::{Color32, RichText, Stroke};
use flate2::read::ZlibDecoder;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::ctk;
use crate::dlc_manager;
use crate::game_features::{self, FEATURES};
use crate::mod_order;
use crate::nav_icons::NavIcon;
use crate::native_dialogs;
use crate::order_history::OrderHistory;
use crate::paths;
use crate::plugin_manager::GamePlugin;
use crate::preferences;
use crate::save_manager;
use crate::save_tools;
use crate::sii;
use crate::sii_binary;
use crate::theme;
use crate::truck_catalog::TruckCatalog;
use crate::truck_purchase::{self, PurchaseReport, TruckOption};
use crate::version_check;

const APP_NAME: &str = "ETS2 Toolset";

/// Defaults baked into the binary: the one-file EXE keeps Python-like
/// auto-load even when it is copied somewhere without a settings file.
const EMBEDDED_SETTINGS: &str = include_str!("../app_settings.json");

/// Helper processes must not flash a console window when the GUI-only EXE is
/// started from Explorer.  Python uses `CREATE_NO_WINDOW` for the same calls.
#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    command.creation_flags(CREATE_NO_WINDOW);
}
#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}
const APP_VERSION: &str = "1.1.0";
const HOTKEY_PRESETS: [&str; 5] = [
    "ctrl+f1",
    "ctrl+f2",
    "alt+r",
    "ctrl+shift+r",
    "ctrl+alt+r",
];

fn hotkey_preset_index(value: &str) -> u8 {
    HOTKEY_PRESETS
        .iter()
        .position(|preset| preset.eq_ignore_ascii_case(value.trim()))
        .unwrap_or(0) as u8
}

fn custom_cities_file() -> PathBuf {
    home_documents().join(".ets2_toolset").join("route_cities.json")
}

fn read_custom_cities() -> Option<Vec<String>> {
    let text = fs::read_to_string(custom_cities_file()).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    let data: Value = serde_json::from_str(text).ok()?;
    let values = match &data {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map.get("cities")?.as_array()?.clone(),
        _ => return None,
    };
    let cities: Vec<String> = values
        .iter()
        .filter_map(|item| item.as_str())
        .map(str::trim)
        .filter(|city| !city.is_empty())
        .map(str::to_string)
        .collect();
    (cities.len() >= 2).then_some(cities)
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_cubic(t: f32) -> f32 {
    t * t * t
}

/// Toast slide progress.  Deliberately uses a non-overshooting ease: a bounce
/// past 1.0 pulled the window back over the screen edge and made the text look
/// like it was sliding out of the card.
fn toast_slide(elapsed_ms: u64, lifetime_ms: u64, animations: bool) -> f32 {
    if !animations {
        return 1.0;
    }
    if elapsed_ms < 320 {
        ease_out_cubic(elapsed_ms as f32 / 320.0).clamp(0.0, 1.0)
    } else if elapsed_ms < lifetime_ms {
        1.0
    } else {
        (1.0 - ease_in_cubic(((elapsed_ms - lifetime_ms).min(260)) as f32 / 260.0))
            .clamp(0.0, 1.0)
    }
}

/// Horizontal anchor offset for a toast at `slide` progress.
fn toast_offset_x(slide: f32) -> f32 {
    440.0 + (-26.0 - 440.0) * slide.clamp(0.0, 1.0)
}

/// Toast badge size and the gap before the text column.  The badge is painted
/// directly on the canvas, so the horizontal layout must explicitly reserve
/// its width or the first letters slide under the icon.
const TOAST_BADGE: f32 = 34.0;
const TOAST_GAP: f32 = 12.0;
/// Base outer height: top margin + badge + gap + progress + a small lower
/// margin.  Longer messages add rows on top of this, so the frame always hugs
/// the text instead of clipping it or leaving an empty strip underneath.
const TOAST_BASE_HEIGHT: f32 = 96.0;
const TOAST_TITLE_WIDTH: f32 = 318.0;
const TOAST_MESSAGE_WIDTH: f32 = 368.0;

/// Add invisible break opportunities so long paths and identifiers wrap inside
/// the toast instead of running past the frame.
fn toast_display_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut run = 0;
    for ch in text.chars() {
        out.push(ch);
        run += 1;
        if run >= 24 || matches!(ch, '\\' | '/' | '_' | '-' | ' ' | ':') {
            out.push('\u{200b}');
            run = 0;
        }
    }
    out
}

/// Number of wrapped rows for a toast text, measured with the same width the
/// label uses.  `break_anywhere` mirrors the soft breaks inserted above.
fn toast_text_rows(ctx: &egui::Context, text: &str, size: f32, width: f32) -> usize {
    let mut job = egui::text::LayoutJob::default();
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        break_anywhere: true,
        ..egui::text::TextWrapping::wrap_at_width(width)
    };
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::new(size, egui::FontFamily::Proportional),
            color: Color32::WHITE,
            ..Default::default()
        },
    );
    ctx.fonts_mut(|fonts| fonts.layout_job(job)).rows.len().max(1)
}

/// Outer toast height for the actual message: one title row plus every wrapped
/// message row, with the fixed bottom cut directly under the progress bar.
fn toast_height(ctx: &egui::Context, toast: &Toast) -> f32 {
    let title = toast_display_text(&toast.title);
    let message = toast_display_text(&toast.message);
    let rows = toast_text_rows(ctx, &title, 13.5, TOAST_TITLE_WIDTH)
        + toast_text_rows(ctx, &message, 11.5, TOAST_MESSAGE_WIDTH);
    (TOAST_BASE_HEIGHT + rows.saturating_sub(2) as f32 * 14.0).min(180.0)
}

/// Restore the tab only when the preference is on and the stored key still
/// exists in the current 10-tab navigation.
fn remembered_tab_index(settings: &Value, prefs: &BTreeMap<String, Value>) -> usize {
    if !ToolsetApp::pref_bool(prefs, "remember_tab") {
        return 0;
    }
    settings
        .get("remembered_tab")
        .and_then(Value::as_str)
        .and_then(|key| TABS.iter().position(|tab| tab.key == key))
        .unwrap_or(0)
}

/// Restore the profile id; the startup snapshot validates it against the
/// real profile list and falls back to the first profile when it is stale.
fn remembered_profile_id(settings: &Value, prefs: &BTreeMap<String, Value>) -> String {
    if !ToolsetApp::pref_bool(prefs, "remember_profile") {
        return String::new();
    }
    settings
        .get("remembered_profile")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn route_count_label(count: usize) -> &'static str {
    match count.clamp(2, 4) {
        3 => "3 города",
        4 => "4 города",
        _ => "2 города",
    }
}

const SETTINGS_FILE: &str = "ets2_toolset_settings.json";
const THEME_FILE: &str = "ets2_toolset_theme.json";

static ETS2_DISCOVERY: &[u8] = include_bytes!("../../src/data/ets2_discovered_1.62.bin");
static ATS_DISCOVERY: &[u8] = include_bytes!("../../src/data/ats_discovered_1.62.bin");

/// Serializes every confirmed backup-first write, even when several workers
/// finish at once.  Python performs writes from worker threads too, but Rust
/// makes the ordering explicit so two jobs can never interleave a backup and
/// a content write.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy)]
struct TabDef {
    key: &'static str,
    icon: NavIcon,
    label: &'static str,
    title: &'static str,
    subtitle: &'static str,
}

const TABS: [TabDef; 10] = [
    TabDef {
        key: "mods",
        icon: NavIcon::Mods,
        label: "Моды",
        title: "Менеджер модов",
        subtitle: "Порядок по правилам SCS / Promods — сверху наивысший приоритет",
    },
    TabDef {
        key: "repair",
        icon: NavIcon::Repair,
        label: "Ремонт",
        title: "Ремонт транспорта",
        subtitle: "Выберите машину и почините только её",
    },
    TabDef {
        key: "trailers",
        icon: NavIcon::Trailers,
        label: "Прицепы",
        title: "Прицепы",
        subtitle: "Состояние и ремонт каждого прицепа отдельно",
    },
    TabDef {
        key: "plugins",
        icon: NavIcon::Plugins,
        label: "Плагины",
        title: "Плагины",
        subtitle: "DLL-плагины игры: включить, выключить или скрыть из списка",
    },
    TabDef {
        key: "tuner",
        icon: NavIcon::Tuner,
        label: "Фуры",
        title: "Фуры",
        subtitle: "Деньги, навыки, города и обслуживание грузовиков",
    },
    TabDef {
        key: "alt",
        icon: NavIcon::Alt,
        label: "Легковые",
        title: "Легковые авто",
        subtitle: "Ремонт, заправка, пробег и навыки этого режима",
    },
    TabDef {
        key: "graphics",
        icon: NavIcon::Graphics,
        label: "Графика",
        title: "Графика",
        subtitle: "Стоковые пресеты качества и настройки FPS",
    },
    TabDef {
        key: "features",
        icon: NavIcon::Features,
        label: "Фичи",
        title: "Игровые фичи",
        subtitle: "68 реальных функций: карьера, карта, автопарк, конфиг и отчёты",
    },
    TabDef {
        key: "easter",
        icon: NavIcon::Easter,
        label: "Пасхалочка",
        title: "Пасхалочка",
        subtitle: "Выбери своего чемпиона",
    },
    TabDef {
        key: "settings",
        icon: NavIcon::Settings,
        label: "Настройки",
        title: "Настройки",
        subtitle: "Пути, запуск игры и диагностика",
    },
];

const SWATCH_TITLES: [(&str, &str); 14] = [
    ("BG", "Фон"),
    ("SIDE", "Боковая"),
    ("SURFACE", "Панели"),
    ("SURFACE_HI", "Панели+"),
    ("BORDER", "Граница"),
    ("TEXT", "Текст"),
    ("MUTED", "Второстепенный"),
    ("FAINT", "Тихий"),
    ("ACCENT", "Акцент"),
    ("ACCENT_SOFT", "Акцент+"),
    ("SUCCESS", "ОК"),
    ("WARN", "Внимание"),
    ("DANGER", "Ошибка"),
    ("CYAN", "Голубой"),
];

const PREF_FIELDS: [(&str, &str, &str); 58] = [
    ("ui_scale", "Масштаб интерфейса", "ВИД И УДОБСТВО"),
    (
        "hide_glows",
        "Скрыть декоративное свечение",
        "ВИД И УДОБСТВО",
    ),
    ("instant_buttons", "Кнопки без анимации", "ВИД И УДОБСТВО"),
    ("reduce_motion", "Минимум движения", "ВИД И УДОБСТВО"),
    ("status_clock", "Часы в статусе", "ВИД И УДОБСТВО"),
    ("show_tips", "Подсказки в списках", "ВИД И УДОБСТВО"),
    ("accent_nav", "Акцент на активной вкладке", "ВИД И УДОБСТВО"),
    ("compact_cards", "Компактные карточки", "ВИД И УДОБСТВО"),
    ("tooltip_delay", "Задержка подсказки, мс", "ВИД И УДОБСТВО"),
    (
        "instant_scroll",
        "Мгновенная прокрутка",
        "ПРОКРУТКА И УПРАВЛЕНИЕ",
    ),
    ("scroll_step", "Шаг колеса, px", "ПРОКРУТКА И УПРАВЛЕНИЕ"),
    (
        "scroll_duration",
        "Длительность скролла, мс",
        "ПРОКРУТКА И УПРАВЛЕНИЕ",
    ),
    (
        "keyboard_shortcuts",
        "Горячие клавиши Ctrl+1..0",
        "ПРОКРУТКА И УПРАВЛЕНИЕ",
    ),
    (
        "always_on_top",
        "Поверх всех окон",
        "ПРОКРУТКА И УПРАВЛЕНИЕ",
    ),
    (
        "remember_geometry",
        "Помнить размер окна",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    ("remember_tab", "Помнить вкладку", "ЗАПУСК И БЕЗОПАСНОСТЬ"),
    (
        "remember_profile",
        "Помнить профиль",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "auto_load_save",
        "Открывать последнее сохранение",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    ("toast_ms", "Время уведомления, мс", "ЗАПУСК И БЕЗОПАСНОСТЬ"),
    ("toast_top", "Уведомления сверху", "ЗАПУСК И БЕЗОПАСНОСТЬ"),
    (
        "confirm_edits",
        "Подтверждать правки сохранения",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "backup_retention",
        "Хранить бэкапов",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "log_on_start",
        "Проверять log при старте",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "version_on_start",
        "Проверять версию при старте",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "game_running_warning",
        "Предупреждать об игре",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "save_age_days",
        "Предупреждать о старом сохранении, дней",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "auto_refresh",
        "Автообновление списков",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    (
        "refresh_interval_s",
        "Интервал обновления, сек",
        "ЗАПУСК И БЕЗОПАСНОСТЬ",
    ),
    ("mod_sort", "Сортировка модов", "СПИСКИ"),
    ("mod_active_only", "Только активные моды", "СПИСКИ"),
    ("mod_conflicts_only", "Только конфликты модов", "СПИСКИ"),
    ("mod_show_version", "Показывать версии модов", "СПИСКИ"),
    ("plugin_sort", "Сортировка плагинов", "СПИСКИ"),
    (
        "plugin_enabled_first",
        "Включённые плагины сверху",
        "СПИСКИ",
    ),
    ("plugin_show_size", "Размер плагинов", "СПИСКИ"),
    (
        "trailer_damaged_only",
        "Только повреждённые прицепы",
        "СПИСКИ",
    ),
    ("recent_limit", "Недавних сохранений", "СПИСКИ"),
    ("order_history_limit", "История заказов", "СПИСКИ"),
    ("money_format", "Формат денег", "ИГРА"),
    ("money_quick", "Быстрые суммы (+1к/+1м)", "ИГРА"),
    ("skill_presets", "Пресеты навыков", "ИГРА"),
    ("graphics_custom", "Свои cvar в Графике", "ИГРА"),
    ("overlay_custom_cities", "Свои города маршрутов", "ИГРА"),
    ("overlay_history", "История маршрутов", "ИГРА"),
    ("overlay_hotkey", "Клавиша оверлея", "ИГРА"),
    ("order_auto_match", "Авто-подбор заказа", "ИГРА"),
    ("log_tail_lines", "Строк лога", "ИГРА"),
    (
        "mod_scan_debounce_ms",
        "Задержка поиска модов, мс",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "save_cache",
        "Кэш сохранений",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "catalog_cache",
        "Кэш каталога фур",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "low_memory",
        "Экономия памяти",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "copy_diagnostics",
        "Копирование диагностики",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "backup_browser",
        "Просмотр бэкапов",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "profile_backup",
        "Архив профиля",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "config_backup",
        "Бэкап config.cfg",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "quick_folders",
        "Быстрые папки",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "crash_log_button",
        "Кнопка game.crash.txt",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
    (
        "sound_notifications",
        "Звук уведомлений",
        "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
    ),
];

const PREF_SECTIONS: [&str; 6] = [
    "ВИД И УДОБСТВО",
    "ПРОКРУТКА И УПРАВЛЕНИЕ",
    "ЗАПУСК И БЕЗОПАСНОСТЬ",
    "СПИСКИ",
    "ИГРА",
    "ПРОИЗВОДИТЕЛЬНОСТЬ И СЕРВИС",
];

fn pref_choices(key: &str) -> &'static [&'static str] {
    match key {
        "mod_sort" => &["priority", "name", "category"],
        "plugin_sort" => &["file", "name"],
        "money_format" => &["space", "raw"],
        "overlay_hotkey" => &["F8", "F7", "F6", "F9", "Ctrl+R"],
        _ => &[],
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Success,
    Warn,
    Error,
}

impl ToastKind {
    /// Windows `MessageBeep` codes used by Python's `winsound`.
    fn beep(self) -> u8 {
        match self {
            Self::Info | Self::Success => 0,
            Self::Warn => 1,
            Self::Error => 2,
        }
    }

    /// Distinct emoji-style glyph for every notification action.  Each glyph
    /// is paired with its own palette colour in the toast badge.
    fn symbol(self) -> &'static str {
        match self {
            Self::Info => "✦",
            Self::Success => "✓",
            Self::Warn => "⚠",
            Self::Error => "✕",
        }
    }
}

/// One data-only result from a background worker.  Workers never touch UI
/// state; the UI thread publishes results in `logic()` under a token.
enum HeavyResult {
    Message {
        title: String,
        message: String,
        kind: ToastKind,
    },
    Snapshot(Box<HeavySnapshot>),
    SaveLoaded {
        path: String,
        text: String,
        format: String,
        vehicles: Vec<Vehicle>,
        owned: Vec<String>,
    },
    SaveList {
        saves: Vec<String>,
        recent: Vec<String>,
    },
    ModsScanned {
        profiles: Vec<(String, String)>,
        selected_profile: String,
        mods: Vec<ModRow>,
        profile_active_mods: Vec<String>,
        profile_error: String,
    },
    ModOrderWritten {
        profile_active_mods: Vec<String>,
        message: String,
        ok: bool,
        snapshot_id: Option<String>,
    },
    ModOrderRestored {
        message: String,
        ok: bool,
    },
    ModImportNames {
        names: Vec<String>,
        source: String,
        allow_reverse: bool,
    },
    Diagnostics {
        report: String,
    },
    PluginsScanned {
        plugins: Vec<GamePlugin>,
        last_error: String,
    },
    PluginToggled {
        plugins: Vec<GamePlugin>,
        last_error: String,
        message: String,
        error: bool,
    },
    CatalogLoaded {
        models: Vec<String>,
        status: String,
        catalog: Option<Arc<TruckCatalog>>,
        options: Vec<TruckOption>,
    },
    BuyshopInventory {
        options: Vec<TruckOption>,
    },
    Report {
        title: String,
        text: String,
    },
    MapDetails {
        key: String,
        text: String,
        toast: bool,
        reference: Vec<String>,
        source: String,
        game: String,
        path: String,
    },
    /// Python `_t_map100`: a worker-side reference scan and one backup-first
    /// write, with the map-specific success toast instead of a generic edit toast.
    MapUnlocked {
        path: String,
        text: String,
        format: String,
        vehicles: Vec<Vehicle>,
        owned: Vec<String>,
        reference: Vec<String>,
        source: String,
        toast: String,
    },
    LogChecked {
        label: String,
        errors: Vec<String>,
    },
    FileWritten {
        title: String,
        message: String,
        is_save: bool,
        format: String,
        edited_text: String,
        vehicles: Vec<Vehicle>,
        owned: Vec<String>,
        report: Option<String>,
        toast: Option<String>,
    },
    ConfigWritten {
        title: String,
        message: String,
        entries: BTreeMap<String, String>,
    },
    PurchasePrepared {
        buy_all: bool,
        model: Option<String>,
        game: String,
        content: String,
        text: String,
        report: PurchaseReport,
    },
    PurchaseFailed {
        buy_all: bool,
        message: String,
    },
}

struct HeavySnapshot {
    game: String,
    game_available: BTreeMap<String, bool>,
    plugin_dir: String,
    hidden_plugins: HashSet<String>,
    docs_path: String,
    steam_path: String,
    status: String,
    profiles: Vec<(String, String)>,
    selected_profile: String,
    mods: Vec<ModRow>,
    profile_active_mods: Vec<String>,
    profile_error: String,
    saves: Vec<String>,
    recent_saves: Vec<String>,
    plugins: Vec<GamePlugin>,
    plugin_last_error: String,
    save_path: String,
    save_text: String,
    save_format: String,
    vehicles: Vec<Vehicle>,
    owned: Vec<String>,
    config_entries: BTreeMap<String, String>,
}

struct HeavyMsg {
    token: u64,
    result: Result<HeavyResult, String>,
}

#[derive(Clone)]
struct Toast {
    title: String,
    message: String,
    kind: ToastKind,
    started: Instant,
    progress: f32,
    progressed_at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VehicleKind {
    Truck,
    Trailer,
    Bus,
    Car,
}

#[derive(Clone)]
struct Vehicle {
    uid: String,
    short_label: String,
    kind: VehicleKind,
    condition: f32,
    fuel: f32,
    odometer: f64,
    wear: [f32; 5],
}

#[derive(Clone, Default)]
struct ModRow {
    index: usize,
    name: String,
    filename: String,
    category: String,
    category_color: String,
    version: String,
    raw_version: String,
    version_tip: String,
    description: String,
    rule_note: String,
    conflict: String,
    has_conflict: bool,
    conflict_with: Vec<String>,
    profile_key: String,
    path: String,
    rank: i32,
    force_last: bool,
    is_workshop: bool,
    active: bool,
    icon: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum BuyPhase {
    #[default]
    Idle,
    Preparing,
    Confirmed,
    Writing,
}

/// A prepared, unwritten purchase.  It is tied to the exact game and save
/// content; a changed save or game invalidates it exactly like Python does.
#[derive(Clone)]
struct BuyPlan {
    game: String,
    content: String,
    text: String,
    report: String,
    added: usize,
    model: Option<String>,
}

/// A save edit held until the user confirms it (Python `confirm_edits`).
struct PendingEdit {
    title: String,
    edit: Box<dyn FnOnce(&str) -> (String, usize) + Send>,
}

struct RouteState {
    open: bool,
    tab: usize,
    route: String,
    hint: String,
    history: String,
    manual_result: String,
    from: String,
    to: String,
    cities: Vec<String>,
    hotkey: String,
    game: String,
    big_cities: bool,
    no_repeat: bool,
    count: usize,
    custom_cities: bool,
    hotkey_pressed: bool,
}

impl Default for RouteState {
    fn default() -> Self {
        Self {
            big_cities: true,
            no_repeat: true,
            count: 2,
            ..Self::empty()
        }
    }
}

impl RouteState {
    fn empty() -> Self {
        Self {
            open: false,
            tab: 0,
            route: "— → —".into(),
            hint: String::new(),
            history: String::new(),
            manual_result: String::new(),
            from: String::new(),
            to: String::new(),
            cities: Vec::new(),
            hotkey: "ctrl+f1".into(),
            game: "ETS2".into(),
            big_cities: false,
            no_repeat: false,
            count: 0,
            custom_cities: false,
            hotkey_pressed: false,
        }
    }
}

pub struct ToolsetApp {
    settings: Value,
    prefs: BTreeMap<String, Value>,
    pref_entries: BTreeMap<String, String>,
    palette: BTreeMap<String, String>,
    tab: usize,
    nav_changed: Instant,
    nav_indicator_tab: f32,
    game: String,
    game_available: BTreeMap<String, bool>,
    theme_name: String,
    theme_mode: String,
    theme_custom: HashMap<String, String>,
    animations_enabled: bool,
    persist_at: Option<Instant>,
    docs_path: String,
    steam_path: String,
    docs_entry: String,
    steam_entry: String,
    game_exe_ets2: String,
    game_exe_ats: String,
    launch_args_entry: String,
    save_path: String,
    config_path: String,
    profile_path: String,
    plugin_dir: String,
    launch_args: String,
    save_text: String,
    save_format: String,
    status: String,
    toast: Option<Toast>,
    report_modal: Option<String>,
    report_title: String,

    heavy_tx: Sender<HeavyMsg>,
    heavy_rx: Receiver<HeavyMsg>,
    heavy_token: u64,
    heavy_busy: Option<String>,
    ctx: egui::Context,
    pending_edit: Option<PendingEdit>,

    feature_search: String,
    mod_search: String,
    mod_search_committed: String,
    mod_search_at: Instant,
    auto_refresh_at: Instant,
    mod_import_open: bool,
    mod_import_source: String,
    mod_import_matches: Vec<crate::order_import::OrderMatch>,
    mod_import_unmatched: Vec<String>,
    mod_import_reverse: bool,
    mod_import_allow_reverse: bool,
    prefs_search: String,

    entry_money: String,
    entry_level: String,
    alt_entry_money: String,
    alt_entry_level: String,
    gfx_entries: BTreeMap<String, String>,
    gfx_custom_key: String,
    gfx_custom_value: String,

    vehicles: Vec<Vehicle>,
    selected_vehicle: Option<String>,
    mods: Vec<ModRow>,
    mod_grid: bool,
    pending_mod_delete: Option<usize>,
    mod_history: Vec<Vec<ModRow>>,
    order_history: OrderHistory,
    order_history_entries: Vec<(String, String)>,
    selected_order_history: String,
    profile_active_mods: Vec<String>,
    profile_error: String,
    profiles: Vec<(String, String)>,
    selected_profile: String,
    saves: Vec<String>,
    selected_save: String,
    recent_saves: Vec<String>,
    show_hidden_plugins: bool,
    plugins: Vec<GamePlugin>,
    plugin_last_error: String,
    hidden_plugins: HashSet<String>,
    log_result: String,
    log_color: String,
    map_details: String,
    map_details_key: String,
    map_reference: Vec<String>,
    map_source: String,
    map_reference_cache: HashMap<(String, String), (Vec<String>, String)>,
    map_details_cache: HashMap<String, String>,
    map_details_toast: bool,

    catalog: Option<Arc<TruckCatalog>>,
    catalog_models: Vec<String>,
    owned_models: Vec<String>,
    buyshop_options: Vec<TruckOption>,
    buy_plan: Option<BuyPlan>,
    single_plan: Option<BuyPlan>,
    buy_all_phase: BuyPhase,
    single_phase: BuyPhase,
    single_phase_model: Option<String>,
    buyshop_result: String,
    buyshop_owned: String,
    catalog_status: String,
    catalog_requested: bool,

    easter_choice: Option<usize>,
    easter_overlay: bool,
    route: RouteState,
    hotkey_index: Arc<AtomicU8>,
    hotkey_rx: Receiver<()>,
    topmost_applied: Option<bool>,
    dlc_open: bool,
    dlc_progress: Arc<std::sync::Mutex<dlc_manager::DlcProgress>>,
}

impl ToolsetApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings: Value = fs::read_to_string(settings_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .or_else(|| serde_json::from_str(EMBEDDED_SETTINGS).ok())
            .unwrap_or_else(|| json!({}));

        let pref_map: BTreeMap<String, Value> = settings
            .get("prefs")
            .and_then(Value::as_object)
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let prefs = preferences::normalize_preferences(pref_map);
        let pref_entries: BTreeMap<String, String> = prefs
            .iter()
            .map(|(key, value)| (key.clone(), pref_value_text(value)))
            .collect();
        let theme_name = settings
            .get("theme_name")
            .and_then(Value::as_str)
            .unwrap_or(theme::DEFAULT_THEME)
            .to_string();
        let theme_mode = settings
            .get("theme_mode")
            .and_then(Value::as_str)
            .filter(|mode| matches!(*mode, "System" | "Dark" | "Light"))
            .unwrap_or("System")
            .to_string();
        let custom: HashMap<String, String> = settings
            .get("theme_custom")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter(|(key, _)| theme::PALETTE_KEYS.contains(&key.as_str()))
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let palette: BTreeMap<String, String> =
            theme::normalize_palette(&theme_name, Some(&custom))
                .into_iter()
                .collect();
        let animations_enabled = settings
            .get("animations")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        install_fonts(&cc.egui_ctx);
        apply_visuals(&cc.egui_ctx, &palette, &theme_mode);
        let wanted_scale = prefs
            .get("ui_scale")
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .clamp(0.5, 2.5);
        cc.egui_ctx.set_pixels_per_point(wanted_scale as f32);
        cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            if Self::pref_bool(&prefs, "always_on_top") {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            },
        ));

        let str_field = |key: &str| -> String {
            settings
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut game = str_field("game");
        if game != "ets2" && game != "ats" {
            game = "ets2".to_string();
        }
        let legacy_docs = if str_field("docs").is_empty() {
            str_field("docs_override")
        } else {
            str_field("docs")
        };
        let mut docs_by_game: BTreeMap<String, String> = settings
            .get("docs")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(key, value)| {
                        value
                            .as_str()
                            .filter(|path| !path.is_empty())
                            .map(|path| (key.clone(), path.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !legacy_docs.is_empty() && !docs_by_game.contains_key(&game) {
            docs_by_game.insert(game.clone(), legacy_docs.clone());
        }
        let game_available: BTreeMap<String, bool> = ["ets2", "ats"]
            .iter()
            .map(|key| {
                let override_path = docs_by_game
                    .get(*key)
                    .map(PathBuf::from)
                    .filter(|path| path.exists());
                (
                    (*key).to_string(),
                    paths::detect_game(key, override_path).state != "missing",
                )
            })
            .collect();
        // Default game follows what is actually present: when both titles are
        // available ETS2 wins; when only one is available that one wins.  This
        // keeps the game switcher/status panel honest on a machine where only
        // one Steam library is mounted (for example a flash drive).
        game = choose_startup_game(&game, &game_available);
        let detected_docs = paths::detect_game(&game, docs_by_game.get(&game).map(PathBuf::from))
            .docs
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let docs = docs_by_game
            .get(&game)
            .filter(|path| Path::new(path).exists())
            .cloned()
            .unwrap_or(detected_docs);
        let steam = if str_field("steam_workshop").is_empty() {
            str_field("steam_path")
        } else {
            str_field("steam_workshop")
        };
        let save_path = str_field("last_save");
        let plugin_dir = plugin_manager_dir(&game, &steam);
        let history_docs = PathBuf::from(&docs);
        let history_game = game.clone();
        let (heavy_tx, heavy_rx) = mpsc::channel();
        let (hotkey_tx, hotkey_rx) = mpsc::channel();
        let hotkey_index = Arc::new(AtomicU8::new(0));
        let poll_index = Arc::clone(&hotkey_index);
        thread::spawn(move || {
            let mut was_down = false;
            loop {
                let codes = hotkey_codes(poll_index.load(Ordering::Relaxed));
                let down = !codes.is_empty()
                    && codes
                        .iter()
                        .all(|code| native_dialogs::async_key_down(*code));
                // Python polls every 50 ms but queues only the rising edge.
                if down && !was_down {
                    let _ = hotkey_tx.send(());
                }
                was_down = down;
                thread::sleep(Duration::from_millis(50));
            }
        });
        let ctx = cc.egui_ctx.clone();
        // egui only embeds the bytes; without a decoder all bundled pictures
        // (logo, Easter cards, truck photo) paint nothing.
        crate::png_loader::install(&ctx);

        let initial_tab = remembered_tab_index(&settings, &prefs);
        let initial_profile = remembered_profile_id(&settings, &prefs);
        let dlc_progress = Arc::new(std::sync::Mutex::new(dlc_manager::DlcProgress::default()));
        // A download interrupted by closing the app leaves a stale .part in
        // %TEMP% or Downloads.  Clean it up on every startup so the next run
        // does not have to remember to press the button.
        if let Ok((count, bytes)) = dlc_manager::cleanup_downloads(&docs) {
            if count > 0 {
                dlc_progress.lock().unwrap().push(format!(
                    "Автоочистка при запуске: удалено {count} файлов ({:.1} МБ)",
                    bytes as f64 / 1024.0 / 1024.0
                ));
            }
        }
        let mut app = Self {
            settings: settings.clone(),
            prefs: prefs.clone(),
            pref_entries,
            palette,
            tab: initial_tab,
            nav_changed: Instant::now(),
            nav_indicator_tab: initial_tab as f32,
            game,
            game_available,
            theme_name,
            theme_mode,
            theme_custom: custom,
            animations_enabled,
            persist_at: None,
            docs_path: docs.clone(),
            steam_path: steam.clone(),
            docs_entry: docs,
            steam_entry: steam,
            game_exe_ets2: game_exe_path(&settings, "ets2"),
            game_exe_ats: game_exe_path(&settings, "ats"),
            launch_args_entry: str_field("launch_args"),
            save_path,
            config_path: str_field("config_path"),
            profile_path: str_field("profile_path"),
            plugin_dir,
            launch_args: str_field("launch_args"),
            save_text: String::new(),
            save_format: String::new(),
            status: "Определение пути...".into(),
            toast: None,
            report_modal: None,
            report_title: "Отчёт".into(),
            heavy_tx,
            heavy_rx,
            heavy_token: 0,
            heavy_busy: None,
            ctx,
            pending_edit: None,
            feature_search: String::new(),
            mod_search: String::new(),
            mod_search_committed: String::new(),
            mod_search_at: Instant::now(),
            auto_refresh_at: Instant::now(),
            mod_import_open: false,
            mod_import_source: String::new(),
            mod_import_matches: Vec::new(),
            mod_import_unmatched: Vec::new(),
            mod_import_reverse: true,
            mod_import_allow_reverse: false,
            prefs_search: String::new(),
            entry_money: String::new(),
            entry_level: String::new(),
            alt_entry_money: String::new(),
            alt_entry_level: String::new(),
            gfx_entries: default_gfx_entries(),
            gfx_custom_key: String::new(),
            gfx_custom_value: String::new(),
            vehicles: Vec::new(),
            selected_vehicle: None,
            mods: Vec::new(),
            mod_grid: settings
                .get("mod_grid")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            pending_mod_delete: None,
            mod_history: Vec::new(),
            order_history: OrderHistory::new(&history_docs, &history_game),
            order_history_entries: Vec::new(),
            selected_order_history: String::new(),
            profile_active_mods: Vec::new(),
            profile_error: String::new(),
            profiles: Vec::new(),
            selected_profile: initial_profile,
            saves: Vec::new(),
            selected_save: String::new(),
            recent_saves: Vec::new(),
            show_hidden_plugins: false,
            plugins: Vec::new(),
            plugin_last_error: String::new(),
            hidden_plugins: HashSet::new(),
            log_result: "Лог ещё не проверялся".into(),
            log_color: "FAINT".into(),
            map_details: "Карта: детали — загрузите сохранение".into(),
            map_details_key: String::new(),
            map_reference: Vec::new(),
            map_source: String::new(),
            map_reference_cache: HashMap::new(),
            map_details_cache: HashMap::new(),
            map_details_toast: false,
            catalog: None,
            catalog_models: Vec::new(),
            owned_models: Vec::new(),
            buyshop_options: Vec::new(),
            buy_plan: None,
            single_plan: None,
            buy_all_phase: BuyPhase::Idle,
            single_phase: BuyPhase::Idle,
            single_phase_model: None,
            buyshop_result: "Загрузите сохранение в разделе «Ремонт».".into(),
            buyshop_owned: "Загрузите сохранение, чтобы увидеть купленные фуры.".into(),
            catalog_status: "Каталог ещё не загружен".into(),
            catalog_requested: false,
            easter_choice: None,
            easter_overlay: false,
            route: RouteState::default(),
            hotkey_index,
            hotkey_rx,
            topmost_applied: None,
            dlc_open: false,
            dlc_progress,
        };

        app.route.cities = default_cities(&app.game);
        app.route.from = app.route.cities.first().cloned().unwrap_or_default();
        app.route.to = app.route.cities.get(1).cloned().unwrap_or_default();
        app.route.route = "— → —".into();
        app.route.game = if app.game == "ats" { "ATS" } else { "ETS2" }.into();
        app.route.hotkey = HOTKEY_PRESETS[0].into();
        app.route.count = 2;
        app.hotkey_index
            .store(hotkey_preset_index(&app.route.hotkey), Ordering::Relaxed);
        app.load_custom_cities();
        if !Self::pref_bool(&app.prefs, "overlay_history") {
            app.route.history.clear();
        }

        if let Some(choice) = app.settings.get("easter_choice").and_then(Value::as_u64) {
            app.easter_choice = Some(choice as usize);
        }
        app.hidden_plugins = crate::plugin_manager::hidden_for_game(&app.settings, &app.game);
        if Self::pref_bool(&app.prefs, "auto_load_save") {
            if let Some(path) = auto_load_candidates(&settings, &app.game, &app.docs_entry)
                .into_iter()
                .next()
            {
                // Python `_startup_extras()` opens the newest recent save for
                // the active game.  Seeding it before the first snapshot lets
                // the worker load the save once, without a second dispatch.
                app.save_path = path.clone();
                // Keep the Repair source combo in sync, like Python's
                // `_load_selected_save()` does when startup auto-load fires.
                app.selected_save = path.clone();
                app.recent_saves.retain(|item| item != &path);
                app.recent_saves.insert(0, path);
                app.recent_saves.truncate(8);
                app.persist();
            }
        }
        app.queue_snapshot("Загружаю данные");
        app
    }

    // ─── settings / notifications ────────────────────────────────────────────

    fn persist(&mut self) {
        let mut obj = self.settings.as_object().cloned().unwrap_or_default();
        let mut prefs = Map::new();
        for (key, value) in &self.prefs {
            prefs.insert(key.clone(), value.clone());
        }
        obj.insert("prefs".into(), Value::Object(prefs));
        obj.insert("game".into(), json!(self.game));
        obj.insert("theme_name".into(), json!(self.theme_name));
        obj.insert("theme_mode".into(), json!(self.theme_mode));
        let mut docs = obj
            .get("docs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if !self.docs_path.is_empty() {
            docs.insert(self.game.clone(), json!(self.docs_path));
        }
        obj.insert("docs".into(), Value::Object(docs));
        obj.insert("steam_workshop".into(), json!(self.steam_path));
        obj.insert("last_save".into(), json!(self.save_path));
        obj.insert("config_path".into(), json!(self.config_path));
        obj.insert("profile_path".into(), json!(self.profile_path));
        obj.insert("launch_args".into(), json!(self.launch_args));
        obj.insert("game_exe_path_ets2".into(), json!(self.game_exe_ets2.trim()));
        obj.insert("game_exe_path_ats".into(), json!(self.game_exe_ats.trim()));
        obj.insert(
            "game_exe_path".into(),
            json!(if self.game == "ats" {
                self.game_exe_ats.trim()
            } else {
                self.game_exe_ets2.trim()
            }),
        );
        obj.insert("recent_saves".into(), json!(self.recent_saves));
        obj.insert("animations".into(), json!(self.animations_enabled));
        obj.insert("mod_grid".into(), json!(self.mod_grid));
        if Self::pref_bool(&self.prefs, "remember_profile") && !self.selected_profile.is_empty() {
            obj.insert("remembered_profile".into(), json!(self.selected_profile));
        }
        if Self::pref_bool(&self.prefs, "remember_tab") {
            obj.insert("remembered_tab".into(), json!(TABS[self.tab].key));
        }
        if let Some(choice) = self.easter_choice {
            obj.insert("easter_choice".into(), json!(choice));
        }
        let custom: Map<String, Value> = self
            .theme_custom
            .iter()
            .filter(|(key, _)| theme::PALETTE_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        obj.insert("theme_custom".into(), Value::Object(custom));
        let with_hidden = crate::plugin_manager::merge_hidden_plugins(
            &Value::Object(obj),
            &self.game,
            &self.hidden_plugins,
        );
        self.settings = with_hidden;
        let path = settings_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let temp = path.with_extension("json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(&self.settings) {
            if fs::write(&temp, text).is_ok()
                && native_dialogs::atomic_replace(&temp, &path)
            {
                return;
            }
            let _ = fs::remove_file(&temp);
            self.status = "Ошибка сохранения настроек".to_string();
        }
    }

    fn toast(&mut self, title: impl Into<String>, message: impl Into<String>, kind: ToastKind) {
        if Self::pref_bool(&self.prefs, "sound_notifications") {
            native_dialogs::message_beep(kind.beep());
        }
        let now = Instant::now();
        let animations =
            self.animations_enabled && !Self::pref_bool(&self.prefs, "reduce_motion");
        self.toast = Some(Toast {
            title: title.into(),
            message: message.into(),
            kind,
            started: now,
            progress: if animations { 0.0 } else { 1.0 },
            progressed_at: now,
        });
        self.ctx.request_repaint();
    }

    /// Keep the header honest about which save is actually in memory.  A
    /// stale path in a packaged settings file must be obvious at a glance.
    fn mark_loaded_save_in_status(&mut self) {
        if self.save_text.is_empty() || self.save_path.is_empty() {
            return;
        }
        let name = Path::new(&self.save_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.save_path.clone());
        let line = format!("Сохранение: {name}");
        if !self.status.lines().any(|existing| existing == line) {
            self.status = format!("{}\n{line}", self.status.trim_end());
        }
    }

    /// Queue owned data for a background worker.  The token matches Python's
    /// `_run_heavy()`: only the newest dispatch may publish its result.
    fn dispatch_heavy<F>(&mut self, label: impl Into<String>, task: F)
    where
        F: FnOnce() -> HeavyResult + Send + 'static,
    {
        self.heavy_token = self.heavy_token.wrapping_add(1);
        let token = self.heavy_token;
        self.heavy_busy = Some(label.into());
        let tx = self.heavy_tx.clone();
        let ctx = self.ctx.clone();
        let _ = thread::spawn(move || {
            let result = match catch_unwind(AssertUnwindSafe(task)) {
                Ok(result) => result,
                Err(payload) => HeavyResult::Message {
                    title: "Ошибка".to_string(),
                    message: panic_message(payload),
                    kind: ToastKind::Error,
                },
            };
            let _ = tx.send(HeavyMsg {
                token,
                result: Ok(result),
            });
            ctx.request_repaint();
        });
    }

    /// Mirror Python `_drain_heavy`: pop up to 16 messages but apply at most 2.
    fn drain_heavy(&mut self) {
        let mut popped = 0;
        let mut applied = 0;
        while popped < 16 && applied < 2 {
            match self.heavy_rx.try_recv() {
                Ok(message) => {
                    popped += 1;
                    if message.token != self.heavy_token {
                        continue;
                    }
                    applied += 1;
                    self.heavy_busy = None;
                    let result = match message.result {
                        Ok(result) => result,
                        Err(err) => HeavyResult::Message {
                            title: "Ошибка".to_string(),
                            message: err,
                            kind: ToastKind::Error,
                        },
                    };
                    if let Err(payload) =
                        catch_unwind(AssertUnwindSafe(|| self.apply_heavy_result(result)))
                    {
                        self.toast(
                            "Ошибка",
                            format!("Ошибка обработки результата: {}", panic_message(payload)),
                            ToastKind::Error,
                        );
                    }
                }
                Err(_) => break,
            }
        }
        if popped >= 16 || applied >= 2 {
            self.ctx.request_repaint();
        }
    }

    fn apply_heavy_result(&mut self, result: HeavyResult) {
        match result {
            HeavyResult::Message {
                title,
                message,
                kind,
            } => self.toast(title, message, kind),
            HeavyResult::Snapshot(snapshot) => {
                let snapshot = *snapshot;
                let previous_game = self.game.clone();
                if self.config_path.is_empty() {
                    self.config_path = Path::new(&snapshot.docs_path)
                        .join("config.cfg")
                        .to_string_lossy()
                        .into_owned();
                }
                let known: HashSet<String> = default_gfx_entries().keys().cloned().collect();
                self.gfx_entries.retain(|key, _| !known.contains(key));
                self.gfx_entries.extend(snapshot.config_entries);
                self.game = snapshot.game.clone();
                self.game_available = snapshot.game_available;
                self.plugin_dir = snapshot.plugin_dir;
                self.hidden_plugins = snapshot.hidden_plugins;
                self.docs_path = snapshot.docs_path.clone();
                self.steam_path = snapshot.steam_path.clone();
                if self.game != previous_game {
                    // Python `_switch_game()` rewrites the visible path entries.
                    self.docs_entry = self.docs_path.clone();
                    self.steam_entry = self.steam_path.clone();
                    self.launch_args_entry = self.launch_args.clone();
                    self.set_route_game(if self.game == "ats" { "ATS" } else { "ETS2" });
                } else {
                    self.route.game = if self.game == "ats" { "ATS" } else { "ETS2" }.into();
                }
                self.status = snapshot.status;
                self.profiles = snapshot.profiles;
                self.selected_profile = snapshot.selected_profile;
                self.mods = snapshot.mods;
                self.profile_active_mods = snapshot.profile_active_mods;
                self.profile_error = snapshot.profile_error;
                self.refresh_order_history();
                self.saves = snapshot.saves;
                self.recent_saves = snapshot.recent_saves;
                self.plugins = snapshot.plugins;
                self.plugin_last_error = snapshot.plugin_last_error;
                self.save_path = snapshot.save_path.clone();
                // Keep the Repair source combo pointing at the save that was
                // actually loaded, including after a game switch.
                self.selected_save = snapshot.save_path;
                self.save_text = snapshot.save_text;
                self.save_format = snapshot.save_format;
                self.prefill_save_fields();
                self.vehicles = snapshot.vehicles;
                self.selected_vehicle = pick_vehicle(&self.vehicles, self.selected_vehicle.clone());
                self.owned_models = snapshot.owned;
                self.catalog = None;
                self.catalog_models.clear();
                self.buyshop_options.clear();
                self.reset_buy_plans();
                self.catalog_requested = false;
                self.catalog_status = "Каталог ещё не загружен".into();
                self.buyshop_owned = if self.save_text.is_empty() {
                    "Загрузите сохранение, чтобы увидеть купленные фуры.".into()
                } else {
                    format!("Куплено моделей: {}", self.owned_models.len())
                };
                self.mark_loaded_save_in_status();
                if self.game != previous_game {
                    let short = self.game_label();
                    self.toast(
                        "Игра переключена",
                        format!("{short} — пути, профили и моды загружены"),
                        ToastKind::Success,
                    );
                }
                self.refresh_map_details(false);
            }
            HeavyResult::SaveLoaded {
                path,
                text,
                format,
                vehicles,
                owned,
            } => {
                self.save_text = text;
                self.save_format = format;
                self.selected_save = path.clone();
                self.prefill_save_fields();
                self.vehicles = vehicles;
                self.selected_vehicle = pick_vehicle(&self.vehicles, self.selected_vehicle.clone());
                self.owned_models = owned;
                self.reset_buy_plans();
                self.buyshop_options.clear();
                let has_catalog = self.catalog.is_some();
                self.buyshop_owned = if self.save_text.is_empty() {
                    "Загрузите сохранение, чтобы увидеть купленные фуры.".into()
                } else {
                    format!("Куплено моделей: {}", self.owned_models.len())
                };
                self.mark_loaded_save_in_status();
                self.toast(
                    "Сохранение",
                    format!("Загружено: {path}"),
                    ToastKind::Success,
                );
                self.refresh_map_details(false);
                if has_catalog {
                    self.queue_buyshop_inventory();
                }
            }
            HeavyResult::SaveList { saves, recent } => {
                self.saves = saves;
                self.recent_saves = recent;
            }
            HeavyResult::ModsScanned {
                profiles,
                selected_profile,
                mods,
                profile_active_mods,
                profile_error,
            } => {
                self.profiles = profiles;
                self.selected_profile = selected_profile;
                self.mods = mods;
                self.profile_active_mods = profile_active_mods;
                self.profile_error = profile_error;
                self.refresh_order_history();
            }
            HeavyResult::ModOrderWritten {
                profile_active_mods,
                message,
                ok,
                snapshot_id,
            } => {
                self.profile_active_mods = profile_active_mods;
                if !ok {
                    if let Some(id) = snapshot_id {
                        self.order_history.forget(&id);
                    }
                }
                self.refresh_order_history();
                if ok {
                    self.toast("Порядок сохранён", message, ToastKind::Success);
                } else {
                    self.toast("Не удалось сохранить", message, ToastKind::Warn);
                }
            }
            HeavyResult::Diagnostics { report } => {
                let lines = report.lines().count();
                self.ctx.copy_text(report);
                self.toast(
                    "Диагностика скопирована",
                    format!("{lines} строк в буфере обмена"),
                    ToastKind::Success,
                );
            }
            HeavyResult::ModOrderRestored { message, ok } => {
                if ok {
                    self.refresh_mods();
                    self.toast("Откат порядка", message, ToastKind::Success);
                } else {
                    self.toast("Не удалось откатить", message, ToastKind::Warn);
                }
            }
            HeavyResult::ModImportNames {
                names,
                source,
                allow_reverse,
            } => self.show_import_preview(names, source, allow_reverse),
            HeavyResult::PluginsScanned {
                plugins,
                last_error,
            } => {
                self.plugins = plugins;
                self.plugin_last_error = last_error;
            }
            HeavyResult::PluginToggled {
                plugins,
                last_error,
                message,
                error,
            } => {
                self.plugins = plugins;
                self.plugin_last_error = last_error;
                let (title, body, kind) =
                    crate::plugin_manager::plugin_toggle_feedback(error, &message);
                let kind = if kind == "Error" {
                    ToastKind::Error
                } else {
                    ToastKind::Success
                };
                // Python leaves settings untouched when the rename failed.
                if !error {
                    self.persist();
                }
                self.toast(title, body, kind);
            }
            HeavyResult::CatalogLoaded {
                models,
                status,
                catalog,
                options,
            } => {
                self.catalog = catalog;
                self.catalog_models = models;
                self.catalog_status = status;
                self.apply_buyshop_options(options);
            }
            HeavyResult::BuyshopInventory { options } => {
                self.catalog_status = format!("Моделей в каталоге: {}", options.len());
                self.apply_buyshop_options(options);
            }
            HeavyResult::Report { title, text } => {
                self.report_title = title.clone();
                self.report_modal = Some(text);
                self.toast(title, "Отчёт готов", ToastKind::Success);
            }
            HeavyResult::MapDetails {
                key,
                text,
                toast,
                reference,
                source,
                game,
                path,
            } => {
                self.map_details = text.clone();
                self.map_details_key = key.clone();
                self.map_details_cache.insert(key, text.clone());
                if game == self.game && !path.is_empty() {
                    self.map_reference_cache
                        .insert((game, path.clone()), (reference.clone(), source.clone()));
                }
                if path == self.save_path {
                    self.map_reference = reference;
                    self.map_source = source;
                }
                if toast && self.map_details_toast {
                    self.map_details_toast = false;
                    self.toast(
                        "Карта: детали",
                        text.replace('\n', " "),
                        ToastKind::Info,
                    );
                }
            }
            HeavyResult::MapUnlocked {
                path,
                text,
                format,
                vehicles,
                owned,
                reference,
                source,
                toast,
            } => {
                self.save_text = text;
                self.save_format = format;
                self.vehicles = vehicles;
                self.selected_vehicle = pick_vehicle(&self.vehicles, self.selected_vehicle.clone());
                self.owned_models = owned;
                self.buyshop_owned = if self.save_text.is_empty() {
                    "Загрузите сохранение, чтобы увидеть купленные фуры.".into()
                } else {
                    format!("Куплено моделей: {}", self.owned_models.len())
                };
                self.mark_loaded_save_in_status();
                if !path.is_empty() {
                    self.map_reference_cache.insert(
                        (self.game.clone(), path.clone()),
                        (reference.clone(), source.clone()),
                    );
                }
                self.map_reference = reference.clone();
                self.map_source = source.clone();
                let info = map_breakdown(
                    &full_discovered_ids(&self.game),
                    &read_discovered_items(&self.save_text),
                    &reference,
                    &source,
                );
                let details = format_map_info(&info);
                let key = Self::map_details_key_for(&self.save_text, &reference, &source);
                self.map_details_cache.insert(key.clone(), details.clone());
                self.map_details = details;
                self.map_details_key = key;
                self.refresh_map_details(false);
                if !toast.is_empty() {
                    self.toast("Карта", toast, ToastKind::Info);
                }
            }
            HeavyResult::LogChecked { label, errors } => {
                self.log_result = label;
                self.log_color = if errors.is_empty() {
                    "SUCCESS".to_string()
                } else {
                    "WARN".to_string()
                };
                if errors.is_empty() {
                    self.toast("Диагностика", "game.log.txt чистый", ToastKind::Success);
                } else {
                    let first: String = errors[0].chars().take(120).collect();
                    self.toast(
                        "Ошибки в game.log",
                        format!("{} шт. Первая: {first}", errors.len()),
                        ToastKind::Warn,
                    );
                }
            }
            HeavyResult::FileWritten {
                title,
                message,
                is_save,
                format,
                edited_text,
                vehicles,
                owned,
                report,
                toast,
            } => {
                let notice = toast.unwrap_or_else(|| message.clone());
                let purchase = report.is_some();
                if is_save {
                    self.save_text = edited_text;
                    self.save_format = format;
                    self.vehicles = vehicles;
                    self.selected_vehicle =
                        pick_vehicle(&self.vehicles, self.selected_vehicle.clone());
                    self.owned_models = owned;
                    self.buyshop_owned = if self.save_text.is_empty() {
                        "Загрузите сохранение, чтобы увидеть купленные фуры.".into()
                    } else {
                        format!("Куплено моделей: {}", self.owned_models.len())
                    };
                    self.mark_loaded_save_in_status();
                    self.refresh_map_details(false);
                }
                if let Some(report) = report {
                    self.buyshop_result = format!("{report}\n\n{message}");
                    self.reset_buy_plans();
                }
                self.toast(title, notice, ToastKind::Success);
                if purchase && is_save && self.catalog.is_some() {
                    self.queue_buyshop_inventory();
                }
            }
            HeavyResult::ConfigWritten {
                title,
                message,
                entries,
            } => {
                let known: HashSet<String> = default_gfx_entries().keys().cloned().collect();
                self.gfx_entries.retain(|key, _| !known.contains(key));
                self.gfx_entries.extend(entries);
                self.toast(title, message, ToastKind::Success);
            }
            HeavyResult::PurchasePrepared {
                buy_all,
                model,
                game,
                content,
                text,
                report,
            } => {
                if game != self.game || content != self.save_text {
                    self.reset_buy_plans();
                    self.buyshop_result = "План устарел — подготовьте заново.".into();
                    self.toast(
                        "Покупка Фур",
                        "План устарел, подготовьте заново",
                        ToastKind::Warn,
                    );
                    return;
                }
                let summary = report.summary();
                let added = report.added.len();
                let plan = BuyPlan {
                    game,
                    content,
                    text,
                    report: summary.clone(),
                    added,
                    model: model.clone(),
                };
                if buy_all {
                    self.reset_single_plan("");
                    self.buy_plan = Some(plan);
                    self.buy_all_phase = BuyPhase::Confirmed;
                    self.buyshop_result = format!(
                        "{summary}\n\nНажмите «ПОДТВЕРДИТЬ И ЗАПИСАТЬ» ещё раз — будет создан бэкап сохранения."
                    );
                } else {
                    self.reset_buy_plan("");
                    self.single_plan = Some(plan);
                    self.single_phase = BuyPhase::Confirmed;
                    self.single_phase_model = model.clone();
                    self.buyshop_result =
                        format!("{summary}\n\nНажмите «ПОДТВЕРДИТЬ» ещё раз — будет создан бэкап.");
                }
            }
            HeavyResult::PurchaseFailed { buy_all, message } => {
                if buy_all {
                    self.reset_buy_plan(&format!("Ошибка: {message}"));
                } else {
                    self.reset_single_plan(&format!("Ошибка: {message}"));
                }
                self.toast("Покупка Фур", message, ToastKind::Error);
            }
        }
    }

    fn reset_buy_plan(&mut self, message: &str) {
        self.buy_plan = None;
        self.buy_all_phase = BuyPhase::Idle;
        if !message.is_empty() {
            self.buyshop_result = message.to_string();
        }
    }

    fn reset_single_plan(&mut self, message: &str) {
        self.single_plan = None;
        self.single_phase = BuyPhase::Idle;
        self.single_phase_model = None;
        if !message.is_empty() {
            self.buyshop_result = message.to_string();
        }
    }

    fn reset_buy_plans(&mut self) {
        self.buy_plan = None;
        self.single_plan = None;
        self.buy_all_phase = BuyPhase::Idle;
        self.single_phase = BuyPhase::Idle;
        self.single_phase_model = None;
    }

    fn apply_buyshop_options(&mut self, options: Vec<TruckOption>) {
        self.owned_models = options
            .iter()
            .filter(|option| option.owned)
            .map(|option| option.model.clone())
            .collect();
        self.catalog_models = options.iter().map(|option| option.model.clone()).collect();
        let owned = self.owned_models.len();
        let total = options.len();
        self.buyshop_owned = buyshop_owned_text(owned, total);
        self.buyshop_options = options;
    }

    fn queue_buyshop_inventory(&mut self) {
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        // inventory() now handles empty/malformed saves by listing every
        // catalog model as buyable, so the status never falls back to zero.
        let content = self.save_text.clone();
        self.dispatch_heavy("Список фур", move || {
            HeavyResult::BuyshopInventory {
                options: truck_purchase::inventory(&content, &catalog),
            }
        });
    }

    fn catalog_exe(&self) -> Option<PathBuf> {
        let steam = (!self.steam_path.is_empty()).then(|| PathBuf::from(&self.steam_path));
        paths::game_exe(&self.game, steam.as_deref())
            .or_else(|| paths::detect_game(&self.game, None).exe)
    }

    fn queue_snapshot(&mut self, label: &str) {
        let game = self.game.clone();
        let docs_path = self.docs_path.clone();
        let steam_path = self.steam_path.clone();
        let save_path = self.save_path.clone();
        let selected_profile = self.selected_profile.clone();
        let plugin_dir = self.plugin_dir.clone();
        let hidden_plugins = self.hidden_plugins.clone();
        let docs_by_game = saved_docs_paths(&self.settings);
        let label = label.to_string();
        self.dispatch_heavy(label, move || {
            HeavyResult::Snapshot(Box::new(build_snapshot(
                &game,
                &docs_path,
                &steam_path,
                &save_path,
                &selected_profile,
                &plugin_dir,
                hidden_plugins,
                &docs_by_game,
            )))
        });
    }

    fn set_theme(&mut self, name: &str, ctx: &egui::Context) {
        self.apply_theme(name, None, None, true, ctx);
    }

    fn apply_theme(
        &mut self,
        name: &str,
        mode: Option<&str>,
        custom: Option<&HashMap<String, String>>,
        announce: bool,
        ctx: &egui::Context,
    ) {
        if !name.is_empty() {
            self.theme_name = name.to_string();
        }
        if let Some(mode) = mode {
            self.theme_mode = normalized_theme_mode(mode);
        }
        if let Some(custom) = custom {
            self.theme_custom = normalized_theme_custom(custom);
        }
        self.palette = theme::normalize_palette(&self.theme_name, Some(&self.theme_custom))
            .into_iter()
            .collect();
        apply_visuals(ctx, &self.palette, &self.theme_mode);
        self.persist();
        if announce {
            self.toast(
                "Тема",
                format!("{} · {}", self.theme_name, self.theme_mode),
                ToastKind::Success,
            );
        }
    }

    fn apply_paths(&mut self) {
        let docs = self.docs_entry.trim().to_string();
        let steam = self.steam_entry.trim().to_string();
        if !docs.is_empty() {
            self.docs_path = docs;
        }
        if !steam.is_empty() {
            self.steam_path = steam;
        }
        self.plugin_dir = plugin_manager_dir(&self.game, &self.steam_path);
        self.launch_args = self.launch_args_entry.trim().to_string();
        self.persist();
        self.queue_snapshot("Обновляю пути");
        self.toast(
            "Пути обновлены",
            "Профили и моды перезагружаются...",
            ToastKind::Info,
        );
    }

    fn pref_bool(prefs: &BTreeMap<String, Value>, key: &str) -> bool {
        prefs.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn pref_str(&self, key: &str) -> String {
        self.prefs
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn game_label(&self) -> String {
        if self.game == "ats" {
            "ATS".into()
        } else {
            "ETS2".into()
        }
    }

    fn alt_label(&self) -> String {
        if self.game == "ets2" {
            "Автобусы".into()
        } else {
            "Легковые авто".into()
        }
    }

    /// Mirror Python `_switch_game`: the whole snapshot is produced in a worker
    /// and a missing installation is rejected before any state is replaced.
    fn switch_game(&mut self, game: &str) {
        if game != "ets2" && game != "ats" {
            self.toast("Ошибка", "Неизвестная игра", ToastKind::Error);
            return;
        }
        if game == self.game {
            self.toast(
                "Игра уже выбрана",
                format!("Сейчас открыта {}", self.game_label()),
                ToastKind::Info,
            );
            return;
        }
        let short = if game == "ats" { "ATS" } else { "ETS 2" };
        self.toast(
            "Переключение",
            format!("Загружаю данные {short}..."),
            ToastKind::Info,
        );
        let game = game.to_string();
        let hidden = self
            .settings
            .get("plugins_hidden")
            .and_then(Value::as_object)
            .and_then(|map| map.get(&game))
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let docs_by_game = saved_docs_paths(&self.settings);
        let settings = self.settings.clone();
        let auto_load = Self::pref_bool(&self.prefs, "auto_load_save");
        self.dispatch_heavy("Переключение игры", move || {
            // Python's `_refresh_game_availability()` treats a custom Documents
            // folder as an installed game, so a manually configured ATS/ETS2
            // path must stay switchable without a Steam installation.
            let docs_override = docs_by_game
                .get(&game)
                .map(PathBuf::from)
                .filter(|path| path.exists());
            let info = paths::detect_game(&game, docs_override);
            if info.state == "missing" {
                return HeavyResult::Message {
                    title: "Игра не найдена".to_string(),
                    message: info.error,
                    kind: ToastKind::Warn,
                };
            }
            let docs_path = info
                .docs
                .as_ref()
                .and_then(|p| p.to_str())
                .unwrap_or_default()
                .to_string();
            let steam_path = info
                .steam
                .as_ref()
                .and_then(|p| p.to_str())
                .unwrap_or_default()
                .to_string();
            let plugin_dir = plugin_manager_dir(&game, &steam_path);
            let save_path = if auto_load {
                auto_load_candidates(&settings, &game, &docs_path)
                    .into_iter()
                    .next()
                    .unwrap_or_default()
            } else {
                String::new()
            };
            HeavyResult::Snapshot(Box::new(build_snapshot(
                &game,
                &docs_path,
                &steam_path,
                &save_path,
                "",
                &plugin_dir,
                hidden,
                &docs_by_game,
            )))
        });
    }

    // ─── data refresh ────────────────────────────────────────────────────────

    fn load_save(&mut self) {
        let path = PathBuf::from(&self.save_path);
        if !path.is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        self.dispatch_heavy("Чтение сохранения", move || match load_save_data(&path)
        {
            Ok((text, format, vehicles, owned)) => HeavyResult::SaveLoaded {
                path: path.to_string_lossy().into_owned(),
                text,
                format,
                vehicles,
                owned,
            },
            Err(err) => HeavyResult::Message {
                title: "Ошибка".into(),
                message: format!("Не удалось прочитать сохранение: {err}"),
                kind: ToastKind::Error,
            },
        });
    }

    fn refresh_saves(&mut self) {
        let docs_path = self.docs_path.clone();
        let current_save = self.save_path.clone();
        self.dispatch_heavy("Поиск сохранений", move || {
            let (saves, recent) = scan_saves_data(&docs_path, &current_save);
            HeavyResult::SaveList { saves, recent }
        });
    }

    fn refresh_mods(&mut self) {
        let docs_path = self.docs_path.clone();
        let steam_path = self.steam_path.clone();
        let game = self.game.clone();
        let selected_profile = self.selected_profile.clone();
        self.dispatch_heavy("Сканирование модов", move || {
            let (profiles, selected_profile, mods, profile_active_mods, profile_error) =
                scan_mods_data(&docs_path, &steam_path, &game, &selected_profile);
            HeavyResult::ModsScanned {
                profiles,
                selected_profile,
                mods,
                profile_active_mods,
                profile_error,
            }
        });
    }

    fn profile_sii_path(&self) -> Option<PathBuf> {
        if self.docs_path.is_empty() || self.selected_profile.is_empty() {
            return None;
        }
        Some(crate::mod_manager::profile_dir(
            Path::new(&self.docs_path),
            &self.selected_profile,
        ))
    }

    /// Mirror Python `_config_file()`: always derive `config.cfg` from the
    /// discovered game documents directory, never from a persisted path.
    fn python_config_path(&self) -> PathBuf {
        Path::new(&self.docs_path).join("config.cfg")
    }

    /// Mirror Python `mod_mgr.profile_path / "profile.sii"`.
    fn python_profile_sii_path(&self) -> Option<PathBuf> {
        self.profile_sii_path().map(|path| path.join("profile.sii"))
    }

    fn refresh_order_history(&mut self) {
        self.order_history = OrderHistory::new(Path::new(&self.docs_path), &self.game);
        let limit = Self::pref_int(&self.prefs, "order_history_limit")
            .clamp(1, 100)
            .max(1) as usize;
        let profile_label = self
            .profiles
            .iter()
            .find(|(id, _)| id == &self.selected_profile)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| self.selected_profile.clone());
        self.order_history_entries = self
            .order_history
            .list_for(&profile_label)
            .into_iter()
            .take(limit)
            .map(|entry| {
                (
                    format!("{} · {}", entry.time, entry.profile),
                    entry.id.clone(),
                )
            })
            .collect();
        if !self
            .order_history_entries
            .iter()
            .any(|(label, _)| label == &self.selected_order_history)
        {
            self.selected_order_history = self
                .order_history_entries
                .first()
                .map(|(label, _)| label.clone())
                .unwrap_or_else(|| "Нет снимков".to_string());
        }
    }

    fn current_mod_keys(&self) -> Vec<String> {
        self.mods
            .iter()
            .filter(|row| row.active)
            .map(|row| {
                if !row.profile_key.is_empty() {
                    row.profile_key.clone()
                } else if row.is_workshop {
                    format!("workshop/{}/{}", row.path, row.filename)
                } else {
                    format!("mod/{}", row.filename)
                }
            })
            .collect()
    }

    /// Write the displayed active mod list in a worker.  Every profile write
    /// still goes through the validated, backup-first `mod_order::save_keys`.
    fn queue_write_mod_order(&mut self, suffix: String, snapshot_id: Option<String>) {
        let Some(profile) = self.profile_sii_path() else {
            self.toast("Не удалось сохранить", "Профиль не выбран", ToastKind::Warn);
            return;
        };
        let keys = self.current_mod_keys();
        let original = self.profile_active_mods.clone();
        let docs = PathBuf::from(&self.docs_path);
        let game = self.game.clone();
        self.dispatch_heavy("Сохранение порядка", move || {
            write_mod_order_data(profile, keys, original, suffix, docs, game, snapshot_id)
        });
    }

    fn remember_mods(&mut self) {
        self.mod_history.push(self.mods.clone());
        if self.mod_history.len() > 16 {
            self.mod_history.remove(0);
        }
    }

    fn apply_mod_conflicts(&mut self) {
        let mut entries: Vec<mod_order::ScannedMod> =
            self.mods.iter().map(scanned_mod_from_row).collect();
        mod_order::check_conflicts(&mut entries);
        for (row, entry) in self.mods.iter_mut().zip(entries.into_iter()) {
            row.conflict = entry.conflict_reason;
            row.has_conflict = !row.conflict.is_empty();
            row.conflict_with = entry.conflict_with;
        }
    }

    fn recompute_active_flags(&mut self) {
        let count = self.mods.iter().filter(|row| row.active).count();
        for (index, row) in self.mods.iter_mut().enumerate() {
            row.active = index < count;
            row.index = index + 1;
        }
        self.apply_mod_conflicts();
    }

    fn rollback_mod_order(&mut self) {
        let Some((_, id)) = self
            .order_history_entries
            .iter()
            .find(|(label, _)| label == &self.selected_order_history)
            .cloned()
        else {
            self.toast(
                "Нет снимка",
                "Сначала сохраните порядок хотя бы раз",
                ToastKind::Warn,
            );
            return;
        };
        let Some(profile) = self.profile_sii_path() else {
            self.toast("Не удалось откатить", "Профиль не выбран", ToastKind::Warn);
            return;
        };
        let docs = PathBuf::from(&self.docs_path);
        let game = self.game.clone();
        self.dispatch_heavy("Откат порядка", move || {
            let history = OrderHistory::new(&docs, &game);
            match history.restore(&id, &profile) {
                Ok(message) => HeavyResult::ModOrderRestored { message, ok: true },
                Err(message) => HeavyResult::ModOrderRestored { message, ok: false },
            }
        });
    }

    fn move_mod(&mut self, index: usize, delta: isize) {
        let target = index as isize + delta;
        if target < 0 || target as usize >= self.mods.len() {
            self.toast(
                "Порядок модов",
                if delta < 0 {
                    "Это уже первый мод"
                } else {
                    "Это уже последний мод"
                },
                ToastKind::Info,
            );
            return;
        }
        self.remember_mods();
        self.mods.swap(index, target as usize);
        self.recompute_active_flags();
    }

    /// Toggle a mod between the active prefix and the inactive tail of the
    /// profile order, then persist it.
    fn toggle_mod_active(&mut self, index: usize) {
        if index >= self.mods.len() {
            return;
        }
        self.remember_mods();
        let active_count = self.mods.iter().filter(|row| row.active).count();
        let target = active_count.saturating_sub(1);
        self.mods.swap(index, target);
        self.recompute_active_flags();
        self.save_mod_order();
    }

    fn auto_sort_mods(&mut self) {
        if !self.profile_error.is_empty() {
            self.toast(
                "Не удалось прочитать профиль",
                self.profile_error.clone(),
                ToastKind::Warn,
            );
            return;
        }
        self.remember_mods();
        let mut entries: Vec<mod_order::ScannedMod> =
            self.mods.iter().map(scanned_mod_from_row).collect();
        mod_order::auto_sort(&mut entries);
        self.mods = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| mod_row_from(entry, index + 1, ""))
            .collect();
        self.refresh_mod_version_tips();
        let active = self.mods.iter().filter(|row| row.active).count();
        let conflicts = self.mods.iter().filter(|row| row.has_conflict).count();
        let extra = if conflicts > 0 {
            format!("\nКонфликтов: {conflicts}")
        } else {
            "\nКонфликтов нет".to_string()
        };
        self.toast(
            "Порядок расставлен",
            format!("{active} модов.{extra}"),
            if conflicts > 0 {
                ToastKind::Warn
            } else {
                ToastKind::Success
            },
        );
    }

    /// Worker-backed counterpart of Python `_import_profile_order`.
    fn import_profile_order(&mut self) {
        let filter = format!(
            "Профиль {}|*.sii|Все файлы|*.*",
            if self.game == "ats" { "ATS" } else { "ETS2" }
        );
        let Some(path) = native_dialogs::pick_open_file(
            "Чужой profile.sii с нужным порядком",
            &filter,
            None,
        ) else {
            self.toast("Импорт отменён", "Файл профиля не выбран", ToastKind::Info);
            return;
        };
        self.dispatch_heavy("Импорт порядка", move || {
            match crate::order_import::read_profile_keys(&path) {
                Ok(names) => HeavyResult::ModImportNames {
                    names,
                    source: "профиля".to_string(),
                    allow_reverse: false,
                },
                Err(err) => HeavyResult::Message {
                    title: "Ошибка чтения профиля".to_string(),
                    message: err,
                    kind: ToastKind::Error,
                },
            }
        });
    }

    /// Worker-backed counterpart of Python `_import_photo_order`.
    fn import_photo_order(&mut self) {
        let paths = native_dialogs::pick_open_files(
            "Скриншоты со списком модов (можно выбрать несколько)",
            "Изображения|*.png;*.jpg;*.jpeg;*.bmp|Все файлы|*.*",
            None,
        );
        if paths.is_empty() {
            self.toast("Импорт отменён", "Снимки не выбраны", ToastKind::Info);
            return;
        }
        self.toast(
            "Распознаю фото",
            format!("Обрабатываю {} снимков...", paths.len()),
            ToastKind::Info,
        );
        self.dispatch_heavy("Распознавание фото", move || {
            match crate::order_import::read_photo_order(&paths) {
                Ok(names) => HeavyResult::ModImportNames {
                    names,
                    source: format!("{} фото", paths.len()),
                    allow_reverse: true,
                },
                Err(err) => HeavyResult::Message {
                    title: "Ошибка распознавания".to_string(),
                    message: err,
                    kind: ToastKind::Error,
                },
            }
        });
    }

    /// Python `_show_import_preview`: fuzzy matching is cheap enough for the
    /// UI thread, but OCR / profile parsing always happens in a worker.
    fn show_import_preview(&mut self, names: Vec<String>, source: String, allow_reverse: bool) {
        if names.is_empty() {
            self.toast(
                "Ничего не найдено",
                "OCR не прочитал текст с фото. Нужен чёткий снимок списка модов; отсутствие мода локально не мешает распознаванию.",
                ToastKind::Warn,
            );
            return;
        }
        let installed: Vec<mod_order::ScannedMod> =
            self.mods.iter().map(scanned_mod_from_row).collect();
        let (mut matches, unmatched) = if Self::pref_bool(&self.prefs, "order_auto_match") {
            let (matches, unmatched) = crate::order_import::match_order(&names, &installed);
            (
                matches,
                unmatched
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>(),
            )
        } else {
            (
                names
                    .iter()
                    .map(|name| (name.clone(), None, 0.0))
                    .collect(),
                names.clone(),
            )
        };
        let reverse = allow_reverse;
        if reverse {
            matches.reverse();
        }
        self.mod_import_matches = matches;
        self.mod_import_unmatched = unmatched;
        self.mod_import_source = source;
        self.mod_import_allow_reverse = allow_reverse;
        self.mod_import_reverse = reverse;
        self.mod_import_open = true;
    }

    fn toggle_import_direction(&mut self) {
        self.mod_import_reverse = !self.mod_import_reverse;
        self.mod_import_matches.reverse();
    }

    /// Python `_apply_imported_order`: matched mods go first, the rest of the
    /// active mods keep their relative order below them, and connectors are
    /// lifted back above the maps they patch.
    fn apply_mod_import(&mut self) {
        if self.mod_import_matches.is_empty() {
            self.toast("Нет порядка", "Вставьте список модов", ToastKind::Warn);
            return;
        }
        self.remember_mods();
        let total = self.mod_import_matches.len();
        let mut ordered: Vec<mod_order::ScannedMod> = self
            .mod_import_matches
            .iter()
            .filter_map(|(_, entry, _)| entry.clone())
            .collect();
        for entry in &mut ordered {
            entry.active = true;
        }
        let used: HashSet<String> = ordered.iter().map(scanned_mod_identity).collect();
        let rest: Vec<mod_order::ScannedMod> = self
            .mods
            .iter()
            .filter(|row| row.active)
            .map(scanned_mod_from_row)
            .filter(|entry| !used.contains(&scanned_mod_identity(entry)))
            .collect();
        let mut final_mods = ordered.clone();
        final_mods.extend(rest);
        let recognised = ordered.len();
        mod_order::place_connectors(&mut final_mods);
        let inactive: Vec<mod_order::ScannedMod> = self
            .mods
            .iter()
            .filter(|row| !row.active)
            .map(scanned_mod_from_row)
            .collect();
        let mut all = final_mods;
        all.extend(inactive);
        let game_ver = game_version_for(&self.game, &self.docs_path);
        for (index, entry) in all.iter_mut().enumerate() {
            entry.load_order = if entry.active { index } else { 9999 };
        }
        mod_order::check_conflicts(&mut all);
        self.mods = all
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                mod_row_from(
                    entry,
                    if entry.active { index + 1 } else { 10_000 },
                    &game_ver,
                )
            })
            .collect();
        self.refresh_mod_version_tips();
        self.mod_import_open = false;
        self.toast(
            "Порядок применён",
            format!(
                "{recognised} модов из {total} распознано. Нажмите «Сохранить», чтобы записать в профиль."
            ),
            ToastKind::Success,
        );
    }

    fn refresh_mod_version_tips(&mut self) {
        let game_ver = game_version_for(&self.game, &self.docs_path);
        for row in &mut self.mods {
            let (version, tip) = version_check::version_status(
                &row.raw_version,
                &row.name,
                &game_ver,
                &row.description,
            );
            row.version = version;
            row.version_tip = tip;
        }
    }

    fn save_mod_order(&mut self) {
        let profile_label = self
            .profiles
            .iter()
            .find(|(id, _)| id == &self.selected_profile)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| self.selected_profile.clone());
        let snapshot = self
            .order_history
            .snapshot(&self.profile_sii_path().unwrap_or_default(), &profile_label);
        self.refresh_order_history();
        let snapshot_id = snapshot.map(|entry| entry.id);
        let suffix = if snapshot_id.is_some() {
            " · снимок в истории".to_string()
        } else {
            String::new()
        };
        self.queue_write_mod_order(suffix, snapshot_id);
    }

    /// Delete a mod file/folder from disk after the confirmation dialog.  The
    /// path is validated against the local mod folder or the Workshop root so
    /// a stale/crafted row can never delete an arbitrary file.
    fn delete_mod(&mut self, index: usize) {
        let Some(row) = self.mods.get(index).cloned() else {
            return;
        };
        let Some(path) = mod_delete_path(&row, &self.steam_path, &self.game) else {
            self.toast("Мод не найден", "Файл уже отсутствует на диске", ToastKind::Warn);
            return;
        };
        let root = if row.is_workshop {
            workshop_dir_for(&self.steam_path, &self.game).unwrap_or_default()
        } else {
            PathBuf::from(&self.docs_path).join("mod")
        };
        if root.as_os_str().is_empty() || !path.starts_with(&root) {
            self.toast("Отменено", "Путь мода вне разрешённой папки", ToastKind::Error);
            return;
        }
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {
                self.mods.remove(index);
                self.recompute_active_flags();
                self.toast("Мод удалён", &row.name, ToastKind::Success);
                // Rewrite the profile so the deleted key stops being active,
                // then rescan to keep the list in sync with the disk.
                self.save_mod_order();
                self.refresh_mods();
            }
            Err(error) => self.toast(
                "Не удалось удалить мод",
                error.to_string(),
                ToastKind::Error,
            ),
        }
    }

    fn refresh_plugins(&mut self) {
        let dir = self.plugin_dir.clone();
        self.dispatch_heavy("Плагины", move || {
            let (plugins, last_error) = plugin_scan_data(&dir);
            HeavyResult::PluginsScanned {
                plugins,
                last_error,
            }
        });
    }

    /// Re-read the current save in a worker, refreshing vehicles and owned
    /// models together so the two views can never disagree.
    fn reload_save_data(&mut self) {
        let path = PathBuf::from(&self.save_path);
        if !path.is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        self.dispatch_heavy("Обновление сохранения", move || {
            match load_save_data(&path) {
                Ok((text, format, vehicles, owned)) => HeavyResult::SaveLoaded {
                    path: path.to_string_lossy().into_owned(),
                    text,
                    format,
                    vehicles,
                    owned,
                },
                Err(err) => error_result(format!("Не удалось прочитать сохранение: {err}")),
            }
        });
    }

    /// Installed local mods and Workshop items for the active game.  Passing
    /// these to the catalog scanner makes mod trucks available for purchase.
    fn catalog_mod_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if !self.docs_path.is_empty() {
            let local = PathBuf::from(&self.docs_path).join("mod");
            if local.is_dir() {
                roots.push(local);
            }
        }
        if let Some(workshop) = workshop_dir_for(&self.steam_path, &self.game) {
            roots.push(workshop);
        }
        roots
    }

    fn load_catalog(&mut self) {
        let game = self.game.clone();
        let mod_roots = self.catalog_mod_roots();
        let steam = self.steam_path.clone();
        let content = self.save_text.clone();
        self.catalog_requested = true;
        self.catalog_status = "Читаю каталог игровых definition-файлов…".into();
        self.dispatch_heavy("Каталог фур", move || {
            let steam_path = if steam.is_empty() {
                None
            } else {
                Some(PathBuf::from(&steam))
            };
            let exe = paths::game_exe(&game, steam_path.as_deref())
                .or_else(|| paths::detect_game(&game, None).exe);
            let status = match exe {
                None => format!(
                    "Для каталога нужна установленная игра ({})",
                    game.to_uppercase()
                ),
                Some(exe) => match TruckCatalog::from_install_with_mods(&game, &exe, &mod_roots) {
                    Ok(catalog) => {
                        let options = truck_purchase::inventory(&content, &catalog);
                        let models = options
                            .iter()
                            .map(|option| option.model.clone())
                            .collect::<Vec<_>>();
                        // Report catalog size, not just owned options: an empty
                        // or malformed save must never show "0 models".
                        let status = format!("Моделей в каталоге: {}", catalog.models.len());
                        return HeavyResult::CatalogLoaded {
                            models,
                            status,
                            catalog: Some(Arc::new(catalog)),
                            options,
                        };
                    }
                    Err(err) => format!("Ошибка каталога: {err}"),
                },
            };
            HeavyResult::CatalogLoaded {
                models: Vec::new(),
                status,
                catalog: None,
                options: Vec::new(),
            }
        });
    }

    // ─── safe writes ─────────────────────────────────────────────────────────

    fn apply_feature(&mut self, key: &str) {
        let Some(feature) = game_features::by_key(key) else {
            self.toast("Ошибка", "Функция не найдена", ToastKind::Error);
            return;
        };
        if feature.scope == "report" {
            let save_text = self.save_text.clone();
            let config_path = self.python_config_path();
            let profile_path = self.python_profile_sii_path();
            let title = feature.title.to_string();
            let key = key.to_string();
            self.dispatch_heavy("Отчёт", move || {
                let config_text = fs::read(config_path)
                    .map(|raw| String::from_utf8_lossy(&raw).into_owned())
                    .unwrap_or_default();
                let profile_text = profile_path
                    .and_then(|path| fs::read(path).ok())
                    .map(|raw| String::from_utf8_lossy(&raw).into_owned())
                    .unwrap_or_default();
                HeavyResult::Report {
                    title,
                    text: build_report(&key, &save_text, &config_text, &profile_text),
                }
            });
            return;
        }
        if feature.scope == "save" {
            // Python `_feature_run` routes save features through `_t_edit`, so
            // `confirm_edits`, backup-first write and exact result wording all
            // match the tuner path.  The two career features are game-aware.
            let title = feature.title.to_string();
            let apply = feature.apply;
            let key = key.to_string();
            let game = self.game.clone();
            self.apply_save_edit(title, move |text| match key.as_str() {
                "career_truck" => {
                    crate::game_features::set_vehicle_mode_for_game(text, "truck", &game)
                }
                "career_alt" => {
                    let mode = match game.as_str() {
                        "ets2" => "bus",
                        "ats" => "car",
                        _ => "",
                    };
                    crate::game_features::set_vehicle_mode_for_game(text, mode, &game)
                }
                _ => apply(text),
            });
            return;
        }

        let scope = feature.scope;
        let path = if scope == "config" {
            if self.docs_path.is_empty() {
                self.toast(
                    "Путь не найден",
                    "Укажите папку игры",
                    ToastKind::Warn,
                );
                return;
            }
            let path = self.python_config_path();
            if !path.is_file() {
                self.toast("Нет config.cfg", "Запустите игру один раз", ToastKind::Warn);
                return;
            }
            path
        } else {
            let Some(path) = self.python_profile_sii_path().filter(|path| path.is_file()) else {
                self.toast(
                    "Файл не найден",
                    "Проверьте путь к игре/профиль",
                    ToastKind::Warn,
                );
                return;
            };
            path
        };
        let title = feature.title.to_string();
        let apply = feature.apply;
        let scope = scope.to_string();
        self.dispatch_heavy(title.clone(), move || {
            prepare_feature_file_edit(path, &scope, title, move |text| apply(text))
        });
    }

    fn apply_money_value(&mut self, amount: i64, alt: bool) {
        if self.save_text.is_empty()
            || self.save_path.is_empty()
            || !Path::new(&self.save_path).is_file()
        {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let _ = alt;
        self.apply_save_edit("Деньги", move |text| {
            save_tools::set_money(text, &amount.to_string())
        });
    }

    fn apply_money(&mut self) {
        let Some(amount) = save_tools::parse_money_input(&self.entry_money) else {
            self.toast(
                "Ошибка",
                "Введите сумму, например 1000000 или 1кк",
                ToastKind::Warn,
            );
            return;
        };
        self.apply_money_value(amount, false);
    }

    fn apply_alt_money(&mut self) {
        let Some(amount) = save_tools::parse_money_input(&self.alt_entry_money) else {
            self.toast(
                "Ошибка",
                "Введите сумму, например 1000000 или 1кк",
                ToastKind::Warn,
            );
            return;
        };
        self.apply_money_value(amount, true);
    }

    fn money_display(&self, amount: i64) -> String {
        format_money_value(amount, &self.prefs)
    }

    /// Mirror Python's save-load behaviour: as soon as a save is in memory the
    /// money and level fields show its actual values instead of placeholders.
    fn prefill_save_fields(&mut self) {
        if self.save_text.is_empty() {
            return;
        }
        let format = self.pref_str("money_format");
        let money = Self::normalize_money_entry(
            &self.money_display(save_tools::read_money(&self.save_text)),
            &format,
        );
        self.entry_money = money.clone();
        self.alt_entry_money = money;
        let level = save_tools::current_level(&self.save_text).to_string();
        self.entry_level = level.clone();
        self.alt_entry_level = level;
    }

    /// Add thousands separators while the user types, without touching a
    /// colloquial suffix (`1кк`, `2,5м`, `10kk`).  Malformed or empty input is
    /// returned byte-for-byte: it must never turn into `0`.
    fn normalize_money_entry(text: &str, format: &str) -> String {
        let (body, suffix) = split_money_suffix(text);
        let Some(grouped) = group_money_body(body, format) else {
            return text.to_string();
        };
        format!("{grouped}{suffix}")
    }

    fn money_preset(&mut self, mode: &str, amount: i64) {
        if mode == "clear" {
            self.entry_money.clear();
            self.toast(
                "Сумма очищена",
                "Поле деньги пусто — правка не применялась",
                ToastKind::Info,
            );
            return;
        }
        let Some(value) = money_preset_value(&self.entry_money, &self.save_text, mode, amount)
        else {
            self.toast(
                "Нет суммы",
                "Введите сумму или загрузите сохранение",
                ToastKind::Warn,
            );
            return;
        };
        // Quick buttons only prefill the field.  The separate apply button is
        // the sole path that can dispatch a save edit.
        self.entry_money = self.money_display(value);
    }

    fn apply_level(&mut self) {
        let Some(level) = parse_int_entry(&self.entry_level) else {
            self.toast("Ошибка", "Введите целый уровень (1–151)", ToastKind::Warn);
            return;
        };
        if !(1..=151).contains(&level) {
            self.toast("Ошибка", "Введите целый уровень (1–151)", ToastKind::Warn);
            return;
        }
        if !Path::new(&self.save_path).is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        self.apply_save_edit("Уровень", move |text| save_tools::set_level(text, level));
    }

    /// Python `_t_edit`: guard on a loaded save, honour `confirm_edits`, then
    /// run the transform/validate/backup-write pipeline on a worker.
    fn apply_save_edit<F>(&mut self, title: impl Into<String>, edit: F)
    where
        F: FnOnce(&str) -> (String, usize) + Send + 'static,
    {
        if self.save_text.is_empty()
            || self.save_path.is_empty()
            || !Path::new(&self.save_path).is_file()
        {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let title = title.into();
        if Self::pref_bool(&self.prefs, "confirm_edits") {
            self.pending_edit = Some(PendingEdit {
                title,
                edit: Box::new(edit),
            });
            return;
        }
        self.commit_save_edit(title, Box::new(edit));
    }

    fn commit_save_edit(
        &mut self,
        title: String,
        edit: Box<dyn FnOnce(&str) -> (String, usize) + Send>,
    ) {
        let path = PathBuf::from(&self.save_path);
        let text = self.save_text.clone();
        let format = self.save_format.clone();
        self.dispatch_heavy(title.clone(), move || {
            prepare_tuner_edit(path, text, format, title, edit)
        });
    }

    /// Python `_t_skills`: mode-aware keys/caps and player-owned driver scope.
    fn t_skills(&mut self, mode: &str) {
        let (keys, _labels, caps) = save_tools::skills_for_mode(mode);
        if keys.is_empty() {
            self.toast(
                "Недоступно",
                "У легковых авто нет навыков фур",
                ToastKind::Warn,
            );
            return;
        }
        if mode != "truck" && !save_tools::has_skill_keys(&self.save_text, &keys) {
            self.toast(
                "Навыки не найдены",
                "В этом сохранении нет полей навыков выбранного режима",
                ToastKind::Warn,
            );
            return;
        }
        let values: HashMap<String, i64> = caps
            .iter()
            .map(|(key, cap)| ((*key).to_string(), *cap))
            .collect();
        // Apply to the whole save so the player's skills in the `economy`
        // unit are raised too.  Scoping to hired drivers only left the
        // player's own skills untouched in saves without driver units.
        let keys: Vec<&'static str> = keys;
        self.apply_save_edit("Навыки", move |text| {
            save_tools::set_skills_with_keys(text, &values, None, &keys)
        });
    }

    /// Python `_t_skill_level`: one rank button, clamped and mode-scoped.
    fn t_skill_level(&mut self, key: &str, level: i64, mode: &str) {
        let (keys, labels, caps) = save_tools::skills_for_mode(mode);
        let Some((_, cap)) = caps.iter().find(|(name, _)| *name == key) else {
            self.toast(
                "Навык не найден",
                format!("В режиме «{mode}» нет навыка {key}"),
                ToastKind::Warn,
            );
            return;
        };
        let level = level.max(0).min(*cap);
        if mode != "truck" && !save_tools::has_skill_keys(&self.save_text, &[key]) {
            self.toast(
                "Навык не найден",
                "В сохранении нет поля этого навыка",
                ToastKind::Warn,
            );
            return;
        }
        let ids = if mode == "truck" {
            Some(save_tools::owned_driver_ids(&self.save_text))
        } else {
            None
        };
        let mut values = HashMap::new();
        values.insert(key.to_string(), level);
        let label = labels
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, label)| (*label).to_string())
            .unwrap_or_else(|| key.to_string());
        let title = format!("{label}: {level}");
        let keys: Vec<&'static str> = keys;
        self.apply_save_edit(title, move |text| {
            save_tools::set_skills_with_keys(text, &values, ids.as_ref(), &keys)
        });
    }

    /// Python `_t_drivers_max`: all player-owned drivers, truck skill table.
    fn t_drivers_max(&mut self) {
        let ids = save_tools::owned_driver_ids(&self.save_text);
        let mut values: HashMap<String, i64> = save_tools::SKILL_KEYS
            .iter()
            .map(|key| ((*key).to_string(), save_tools::MAX_SKILL))
            .collect();
        values.insert("adr".to_string(), save_tools::MAX_ADR);
        self.apply_save_edit("Водители прокачаны", move |text| {
            save_tools::set_skills(text, &values, Some(&ids))
        });
    }

    /// Python `_t_one_skill` (used by the ADR 7 button).
    fn t_one_skill(&mut self, key: &str, value: i64) {
        let ids = save_tools::owned_driver_ids(&self.save_text);
        let mut values = HashMap::new();
        values.insert(key.to_string(), value);
        let title = format!("Навык {key}");
        self.apply_save_edit(title, move |text| {
            save_tools::set_skills(text, &values, Some(&ids))
        });
    }

    /// Python `_t_max_level`.
    fn t_max_level(&mut self) {
        self.apply_save_edit("Уровень 100", |text| save_tools::set_level(text, 100));
    }

    /// Python `_t_cities`: direct save unlock, not a discovery-only stub.
    fn t_cities(&mut self) {
        self.apply_save_edit("Города открыты", |text| {
            save_tools::unlock_cities(text, true)
        });
    }

    /// Python `_t_dealers`.
    fn t_dealers(&mut self) {
        self.apply_save_edit("Автосалоны открыты", |text| {
            save_tools::unlock_dealers(text, true)
        });
    }

    /// Python `_t_recruits`.
    fn t_recruits(&mut self) {
        self.apply_save_edit("Кадровые агентства открыты", |text| {
            save_tools::unlock_recruitments(text, true)
        });
    }

    /// Python `_t_garages`: exact guards before touching the save.
    fn t_garages(&mut self) {
        if self.save_text.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let (opened, total) = save_tools::garage_unlock_stats(&self.save_text);
        if total == 0 {
            self.toast("Гаражи", "В сохранении нет гаражей", ToastKind::Warn);
            return;
        }
        if opened == total {
            self.toast(
                "Гаражи",
                format!("Все гаражи уже открыты ({total})"),
                ToastKind::Info,
            );
            return;
        }
        self.apply_save_edit("Гаражи открыты", |text| save_tools::unlock_garages(text));
    }

    fn t_garages_upgrade(&mut self) {
        if self.save_text.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let (ready, total) = game_features::garages_upgrade_stats(&self.save_text);
        if total > 0 && ready == total {
            self.toast(
                "Гаражи улучшены",
                format!("Все {total} гаражей уже имеют максимальные слоты"),
                ToastKind::Info,
            );
            return;
        }
        self.apply_save_edit("Гаражи улучшены", |text| {
            game_features::garages_upgrade_all(text)
        });
    }

    fn start_dlc_download(&mut self) {
        if self.dlc_progress.lock().unwrap().busy {
            return;
        }
        let game = self.game.clone();
        let steam = if self.steam_path.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(&self.steam_path))
        };
        let install_root = paths::game_exe(&game, steam.as_deref())
            .or_else(|| paths::detect_game(&game, None).exe)
            .and_then(|exe| dlc_manager::install_root(&exe))
            .or_else(|| dlc_manager::fallback_install_root(&game));
        let progress = self.dlc_progress.clone();
        {
            let mut p = progress.lock().unwrap();
            p.busy = true;
            p.ok = false;
            p.log.clear();
            p.downloaded = 0;
            p.total = 0;
            p.push(format!("Игра: {}", game.to_uppercase()));
            match &install_root {
                Some(path) => p.push(format!("Корень игры: {}", path.display())),
                None => p.push("Игра не найдена — проверьте путь в настройках".to_string()),
            }
            p.push("Проверяю актуальную версию на сайте…");
        }
        let Some(install_root) = install_root else {
            self.ctx.request_repaint();
            return;
        };
        self.ctx.request_repaint();
        std::thread::spawn(move || {
            let result = dlc_manager::download_dlc(&game, &install_root, progress.clone());
            let mut p = progress.lock().unwrap();
            p.busy = false;
            p.ok = result.is_ok();
            match result {
                Ok(()) => p.push("DLC установлен".to_string()),
                Err(error) => p.push(format!("Ошибка: {error}")),
            }
        });
    }

    /// Python `_t_map100`: scan other local saves off-thread, merge the full
    /// base map, validate, then perform one backup-first write.
    fn t_map100(&mut self) {
        if self.save_text.is_empty() || self.save_path.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let path = self.save_path.clone();
        if !Path::new(&path).is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let docs = self.docs_path.clone();
        let game = self.game.clone();
        let text = self.save_text.clone();
        self.dispatch_heavy("Открываю карту", move || {
            let (reference, source) = find_map_reference(&docs, &path);
            let (edited, _count) = save_tools::unlock_map(&text, &reference, &game);
            if let Err(reason) = save_manager::validate_save_edit(&text, &edited) {
                return HeavyResult::Message {
                    title: "Правка отменена".to_string(),
                    message: reason,
                    kind: ToastKind::Error,
                };
            }
            let backup = match write_backup(Path::new(&path), &edited, "Карта") {
                Ok(backup) => backup,
                Err(err) => {
                    return HeavyResult::Message {
                        title: "Правка отменена".to_string(),
                        message: err,
                        kind: ToastKind::Error,
                    }
                }
            };
            let _ = backup;
            let full = full_discovered_ids(&game);
            let toast = if !source.trim().is_empty() {
                format!(
                    "{} точек базовой карты + {} из сохранений",
                    full.len(),
                    reference.len()
                )
            } else if !full.is_empty() {
                format!("Открыто точек: {}", full.len())
            } else {
                String::new()
            };
            let vehicles = parse_vehicles(&edited);
            let owned = parse_owned_models(&edited);
            HeavyResult::MapUnlocked {
                path,
                text: edited,
                // The worker wrote decoded text SII, even if the original was
                // encrypted/binary; future edits must see the new format.
                format: "text".to_string(),
                vehicles,
                owned,
                reference,
                source,
                toast,
            }
        });
    }

    fn alt_mode(&self) -> &'static str {
        match self.game.as_str() {
            "ets2" => "bus",
            "ats" => "car",
            _ => "",
        }
    }

    /// Python `_t_vehicle_mode`: the same guarded `_t_edit` path, with the
    /// game-specific mode and the exact `Режим: {label}` title.
    fn t_vehicle_mode(&mut self, key: &str) {
        let mode = if key == "alt" { self.alt_mode() } else { "truck" };
        if mode.is_empty() {
            self.toast(
                "Недоступно",
                "Для этой игры такой режим недоступен",
                ToastKind::Warn,
            );
            return;
        }
        let label = if key == "alt" {
            self.alt_label()
        } else {
            "Грузовик".to_string()
        };
        let game = self.game.clone();
        self.apply_save_edit(format!("Режим: {label}"), move |text| {
            crate::game_features::set_vehicle_mode_for_game(text, mode, &game)
        });
    }

    /// Render Python's `_build_skills_table` for the given career mode.
    fn ui_skills_table(&mut self, ui: &mut egui::Ui, mode: &str) {
        let p = self.palette.clone();
        let (_keys, labels, caps) = save_tools::skills_for_mode(mode);
        if mode == "car" {
            ctk::label(ui, &p, "У легковых авто нет навыков фур. Прогресс: рейтинг курьера (последние 25 заказов), отзывы и серия идеальных доставок.\nРейтинг: Ужасно, Плохо, Неудовлетворительно, Удовлетворительно, Хорошо, Идеально\nПороги уровней: 2.6 / 3.6 / 4.6 · Серии: 2 / 5 / 10 / 20 доставок.", 10.0, true);
            return;
        }
        for (key, label) in &labels {
            ui.horizontal(|ui| {
                ctk::label(ui, &p, *label, 11.0, true);
                let cap = caps
                    .iter()
                    .find(|(candidate, _)| candidate == key)
                    .map(|(_, cap)| *cap)
                    .unwrap_or(0);
                for level in 1..=cap {
                    let text = level.to_string();
                    if ctk::button(ui, &p, &text, false, 30.0) {
                        self.t_skill_level(key, level, mode);
                    }
                }
            });
        }
        let note = if mode == "truck" {
            "Цифра = целевой уровень. Текущий не понижается."
        } else {
            "У автобусов 3 ранга; английские названия — из SCS Wiki (в ATS русской локализации этих строк нет)."
        };
        ctk::label(ui, &p, note, 9.0, true);
    }

    /// Python `_t_character_preset`: the target level and skills are merged
    /// with the save so an existing character is never lowered.
    fn apply_character_preset(&mut self, name: &str) {
        let (level_target, all_skills, adr_target) = match name {
            "Новичок" => (1, false, 0),
            "Дальнобойщик" => (30, true, 0),
            "ADR 7" => (1, false, 7),
            "Максимум" => (100, true, 7),
            other => {
                self.toast(
                    "Ошибка",
                    format!("Неизвестный пресет «{other}»"),
                    ToastKind::Error,
                );
                return;
            }
        };
        if self.save_text.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        // Python merges preset targets into the player's current character and
        // scopes all driver fields to owned drivers, never AI/recruit drivers.
        let mut targets: HashMap<String, i64> = HashMap::new();
        if all_skills {
            for key in save_tools::SKILL_KEYS {
                targets.insert(key.to_string(), save_tools::MAX_SKILL);
            }
        }
        let (level, merged) =
            save_tools::character_preset_values(&self.save_text, level_target, Some(&targets), adr_target);
        let values: HashMap<String, i64> = merged.into_iter().collect();
        let ids = save_tools::owned_driver_ids(&self.save_text);
        let title = format!("Пресет «{name}»");
        self.apply_save_edit(title, move |text| {
            let (edited, level_count) = save_tools::set_level(text, level);
            let (edited, skill_count) = save_tools::set_skills(&edited, &values, Some(&ids));
            (edited, level_count + skill_count)
        });
    }

    fn apply_alt_level(&mut self) {
        let Some(level) = parse_int_entry(&self.alt_entry_level) else {
            self.toast("Ошибка", "Введите целый уровень (1–151)", ToastKind::Warn);
            return;
        };
        if !(1..=151).contains(&level) {
            self.toast("Ошибка", "Введите целый уровень (1–151)", ToastKind::Warn);
            return;
        }
        if !Path::new(&self.save_path).is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        self.apply_save_edit("Уровень", move |text| save_tools::set_level(text, level));
    }

    fn edit_selected(&mut self, action: &str) {
        let Some(uid) = self.selected_vehicle.clone() else {
            self.toast(
                "Нет выбора",
                "Выберите машину во вкладке «Ремонт»",
                ToastKind::Warn,
            );
            return;
        };
        if !Path::new(&self.save_path).is_file() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        let action = action.to_string();
        if !matches!(action.as_str(), "repair" | "refuel" | "odometer" | "profit") {
            self.toast("Ошибка", format!("Неизвестное действие «{action}»"), ToastKind::Error);
            return;
        }
        let title = format!("Выбранная машина: {action}");
        self.apply_save_edit(title, move |text| match action.as_str() {
            "repair" => game_features::repair_one(text, &uid),
            "refuel" => game_features::refuel_one(text, &uid),
            "odometer" => game_features::odometer_one(text, &uid),
            "profit" => game_features::profit_log_reset_one(text, &uid),
            _ => (text.to_string(), 0),
        });
    }

    fn apply_config_entries(&mut self, keys: &[String], title: &str) {
        // Python `_config_file()` always derives config.cfg from the active
        // game's Documents folder.  A stale persisted path made every
        // graphics/FPS button appear to do nothing.
        let path = self.python_config_path();
        if self.docs_path.trim().is_empty() {
            self.toast(
                "Путь не найден",
                "Укажите папку игры",
                ToastKind::Warn,
            );
            return;
        }
        if !path.is_file() {
            self.toast(
                "Нет config.cfg",
                "Запустите игру один раз",
                ToastKind::Warn,
            );
            return;
        }
        // Python `_apply_config_values()` writes the whole current entry map,
        // including empty values; only the dedicated cvar button narrows it.
        let values: Vec<(String, String)> = self
            .gfx_entries
            .iter()
            .filter(|(key, _)| keys.is_empty() || keys.contains(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let title = title.to_string();
        self.dispatch_heavy(title.clone(), move || {
            prepare_config_change(path, values, title)
        });
    }

    fn toggle_plugin(&mut self, index: usize) {
        let Some(plugin) = self.plugins.get(index).cloned() else {
            self.toast("Плагин", "Список плагинов обновляется", ToastKind::Info);
            return;
        };
        // Python renames synchronously, then invalidates the cache and
        // re-renders.  Doing both in one worker keeps the toast and the fresh
        // list in a single result, so the rescan cannot supersede the toast.
        let dir = self.plugin_dir.clone();
        self.dispatch_heavy("Плагин", move || {
            let (message, error) = match crate::plugin_manager::toggle(&plugin) {
                Ok(message) => (message, false),
                Err(err) => (err, true),
            };
            let (plugins, last_error) = plugin_scan_data(&dir);
            HeavyResult::PluginToggled {
                plugins,
                last_error,
                message,
                error,
            }
        });
    }

    fn toggle_hidden_plugin(&mut self, index: usize) {
        let Some(plugin) = self.plugins.get(index) else {
            self.toast("Плагин", "Список плагинов обновляется", ToastKind::Info);
            return;
        };
        let name = plugin.name.clone();
        if !self.hidden_plugins.remove(&name) {
            self.hidden_plugins.insert(name);
        }
        self.persist();
    }

    /// Python tries `os.startfile()` first and falls back to a raw
    /// `explorer <dir>` invocation.  `ShellExecuteW` is the same shell verb,
    /// so no `cmd.exe` window is created; only a failed fallback shows a toast.
    fn open_plugins_folder(&mut self) {
        let dir = self.plugin_dir.clone();
        if dir.is_empty() || !Path::new(&dir).is_dir() {
            self.toast("Ошибка", "Папка плагинов не найдена", ToastKind::Error);
            return;
        }
        if native_dialogs::open_url(&dir) {
            return;
        }
        let mut command = Command::new("explorer");
        command.arg(&dir);
        hide_console(&mut command);
        if let Err(err) = command.spawn() {
            self.toast("Ошибка", err.to_string(), ToastKind::Error);
        }
    }

    fn launch_game(&mut self) {
        // An explicit game EXE path takes priority over Steam auto-detection.
        let explicit = PathBuf::from(
            if self.game == "ats" {
                self.game_exe_ats.trim()
            } else {
                self.game_exe_ets2.trim()
            },
        );
        let exe = if explicit.is_file() {
            explicit
        } else {
            let steam = if self.steam_path.is_empty() {
                let default = PathBuf::from(r"C:\Program Files (x86)\Steam");
                default.exists().then_some(default)
            } else {
                Some(PathBuf::from(&self.steam_path))
            };
            match steam.and_then(|s| paths::game_exe(&self.game, Some(&s))) {
                Some(path) => path,
                None => {
                    self.toast(
                        "Путь к игре не найден",
                        "Укажите путь к exe игры в настройках",
                        ToastKind::Warn,
                    );
                    return;
                }
            }
        };
        let mut command = std::process::Command::new(exe);
        for arg in self.launch_args.split_whitespace() {
            command.arg(arg);
        }
        // Python starts the game via the shell verb; on Windows the GUI build
        // must never flash a console while spawning a child process.
        hide_console(&mut command);
        match command.spawn() {
            Ok(_) => self.toast(
                "Игра запускается",
                format!("{}", self.game.to_uppercase()),
                ToastKind::Success,
            ),
            Err(err) => self.toast("Не удалось запустить", err.to_string(), ToastKind::Error),
        }
    }

    // ─── UI: shell ───────────────────────────────────────────────────────────


    fn ui_sidebar(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        let rect = ui.max_rect();
        let painter = ui.painter().clone();
        let bg = ctk::fill(&p, "BG", "#07070B");
        let side = ctk::fill(&p, "SIDE", "#0C0C12");
        let surface = ctk::surface(&p);
        let surface_hi = ctk::surface_hi(&p);
        let edge = ctk::border(&p);
        let text = ctk::text_color(&p, false);
        let muted = ctk::text_color(&p, true);
        let faint = ctk::faint(&p);
        let accent = ctk::accent(&p);
        let accent_soft = ctk::fill(&p, "ACCENT_SOFT", "#3D3578");
        let accent_nav = Self::pref_bool(&self.prefs, "accent_nav");
        let reduce = Self::pref_bool(&self.prefs, "reduce_motion");

        // Ambient sidebar wash.  The halo behind the logo gives the flat panel
        // a sense of depth without touching any page-level rendering.
        ctk::paint_gradient(
            &painter,
            rect,
            0.0,
            ctk::lighten(side, 0.025),
            ctk::darken(bg, 0.10),
        );
        ctk::paint_glow(
            &painter,
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 190.0)),
            0.0,
            accent,
            7,
            9,
        );
        painter.line_segment(
            [
                egui::pos2(rect.right() - 1.0, rect.top()),
                egui::pos2(rect.right() - 1.0, rect.bottom()),
            ],
            egui::Stroke::new(1.0, ctk::with_alpha(edge, 150)),
        );

        let indent = 18.0_f32;
        let width = (rect.width() - indent * 2.0).max(120.0);
        let mut y = rect.top() + 22.0;
        let reserve = |ui: &mut egui::Ui, y: &mut f32, h: f32| -> egui::Rect {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.left() + indent, *y),
                egui::vec2(width, h),
            );
            ui.allocate_rect(r, egui::Sense::hover());
            *y += h;
            r
        };

        // Brand tile.  The subtitle is deliberately larger than the old
        // `TOOLSET · v1.1` line, so the tile is taller to fit it on two rows.
        let logo = reserve(ui, &mut y, 64.0);
        let tile = egui::Rect::from_min_size(logo.min, egui::vec2(48.0, 48.0));
        ctk::paint_glow(&painter, tile, 14.0, accent, 4, 30);
        ctk::paint_gradient(
            &painter,
            tile,
            14.0,
            ctk::lighten(accent, 0.24),
            ctk::darken(accent, 0.24),
        );
        let icon_rect = egui::Rect::from_center_size(tile.center(), egui::vec2(30.0, 30.0));
        let _ = ui.put(
            icon_rect,
            egui::Image::new(egui::include_image!("../../assets/app_icon.png"))
                .fit_to_exact_size(egui::vec2(30.0, 30.0)),
        );
        let brand_game = if self.game == "ats" { "ATS" } else { "ETS" };
        painter.text(
            egui::pos2(logo.min.x + 60.0, logo.min.y + 5.0),
            egui::Align2::LEFT_TOP,
            brand_game,
            ctk::bold_font(17.0),
            text,
        );
        painter.text(
            egui::pos2(logo.min.x + 60.0, logo.min.y + 31.0),
            egui::Align2::LEFT_TOP,
            "TOOLSET",
            ctk::bold_font(11.5),
            ctk::lighten(accent, 0.35),
        );
        painter.text(
            egui::pos2(logo.min.x + 60.0, logo.min.y + 47.0),
            egui::Align2::LEFT_TOP,
            "v1.1",
            ctk::bold_font(11.5),
            ctk::lighten(accent, 0.35),
        );
        y += 8.0;

        // Platform switch, drawn as a segmented control.
        painter.text(
            egui::pos2(rect.left() + indent, y + 6.0),
            egui::Align2::LEFT_TOP,
            "ПЛАТФОРМА",
            egui::FontId::new(9.5, egui::FontFamily::Proportional),
            faint,
        );
        y += 20.0;
        let segment = reserve(ui, &mut y, 38.0);
        ctk::paint_gradient(
            &painter,
            segment,
            12.0,
            ctk::darken(surface, 0.32),
            ctk::darken(surface, 0.48),
        );
        painter.rect_stroke(
            segment,
            12.0,
            egui::Stroke::new(1.0, ctk::with_alpha(edge, 190)),
            egui::StrokeKind::Middle,
        );
        let mut pending_game = None;
        for (index, (key, label)) in [("ets2", "ETS2"), ("ats", "ATS")].into_iter().enumerate() {
            let half = width * 0.5;
            let cell = egui::Rect::from_min_size(
                egui::pos2(segment.min.x + index as f32 * half + 3.0, segment.min.y + 3.0),
                egui::vec2(half - 6.0, 32.0),
            );
            let available = self.game_available.get(key).copied().unwrap_or(false);
            let on = self.game == key;
            // Theme accent for both platforms so the switch follows every
            // palette instead of staying cyan in amber/forest themes.
            let tone = accent;
            if on && available {
                ctk::paint_glow(&painter, cell, 10.0, tone, 3, 22);
                ctk::paint_gradient(
                    &painter,
                    cell,
                    10.0,
                    ctk::lighten(tone, 0.14),
                    ctk::darken(tone, 0.22),
                );
            }
            let label_color = if on && available {
                ctk::lighten(tone, 0.92)
            } else if available {
                muted
            } else {
                faint
            };
            painter.text(
                cell.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::new(11.5, egui::FontFamily::Proportional),
                label_color,
            );
            let response = ui.interact(cell, ui.scope_id().with(("platform", key)), egui::Sense::click());
            if response.clicked() && available {
                pending_game = Some(key);
            }
        }
        if let Some(game) = pending_game {
            self.switch_game(game);
        }
        let dlc_button = reserve(ui, &mut y, 34.0);
        let dlc_clicked = ui
            .put(
                dlc_button,
                egui::Button::new(
                    RichText::new("DLC · скачать")
                        .color(text)
                        .size(11.5)
                        .strong(),
                )
                .fill(ctk::lighten(surface_hi, 0.06))
                .stroke(egui::Stroke::new(1.0, ctk::with_alpha(edge, 190)))
                .corner_radius(10.0)
                .min_size(egui::vec2(width, 34.0)),
            )
            .clicked();
        if dlc_clicked {
            self.dlc_open = true;
        }
        y += 18.0;

        // Navigation.
        painter.text(
            egui::pos2(rect.left() + indent, y + 6.0),
            egui::Align2::LEFT_TOP,
            "НАВИГАЦИЯ",
            egui::FontId::new(9.5, egui::FontFamily::Proportional),
            faint,
        );
        painter.text(
            egui::pos2(rect.right() - indent, y + 6.0),
            egui::Align2::RIGHT_TOP,
            format!("{:02}", TABS.len()),
            egui::FontId::new(9.5, egui::FontFamily::Proportional),
            ctk::with_alpha(accent, 220),
        );
        y += 22.0;
        let nav_start = y;
        let nav_step = 52.0_f32;
        for (index, tab) in TABS.iter().enumerate() {
            let row = reserve(ui, &mut y, 46.0);
            let selected = index == self.tab;
            let hovered = ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|pos| row.contains(pos));
            if selected {
                let tone = if accent_nav { accent } else { accent_soft };
                ctk::paint_glow(&painter, row, 12.0, tone, 3, 26);
                ctk::paint_gradient(
                    &painter,
                    row,
                    12.0,
                    ctk::lighten(tone, 0.12),
                    ctk::darken(tone, 0.16),
                );
                painter.rect_stroke(
                    row,
                    12.0,
                    egui::Stroke::new(1.0, ctk::with_alpha(Color32::WHITE, 34)),
                    egui::StrokeKind::Middle,
                );
            } else if hovered {
                painter.rect_filled(row, 12.0, ctk::with_alpha(accent, 26));
                painter.rect_stroke(
                    row,
                    12.0,
                    egui::Stroke::new(1.0, ctk::with_alpha(accent, 70)),
                    egui::StrokeKind::Middle,
                );
            } else {
                painter.rect_filled(row, 12.0, ctk::with_alpha(surface, 105));
            }

            let icon_tile = egui::Rect::from_center_size(
                egui::pos2(row.min.x + 25.0, row.center().y),
                egui::vec2(30.0, 30.0),
            );
            if selected {
                painter.rect_filled(icon_tile, 9.0, ctk::with_alpha(Color32::WHITE, 42));
            }
            let icon_color = if selected {
                ctk::lighten(accent, 0.92)
            } else if hovered {
                text
            } else {
                muted
            };
            tab.icon.draw(
                &painter,
                egui::Rect::from_center_size(icon_tile.center(), egui::vec2(18.0, 18.0)),
                icon_color,
            );
            let label = if tab.key == "alt" {
                self.alt_label()
            } else {
                tab.label.to_string()
            };
            painter.text(
                egui::pos2(row.min.x + 50.0, row.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                egui::FontId::new(12.5, egui::FontFamily::Proportional),
                if selected || hovered { text } else { muted },
            );
            if selected {
                painter.text(
                    egui::pos2(row.max.x - 14.0, row.center().y),
                    egui::Align2::RIGHT_CENTER,
                    "›",
                    egui::FontId::new(18.0, egui::FontFamily::Proportional),
                    ctk::with_alpha(text, 200),
                );
            }
            let response = ui.interact(row, ui.scope_id().with(("nav_tab", index)), egui::Sense::click());
            if response.clicked() {
                self.tab = index;
                self.nav_changed = Instant::now();
            }
            y += 6.0;
        }

        // Animated active-row marker with a soft breathing halo.
        let speed: f32 = if reduce { 1.0 } else { 0.16 };
        self.nav_indicator_tab += (self.tab as f32 - self.nav_indicator_tab) * speed;
        let indicator = egui::Rect::from_min_size(
            egui::pos2(
                rect.left() + 3.0,
                nav_start + self.nav_indicator_tab * nav_step + 8.0,
            ),
            egui::vec2(3.0, 30.0),
        );
        let halo = (16.0 + 20.0 * ctk::pulse(ui, 2.0)) as u8;
        ctk::paint_glow(&painter, indicator, 2.0, accent, 3, halo);
        painter.rect_filled(
            indicator,
            1.5,
            if accent_nav { accent } else { muted },
        );

        // System status footer.
        let tone = accent;
        let status_color = if self.status.contains("Игра не найдена") {
            ctk::fill(&p, "DANGER", "#FF7A95")
        } else if self.status.contains("игра не найдена") || self.status.contains("Путь не найден") {
            ctk::fill(&p, "WARN", "#FFC94D")
        } else {
            ctk::fill(&p, "SUCCESS", "#34E0A8")
        };
        egui::Frame::new()
            .fill(Color32::TRANSPARENT)
            .corner_radius(16.0)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                let card = ui.max_rect().expand2(egui::vec2(14.0, 14.0));
                ctk::paint_gradient(
                    &painter,
                    card,
                    16.0,
                    ctk::lighten(surface_hi, 0.06),
                    ctk::darken(surface, 0.18),
                );
                painter.rect_stroke(
                    card,
                    16.0,
                    egui::Stroke::new(1.0, ctk::with_alpha(edge, 190)),
                    egui::StrokeKind::Middle,
                );
                ctk::paint_top_line(&painter, card, ctk::with_alpha(status_color, 140), 2.0, 16.0);
                ui.horizontal(|ui| {
                    ui.add_space(2.0);
                    let dot = ui.cursor().min + egui::vec2(5.0, 7.0);
                    let breath = ctk::pulse(ui, 3.0);
                    painter.circle_filled(dot, 5.0 + breath * 2.0, ctk::with_alpha(status_color, 55));
                    painter.circle_filled(dot, 3.5, status_color);
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("СТАТУС СИСТЕМЫ")
                            .color(faint)
                            .size(9.5)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.game_label())
                                .color(ctk::lighten(tone, 0.6))
                                .size(9.5)
                                .strong(),
                        );
                    });
                });
                ui.add_space(6.0);
                let status_text = self
                    .heavy_busy
                    .as_ref()
                    .map(|label| format!("Работаю · {label}"))
                    .unwrap_or_else(|| self.status.clone());
                ui.label(RichText::new(status_text).color(status_color).size(11.0));
                if Self::pref_bool(&self.prefs, "status_clock") {
                    ui.label(RichText::new(clock_text()).color(faint).size(9.0));
                }
                let easter = match self.easter_choice {
                    Some(0) => Some(egui::include_image!("../../assets/easter_4343_thumb.png")),
                    Some(1) => Some(egui::include_image!("../../assets/easter_4308_thumb.png")),
                    _ => None,
                };
                if let Some(icon) = easter {
                    let icon_rect = egui::Rect::from_min_size(
                        card.max - egui::vec2(32.0, 30.0),
                        egui::vec2(18.0, 18.0),
                    );
                    let _ = ui.put(
                        icon_rect,
                        egui::Image::new(icon).fit_to_exact_size(egui::vec2(18.0, 18.0)),
                    );
                }
            });
        ui.add_space(8.0);
        ui.label(
            RichText::new("by sa11ary&sofltx")
                .color(ctk::with_alpha(faint, 110))
                .size(8.0),
        );
    }


    fn ui_header(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        let painter = ui.painter().clone();
        let accent = ctk::accent(&p);
        let surface = ctk::surface(&p);
        let surface_hi = ctk::surface_hi(&p);
        let edge = ctk::border(&p);
        let text = ctk::text_color(&p, false);
        let muted = ctk::text_color(&p, true);
        let faint = ctk::faint(&p);
        // The accent follows the active theme, not a fixed per-game cyan.
        let tone = accent;
        let full = ui.available_rect_before_wrap();
        // Glass command deck behind the page title.
        let deck = egui::Rect::from_min_max(
            full.min + egui::vec2(14.0, 12.0),
            egui::pos2(full.max.x - 14.0, full.min.y + 108.0),
        );
        ctk::paint_gradient(
            &painter,
            deck,
            16.0,
            ctk::with_alpha(surface_hi, 152),
            ctk::with_alpha(surface, 76),
        );
        painter.rect_stroke(
            deck,
            16.0,
            egui::Stroke::new(1.0, ctk::with_alpha(edge, 150)),
            egui::StrokeKind::Middle,
        );

        painter.line_segment(
            [
                egui::pos2(full.min.x, full.min.y + 132.0),
                egui::pos2(full.max.x, full.min.y + 132.0),
            ],
            egui::Stroke::new(1.0, ctk::with_alpha(edge, 110)),
        );

        let title = if TABS[self.tab].key == "alt" {
            self.alt_label()
        } else {
            TABS[self.tab].title.to_string()
        };
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            let bar = ui.cursor().min + egui::vec2(0.0, 3.0);
            painter.rect_filled(
                egui::Rect::from_min_size(bar, egui::vec2(4.0, 42.0)),
                2.0,
                tone,
            );
            ui.add_space(16.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("РАБОЧЕЕ ПРОСТРАНСТВО")
                            .color(faint)
                            .size(9.0)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!("· {:02}", self.tab + 1))
                            .color(ctk::with_alpha(tone, 220))
                            .size(9.0)
                            .strong(),
                    );
                    ui.add_space(8.0);
                    ctk::badge(
                        ui,
                        &p,
                        &self.game_label(),
                        "accent",
                    );
                });
                ui.add_space(3.0);
                ui.label(
                    RichText::new(&title)
                        .font(ctk::bold_font(28.0))
                        .color(text)
                        .size(28.0)
                        .strong(),
                );
                if Self::pref_bool(&self.prefs, "show_tips") {
                    ui.add_space(2.0);
                    ui.label(RichText::new(TABS[self.tab].subtitle).color(muted).size(12.0));
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Keep the button inside the header deck instead of flush with
                // the window edge.
                ui.add_space(14.0);
                if ctk::button(ui, &p, "Play", true, 78.0) {
                    self.launch_game();
                }
            });
        });
        ui.add_space(12.0);
        let line_rect = ui.available_rect_before_wrap();
        let t = (self.nav_changed.elapsed().as_secs_f32() / 0.30).clamp(0.0, 1.0);
        let reduce = Self::pref_bool(&self.prefs, "reduce_motion");
        let eased = if !self.animations_enabled || reduce {
            1.0
        } else {
            ease_out_cubic(t)
        };
        ctk::set_page_reveal(ui, eased);
        // A quiet full-width rule reads as a divider; the animated highlight
        // riding on top of it provides the motion without looking like a stray
        // progress bar that stops in the middle of the header.
        let rule = egui::Rect::from_min_size(line_rect.min, egui::vec2(line_rect.width(), 1.0));
        painter.rect_filled(rule, 0.5, ctk::with_alpha(tone, 46));
        // The reveal line sweeps the entire header, not just a short segment.
        let width = (line_rect.width() * eased).max(0.0);
        let line = egui::Rect::from_min_size(line_rect.min, egui::vec2(width, 2.0));
        ctk::paint_glow(&painter, line, 1.0, tone, 3, 18);
        painter.rect_filled(line, 1.0, ctk::with_alpha(tone, 190));
        ui.add_space(10.0);
    }

    // ─── UI: individual pages ────────────────────────────────────────────────

    fn tab_mods(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        self.ui_overview_strip(ui, &p);
        ctk::section(ui, &p, "", |ui| {
            ui.horizontal(|ui| {
                ctk::label(ui, &p, "Профиль", 10.0, true);
                let profiles: Vec<String> = self
                    .profiles
                    .iter()
                    .map(|(id, name)| format!("{name} · {id}"))
                    .collect();
                let selected_label = profiles
                    .iter()
                    .find(|label| label.ends_with(&format!(" · {}", self.selected_profile)))
                    .cloned()
                    .unwrap_or_else(|| self.selected_profile.clone());
                let mut selected = self.selected_profile.clone();
                egui::ComboBox::from_id_salt("mod_profile")
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        for (id, name) in &self.profiles {
                            if ui
                                .selectable_label(selected == *id, format!("{name} · {id}"))
                                .clicked()
                            {
                                selected = id.clone();
                            }
                        }
                    });
                if selected != self.selected_profile {
                    self.selected_profile = selected;
                    self.refresh_mods();
                }
                if ctk::button(ui, &p, "↻  Обновить", false, 104.0) {
                    self.refresh_mods();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ctk::button(ui, &p, "✓  Сохранить", false, 110.0) {
                        self.save_mod_order();
                    }
                    if ctk::button(ui, &p, "✦  Расставить", false, 110.0) {
                        self.auto_sort_mods();
                    }
                    if ctk::button(ui, &p, "▤  Из профиля", false, 110.0) {
                        self.import_profile_order();
                    }
                    if ctk::button(ui, &p, "▧  По фото", false, 100.0) {
                        self.import_photo_order();
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let active = self.mods.iter().filter(|row| row.active).count();
                let conflicts = self.mods.iter().filter(|row| row.has_conflict).count();
                let query = self.mod_search_committed.trim().to_lowercase();
                let active_only = Self::pref_bool(&self.prefs, "mod_active_only");
                let conflicts_only = Self::pref_bool(&self.prefs, "mod_conflicts_only");
                let shown_count = self
                    .mods
                    .iter()
                    .filter(|row| mod_matches(row, &query, active_only, conflicts_only))
                    .count();
                let mut meta = format!("{active} активных");
                if conflicts > 0 {
                    meta.push_str(&format!("   ·   {conflicts} конфликтов"));
                }
                if !query.is_empty() {
                    meta.push_str(&format!(
                        "   ·   найдено {shown_count} из {}",
                        self.mods.len()
                    ));
                }
                if !self.profile_error.is_empty() {
                    let fragment: String = self.profile_error.chars().take(70).collect();
                    meta.push_str(&format!("   ·   {fragment}"));
                }
                ctk::label(ui, &p, meta, 11.0, true);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ctk::entry(ui, &p, &mut self.mod_search, "Поиск модов...", 210.0);
                    let view_label = if self.mod_grid { "▤  Список" } else { "▦  Плитки" };
                    if ctk::button(ui, &p, view_label, false, 104.0) {
                        self.mod_grid = !self.mod_grid;
                    }
                    if self.mod_search != self.mod_search_committed {
                        self.mod_search_at = Instant::now();
                    }
                    if ctk::button(ui, &p, "↶  Откатить", false, 100.0) {
                        self.rollback_mod_order();
                    }
                    let history_label = if self.order_history_entries.is_empty() {
                        "Нет снимков".to_string()
                    } else {
                        self.selected_order_history.clone()
                    };
                    egui::ComboBox::from_id_salt("mod_history")
                        .selected_text(history_label)
                        .show_ui(ui, |ui| {
                            for (label, _) in &self.order_history_entries {
                                if ui
                                    .selectable_label(
                                        label == &self.selected_order_history,
                                        label.clone(),
                                    )
                                    .clicked()
                                {
                                    self.selected_order_history = label.clone();
                                }
                            }
                        });
                });
            });
            ui.add_space(8.0);
        });

        ctk::section(ui, &p, "", |ui| {
            if !self.profile_error.is_empty() {
                ui.label(
                    RichText::new(format!("⚠  {}", self.profile_error))
                        .color(ctk::fill(&p, "WARN", "#F5B942"))
                        .size(11.0),
                );
                ui.add_space(6.0);
            }
            let query = self.mod_search_committed.trim().to_lowercase();
            let active_only = Self::pref_bool(&self.prefs, "mod_active_only");
            let conflicts_only = Self::pref_bool(&self.prefs, "mod_conflicts_only");
            let sort = self.pref_str("mod_sort");
            let mut shown: Vec<(usize, ModRow)> = self
                .mods
                .iter()
                .enumerate()
                .filter(|(_, row)| mod_matches(row, &query, active_only, conflicts_only))
                .map(|(index, row)| (index, row.clone()))
                .collect();
            shown.sort_by(|a, b| match sort.as_str() {
                "name" => a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()),
                "category" => {
                    a.1.category
                        .parse::<i32>()
                        .unwrap_or(80)
                        .cmp(&b.1.category.parse::<i32>().unwrap_or(80))
                        .then(a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
                }
                // Python leaves "priority" in profile order; `sort_by` is stable.
                _ => std::cmp::Ordering::Equal,
            });
            if shown.is_empty() {
                let text = if self.mod_search_committed.trim().is_empty() {
                    "Моды не найдены. Проверьте папку mod и Steam Workshop."
                } else {
                    "Совпадений нет"
                };
                ctk::label(ui, &p, text, 12.0, true);
                return;
            }
            if self.mod_grid {
                for chunk in shown.chunks(3) {
                    ui.columns(3, |columns| {
                        for (col, (global_index, row)) in columns.iter_mut().zip(chunk.iter()) {
                            let details = mod_details_text(row);
                            let title = format!("Мод: {}", row.version);
                            egui::Frame::new()
                                .fill(ctk::darken(ctk::surface(&p), 0.04))
                                .stroke(egui::Stroke::new(1.0, ctk::with_alpha(ctk::border(&p), 190)))
                                .corner_radius(14.0)
                                .inner_margin(egui::Margin::same(12))
                                .show(col, |ui| {
                                    ui.vertical_centered(|ui| {
                                        let image_size =
                                            (ui.available_width() - 8.0).clamp(120.0, 240.0);
                                        mod_thumbnail(ui, &p, row, image_size);
                                        ui.add_space(6.0);
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(&row.name)
                                                        .color(ctk::text_color(&p, false))
                                                        .size(13.0)
                                                        .strong(),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            self.report_title = title.clone();
                                            self.report_modal = Some(details.clone());
                                        }
                                        ui.label(
                                            RichText::new(format!(
                                                "{}  ·  {}",
                                                row.category, row.version
                                            ))
                                            .color(ctk::text_color(&p, true))
                                            .size(10.0),
                                        );
                                    });
                                    ui.add_space(10.0);
                                    ui.horizontal_centered(|ui| {
                                        if ctk::button(ui, &p, "↑", false, 26.0) {
                                            self.move_mod(*global_index, -1);
                                        }
                                        if ctk::button_enabled(ui, &p, "○", false, 26.0, row.active) {
                                            self.toggle_mod_active(*global_index);
                                        }
                                        if ctk::button_enabled(ui, &p, "✓", false, 26.0, !row.active) {
                                            self.toggle_mod_active(*global_index);
                                        }
                                        if ctk::button(ui, &p, "✕", false, 26.0) {
                                            self.pending_mod_delete = Some(*global_index);
                                        }
                                        if ctk::button(ui, &p, "↓", false, 26.0) {
                                            self.move_mod(*global_index, 1);
                                        }
                                    });
                                });
                        }
                    });
                    ui.add_space(12.0);
                }
                return;
            }
            for (global_index, row) in shown {
                let details = mod_details_text(&row);
                let title = format!("Мод: {}", row.version);
                ui.horizontal(|ui| {
                    let index = if row.active {
                        format!("{:02}", row.index)
                    } else {
                        "—".to_string()
                    };
                    ctk::label(ui, &p, index, 12.0, true);
                    mod_thumbnail(ui, &p, &row, 26.0);
                    ui.add_space(4.0);
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!(" {} ", row.category))
                                    .color(ctk::color(&row.category_color))
                                    .size(10.0)
                                    .strong(),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        self.report_title = title.clone();
                        self.report_modal = Some(details.clone());
                    }
                    if Self::pref_bool(&self.prefs, "mod_show_version") {
                        let color = if row.version_tip.contains("совпадает") {
                            ctk::fill(&p, "SUCCESS", "#2DD4A0")
                        } else if row.version_tip.contains("старый")
                            || row.version_tip.contains("новее")
                        {
                            ctk::fill(&p, "WARN", "#F5B942")
                        } else {
                            ctk::fill(&p, "FAINT", "#5C5C69")
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(&row.version).color(color).size(10.0),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.report_title = title.clone();
                            self.report_modal = Some(details.clone());
                        }
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!(
                                    "{}{}{}{}",
                                    row.name,
                                    if row.is_workshop {
                                        "  ·  Workshop"
                                    } else {
                                        ""
                                    },
                                    if !row.active {
                                        "  ·  не активен"
                                    } else {
                                        ""
                                    },
                                    if row.rule_note.is_empty() {
                                        String::new()
                                    } else {
                                        format!("\n{}", row.rule_note)
                                    }
                                ))
                                .size(13.0),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        self.report_title = title.clone();
                        self.report_modal = Some(details.clone());
                    }
                    if row.has_conflict {
                        ui.label(RichText::new("●").color(ctk::fill(&p, "DANGER", "#FB7185")));
                        if ctk::button(ui, &p, "!", false, 24.0) {
                            self.report_title = title.clone();
                            self.report_modal = Some(details.clone());
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ctk::button_enabled(ui, &p, "○", false, 26.0, row.active) {
                            self.toggle_mod_active(global_index);
                        }
                        if ctk::button_enabled(ui, &p, "✓", false, 26.0, !row.active) {
                            self.toggle_mod_active(global_index);
                        }
                        if ctk::button(ui, &p, "✕", false, 28.0) {
                            self.pending_mod_delete = Some(global_index);
                        }
                        if ctk::button(ui, &p, "↓", false, 28.0) {
                            self.move_mod(global_index, 1);
                        }
                        if ctk::button(ui, &p, "↑", false, 28.0) {
                            self.move_mod(global_index, -1);
                        }
                    });
                });
            }
        });
    }

    fn tab_repair(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ui.columns(2, |columns| {
            ctk::section(&mut columns[0], &p, "", |ui| {
                ctk::label(ui, &p, "ИСТОЧНИК", 9.0, true);
                let mut profile = self.selected_profile.clone();
                egui::ComboBox::from_id_salt("repair_profile")
                    .selected_text(profile.clone())
                    .show_ui(ui, |ui| {
                        for (id, name) in &self.profiles {
                            if ui
                                .selectable_label(profile == *id, format!("{name} · {id}"))
                                .clicked()
                            {
                                profile = id.clone();
                            }
                        }
                    });
                if profile != self.selected_profile {
                    self.selected_profile = profile;
                    self.refresh_mods();
                    self.refresh_saves();
                }
                let mut save = self.selected_save.clone();
                egui::ComboBox::from_id_salt("repair_save")
                    .selected_text(if save.is_empty() {
                        "—".into()
                    } else {
                        save.clone()
                    })
                    .show_ui(ui, |ui| {
                        for path in &self.saves {
                            if ui.selectable_label(save == *path, path).clicked() {
                                save = path.clone();
                            }
                        }
                    });
                if save != self.selected_save {
                    self.selected_save = save.clone();
                    self.save_path = save;
                    self.load_save();
                }
                ctk::label(
                    ui,
                    &p,
                    if self.save_path.is_empty() {
                        "—"
                    } else {
                        &self.save_path
                    },
                    11.0,
                    true,
                );
                if ctk::button(ui, &p, "↻  Перечитать сохранение", false, 200.0)
                {
                    self.load_save();
                }
                ui.add_space(10.0);
                ctk::section(ui, &p, "НЕДАВНИЕ", |ui| {
                    let mut recent = self.save_path.clone();
                    egui::ComboBox::from_id_salt("recent_saves")
                        .selected_text(recent.clone())
                        .show_ui(ui, |ui| {
                            for path in &self.recent_saves {
                                if ui.selectable_label(recent == *path, path).clicked() {
                                    recent = path.clone();
                                }
                            }
                        });
                    if recent != self.save_path {
                        self.save_path = recent;
                        self.load_save();
                    }
                });
                ui.add_space(10.0);
                ctk::section(ui, &p, "КАК ПОЛЬЗОВАТЬСЯ", |ui| {
                    for (n, text) in [
                        ("01", "Быстрое сохранение в игре"),
                        ("02", "Выберите машину в списке"),
                        ("03", "Нажмите «Починить выбранную»"),
                        ("04", "Быстрая загрузка в игре"),
                    ] {
                        ui.horizontal(|ui| {
                            ctk::label(ui, &p, n, 10.0, true);
                            ctk::label(ui, &p, text, 11.0, false);
                        });
                    }
                });
                ui.add_space(10.0);
                ctk::section(ui, &p, "МАШИНЫ В СОХРАНЕНИИ", |ui| {
                    if self.vehicles.is_empty() {
                        ctk::label(ui, &p, "Нет машин", 12.0, true);
                    }
                    let vehicles = self.vehicles.clone();
                    for vehicle in vehicles {
                        let selected =
                            self.selected_vehicle.as_deref() == Some(vehicle.uid.as_str());
                        let glyph = match vehicle.kind {
                            VehicleKind::Trailer => "▤",
                            _ => "▣",
                        };
                        let text = format!(
                            "{}   {}   {}%",
                            glyph,
                            vehicle.short_label,
                            vehicle.condition.round() as i64
                        );
                        if ctk::button(ui, &p, &text, selected, 260.0) {
                            self.selected_vehicle = Some(vehicle.uid.clone());
                        }
                    }
                });
            });

            ctk::section(&mut columns[1], &p, "", |ui| {
                let value = self
                    .vehicles
                    .iter()
                    .find(|v| Some(v.uid.as_str()) == self.selected_vehicle.as_deref())
                    .map(|v| v.condition)
                    .unwrap_or(0.0);
                let tone = if value > 80.0 {
                    "SUCCESS"
                } else if value > 50.0 {
                    "WARN"
                } else {
                    "DANGER"
                };
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("СОСТОЯНИЕ")
                            .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                            .size(9.0),
                    );
                    ui.label(
                        egui::RichText::new(if value > 0.0 {
                            format!("{}%", value.round() as i64)
                        } else {
                            "—".to_string()
                        })
                        .color(ctk::fill(&p, tone, "#2DD4A0"))
                        .size(24.0)
                        .strong(),
                    );
                });
                ui.add_space(8.0);
                ctk::label(ui, &p, "ВЫБРАННАЯ МАШИНА", 9.0, true);
                let model = self
                    .vehicles
                    .iter()
                    .find(|v| Some(v.uid.as_str()) == self.selected_vehicle.as_deref())
                    .map(|v| v.short_label.clone())
                    .unwrap_or_else(|| "—".into());
                ui.label(
                    egui::RichText::new(model)
                        .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                        .size(18.0)
                        .strong(),
                );
                let selected = self
                    .vehicles
                    .iter()
                    .find(|v| Some(v.uid.as_str()) == self.selected_vehicle.as_deref());
                let fuel = selected
                    .map(|v| format!("{}%", (v.fuel * 100.0) as i64))
                    .unwrap_or_else(|| "—".into());
                ctk::label(ui, &p, format!("Топливо: {fuel}"), 11.0, true);
                if let Some(vehicle) = selected {
                    if vehicle.odometer > 0.0 {
                        ctk::label(
                            ui,
                            &p,
                            format!("Пробег: {:.0} км", vehicle.odometer),
                            10.0,
                            true,
                        );
                    }
                }
                ui.add_space(8.0);
                ctk::label(ui, &p, "УЗЛЫ", 9.0, true);
                for (name, idx) in [
                    ("Шасси", 1),
                    ("Двигатель", 0),
                    ("Трансмиссия", 2),
                    ("Кабина", 3),
                    ("Колёса", 4),
                ] {
                    let wear = self
                        .vehicles
                        .iter()
                        .find(|v| Some(v.uid.as_str()) == self.selected_vehicle.as_deref())
                        .map(|v| v.wear[idx])
                        .unwrap_or(1.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(name)
                                .color(ctk::fill(&p, "MUTED", "#8A8A99"))
                                .size(11.0),
                        );
                        let pct = ((1.0 - wear) * 100.0).round() as i64;
                        let value = (1.0 - wear).clamp(0.0, 1.0);
                        let color = if pct > 80 {
                            ctk::fill(&p, "SUCCESS", "#2DD4A0")
                        } else if pct > 50 {
                            ctk::fill(&p, "WARN", "#F5B942")
                        } else {
                            ctk::fill(&p, "DANGER", "#FB7185")
                        };
                        ui.add(
                            egui::ProgressBar::new(value)
                                .fill(color)
                                .desired_width(180.0)
                                .text(format!("{pct}%")),
                        );
                    });
                }
                ui.add_space(12.0);
                let btn = egui::Button::new(
                    egui::RichText::new("ПОЧИНИТЬ ВЫБРАННУЮ")
                        .color(ctk::fill(&p, "BG", "#0B0B0F"))
                        .size(13.0)
                        .strong(),
                )
                .fill(ctk::fill(&p, "SUCCESS", "#2DD4A0"))
                .corner_radius(10.0)
                .min_size(egui::vec2(320.0, 48.0));
                if ui.add(btn).clicked() {
                    self.edit_selected("repair");
                }
                ui.horizontal(|ui| {
                    if ctk::button(ui, &p, "ЗАПРАВИТЬ", false, 150.0) {
                        self.edit_selected("refuel");
                    }
                    if ctk::button(ui, &p, "ПОЧИНИТЬ ВСЁ", false, 150.0) {
                        self.apply_feature(feature_key("repair_all"));
                    }
                });
            });
        });
    }

    fn tab_trailers(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "", |ui| {
            ui.horizontal(|ui| {
                ctk::label(ui, &p, "Прицепы из текущего сохранения", 11.0, true);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ctk::button(ui, &p, "↻  Обновить", false, 100.0) {
                        self.reload_save_data();
                    }
                });
            });
        });
        ctk::section(ui, &p, "", |ui| {
            let trailers: Vec<Vehicle> = self
                .vehicles
                .iter()
                .filter(|v| v.kind == VehicleKind::Trailer)
                .cloned()
                .collect();
            if trailers.is_empty() {
                ctk::label(
                    ui,
                    &p,
                    "Прицепов не найдено. Загрузите сохранение в разделе «Ремонт».",
                    12.0,
                    true,
                );
            }
            for trailer in trailers {
                ui.horizontal(|ui| {
                    ctk::label(ui, &p, "▤", 18.0, false);
                    ctk::label(ui, &p, &trailer.short_label, 12.0, false);
                    ui.add(
                        egui::ProgressBar::new(trailer.condition / 100.0)
                            .desired_width(180.0)
                            .text(format!("{}%", trailer.condition.round() as i64)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ctk::button(ui, &p, "Починить", false, 90.0) {
                            self.selected_vehicle = Some(trailer.uid.clone());
                            self.edit_selected("repair");
                        }
                        if ctk::button(ui, &p, "Выбрать", false, 90.0) {
                            self.selected_vehicle = Some(trailer.uid.clone());
                            self.tab = 1;
                        }
                    });
                });
            }
        });
    }

    fn tab_plugins(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        let hidden = self.hidden_plugins.clone();
        let sort = self.pref_str("plugin_sort");
        let enabled_first = Self::pref_bool(&self.prefs, "plugin_enabled_first");
        let show_size = Self::pref_bool(&self.prefs, "plugin_show_size");
        let compact = Self::pref_bool(&self.prefs, "compact_cards");

        ctk::section(ui, &p, "", |ui| {
            let path_text = if self.plugin_dir.is_empty() {
                "Папка плагинов не найдена".into()
            } else {
                format!("Папка: {}", self.plugin_dir)
            };
            ctk::label(ui, &p, path_text, 11.0, true);
            ui.horizontal(|ui| {
                if ctk::button(ui, &p, "↻  Обновить", false, 100.0) {
                    self.refresh_plugins();
                }
                if ctk::button(ui, &p, "📁  Папка плагинов", false, 150.0) {
                    self.open_plugins_folder();
                }
                ctk::checkbox(ui, &p, &mut self.show_hidden_plugins, "Показывать скрытые");
            });
            let enabled = self.plugins.iter().filter(|plugin| plugin.enabled).count();
            let mut meta = format!("{} плагинов · {} включено", self.plugins.len(), enabled);
            if !hidden.is_empty() {
                meta.push_str(&format!(" · {} скрыто", hidden.len()));
            }
            if !self.plugin_last_error.is_empty() {
                let error: String = self.plugin_last_error.chars().take(80).collect();
                meta.push_str(&format!(" · {error}"));
            }
            ctk::label(ui, &p, meta, 11.0, true);
        });

        let mut visible: Vec<usize> = (0..self.plugins.len())
            .filter(|index| {
                let plugin = &self.plugins[*index];
                self.show_hidden_plugins || !hidden.contains(&plugin.name)
            })
            .collect();
        if enabled_first {
            visible.sort_by(|left, right| {
                let a = &self.plugins[*left];
                let b = &self.plugins[*right];
                (!a.enabled)
                    .cmp(&!b.enabled)
                    .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        } else if sort == "name" {
            visible.sort_by(|left, right| {
                self.plugins[*left]
                    .name
                    .to_lowercase()
                    .cmp(&self.plugins[*right].name.to_lowercase())
            });
        }

        let text_color = ctk::fill(&p, "TEXT", "#F4F4F7");
        let muted = ctk::fill(&p, "MUTED", "#9A9AA6");
        let success = ctk::fill(&p, "SUCCESS", "#34D399");
        let faint = ctk::fill(&p, "FAINT", "#5C5C69");
        let warn = ctk::fill(&p, "WARN", "#F5B942");
        let surface_hi = ctk::fill(&p, "SURFACE_HI", "#1B1B22");

        ctk::section(ui, &p, "", |ui| {
            if visible.is_empty() {
                let message = if self.plugins.is_empty() {
                    "Плагинов не найдено. Запустите игру один раз, чтобы появилась папка plugins."
                } else {
                    "Плагинов нет. Положите DLL в папку выше и перезапустите игру."
                };
                ctk::label(ui, &p, message, 12.0, true);
            }
            for index in visible {
                let (name, enabled, size, is_hidden, status, file_name) = {
                    let plugin = &self.plugins[index];
                    let file_name = plugin
                        .path
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (
                        plugin.name.clone(),
                        plugin.enabled,
                        plugin.size,
                        hidden.contains(&plugin.name),
                        if plugin.enabled {
                            "включён"
                        } else {
                            "выключен"
                        },
                        file_name,
                    )
                };
                ui.horizontal(|ui| {
                    ui.set_min_height(if compact { 56.0 } else { 74.0 });
                    ui.label(
                        egui::RichText::new("⧉")
                            .color(if enabled { success } else { faint })
                            .size(18.0),
                    );
                    let shown = format!("{}{}", name, if is_hidden { "  • скрыт" } else { "" });
                    ui.label(
                        egui::RichText::new(shown)
                            .color(text_color)
                            .size(12.0)
                            .strong(),
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width().max(120.0), 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            let mut details = status.to_string();
                            if show_size {
                                details.push_str(&format!(
                                    " · {:.1} МБ",
                                    size as f64 / 1024.0 / 1024.0
                                ));
                            }
                            details.push_str(&format!(" · {file_name}"));
                            ui.label(egui::RichText::new(details).color(muted).size(10.0));
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ctk::sized_button(
                            ui,
                            if is_hidden {
                                "ПОКАЗАТЬ"
                            } else {
                                "СКРЫТЬ"
                            },
                            surface_hi,
                            text_color,
                            92.0,
                            30.0,
                            10.0,
                            false,
                        ) {
                            self.toggle_hidden_plugin(index);
                        }
                        if ctk::sized_button(
                            ui,
                            if enabled {
                                "ВЫКЛЮЧИТЬ"
                            } else {
                                "ВКЛЮЧИТЬ"
                            },
                            if enabled { warn } else { success },
                            ctk::fill(&p, "BG", "#0B0B0F"),
                            104.0,
                            30.0,
                            10.0,
                            true,
                        ) {
                            self.toggle_plugin(index);
                        }
                    });
                });
            }
        });
    }

    fn tab_tuner(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "РЕКОМЕНДАЦИИ", |ui| {
            ctk::label(ui, &p, "Закройте игру перед правками. Программа делает бэкап (game.sii.bak / profile.sii.bak / config.cfg.bak). Сначала загрузите сохранение и профиль в разделе «Ремонт».", 11.0, true);
        });
        ctk::section(
            ui,
            &p,
            "ДЕНЬГИ · УРОВЕНЬ · НАВЫКИ",
            |ui| {
                ui.horizontal(|ui| {
                    ctk::label(ui, &p, "Деньги", 11.0, true);
                    let format = self.pref_str("money_format");
                    let response =
                        ctk::entry_bold(ui, &p, &mut self.entry_money, "1 000 000", 260.0);
                    if response.changed() || response.lost_focus() {
                        self.entry_money = Self::normalize_money_entry(&self.entry_money, &format);
                    }
                    let btn = egui::Button::new(
                        egui::RichText::new("Выставить деньги")
                            .color(ctk::fill(&p, "BG", "#0B0B0F"))
                            .size(11.0)
                            .strong(),
                    )
                    .fill(ctk::fill(&p, "SUCCESS", "#2DD4A0"))
                    .corner_radius(10.0)
                    .min_size(egui::vec2(150.0, 42.0));
                    if ui.add(btn).clicked() {
                        self.apply_money();
                    }
                });
                ui.horizontal(|ui| {
                    ctk::label(ui, &p, "Уровень / опыт", 11.0, true);
                    let response = ctk::entry_bold(ui, &p, &mut self.entry_level, "100", 260.0);
                    if response.changed() || response.lost_focus() {
                        self.entry_level = normalize_int_entry(&self.entry_level);
                    }
                    if ctk::button(ui, &p, "Выставить уровень", true, 150.0) {
                        self.apply_level();
                    }
                });
                if Self::pref_bool(&self.prefs, "money_quick") {
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        for (label, mode, amount) in [
                            ("+1кк", "add", 1_000_000i64),
                            ("+5кк", "add", 5_000_000),
                            ("+10кк", "add", 10_000_000),
                            ("1кк", "set", 1_000_000),
                        ] {
                            if ctk::button(ui, &p, label, false, 72.0) {
                                self.money_preset(mode, amount);
                            }
                        }
                        if ctk::button(ui, &p, "Очистить", false, 90.0) {
                            self.money_preset("clear", 0);
                        }
                    });
                }
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if ctk::button(ui, &p, "Прокачать все навыки", false, 150.0) {
                        self.t_skills("truck");
                    }
                    if ctk::button(ui, &p, "Все водители: максимум", false, 170.0)
                    {
                        self.t_drivers_max();
                    }
                    if ctk::button(ui, &p, "Уровень 100", false, 110.0) {
                        self.t_max_level();
                    }
                    if ctk::button(ui, &p, "ADR 7", false, 80.0) {
                        self.t_one_skill("adr", 7);
                    }
                });
                self.ui_skills_table(ui, "truck");
                if Self::pref_bool(&self.prefs, "skill_presets") {
                    ui.add_space(10.0);
                    ctk::label(ui, &p, "ПРЕСЕТЫ ПЕРСОНАЖА", 9.0, true);
                    ui.horizontal_wrapped(|ui| {
                        for name in ["Новичок", "Дальнобойщик", "ADR 7", "Максимум"]
                        {
                            if ctk::button(ui, &p, name, false, 110.0) {
                                self.apply_character_preset(name);
                            }
                        }
                    });
                }
            },
        );
        ctk::section(ui, &p, "ОТКРЫТИЯ", |ui| {
            let gap = 8.0;
            let button_width = ((ui.available_width() - gap * 5.0) / 6.0).max(130.0);
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Все города", false, button_width) {
                    self.t_cities();
                }
                if ctk::button(ui, &p, "Карта 100%", false, button_width) {
                    self.t_map100();
                }
                if ctk::button(ui, &p, "Автосалоны", false, button_width) {
                    self.t_dealers();
                }
                if ctk::button(ui, &p, "Кадровые агентства", false, button_width) {
                    self.t_recruits();
                }
                if ctk::button(ui, &p, "Открыть все гаражи", false, button_width) {
                    self.t_garages();
                }
                if ctk::button(ui, &p, "Улучшить все гаражи", false, button_width) {
                    self.t_garages_upgrade();
                }
            });
            if self.save_text.is_empty() {
                ctk::label(
                    ui,
                    &p,
                    "Сохранение ещё не загружено — дождитесь строки «Сохранение: …» в статусе",
                    10.0,
                    true,
                );
            }
            if ctk::button(ui, &p, "Карта: детали", false, ui.available_width()) {
                self.show_map_details();
            }
            ctk::label(ui, &p, &self.map_details, 9.0, true);
        });
        ctk::section(ui, &p, "АВТОПАРК", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Починить всё + детали", false, 160.0) {
                    self.apply_feature(feature_key("repair_all"));
                }
                if ctk::button(ui, &p, "Заправить всё", false, 120.0) {
                    self.apply_feature(feature_key("refuel_all"));
                }
                if ctk::button(ui, &p, "Пробег 0 км", false, 110.0) {
                    self.apply_feature(feature_key("odometers_all"));
                }
            });
        });
        ctk::section(ui, &p, "КОНФИГ ИГРЫ", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Язык EN", false, 100.0) {
                    self.apply_feature(feature_key("language_en"));
                }
                if ctk::button(ui, &p, "Язык RU", false, 100.0) {
                    self.apply_feature(feature_key("language_ru"));
                }
            });
            ctk::label(ui, &p, "Режим разработчика и консоль включаются в конфиге (g_developer, g_console); свободная камера — команда `camera` в консоли (~) при g_developer=1. Графику, FPS, трафик и буфер страниц настраивайте в разделе «Графика».", 10.0, true);
        });
        ctk::section(ui, &p, "ОБСЛУЖИВАНИЕ И ПЛАГИНЫ", |ui| {
            ui.horizontal_wrapped(|ui| {
                for label in [
                    "Проверить целостность",
                    "Очистить кэш",
                    "Очистить логи",
                    "Смена версии",
                    "Маршруты Ctrl+F1",
                    "Профили",
                    "Копировать диагностику",
                ] {
                    if ctk::button(ui, &p, label, false, 140.0) {
                        if label == "Копировать диагностику" {
                            self.copy_diagnostics(ui.ctx());
                        } else {
                            self.service_action(label);
                        }
                    }
                }
            });
        });
    }

    fn tab_alt(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "ВАЖНО", |ui| {
            ctk::label(ui, &p, "Закройте игру перед правкой. Все изменения идут в то сохранение, которое выбрано в разделе «Ремонт»; бэкап создаётся автоматически. Нажмите нужную цифру навыка — уровень только повышается.", 11.0, true);
        });
        ctk::section(ui, &p, "РЕЖИМ КАРЬЕРЫ", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Грузовик", false, 120.0) {
                    self.t_vehicle_mode("truck");
                }
                if ctk::button(ui, &p, &self.alt_label(), false, 120.0) {
                    self.t_vehicle_mode("alt");
                }
            });
            ctk::label(ui, &p, self.mode_hint(), 10.0, true);
        });
        ctk::section(ui, &p, "ТРАНСПОРТ", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Починить транспорт", false, 160.0) {
                    self.edit_selected("repair");
                }
                if ctk::button(ui, &p, "Заправить транспорт", false, 160.0) {
                    self.edit_selected("refuel");
                }
                if ctk::button(ui, &p, "Пробег 0 км", false, 110.0) {
                    self.edit_selected("odometer");
                }
            });
        });
        ctk::section(ui, &p, "НАВЫКИ ВОДИТЕЛЯ", |ui| {
            let mode = self.alt_mode();
            self.ui_skills_table(ui, mode);
            if ctk::button_enabled(ui, &p, "Прокачать все навыки", false, 180.0, mode != "car") {
                self.t_skills(mode);
            }
        });
    }

    fn mode_hint(&self) -> String {
        let buses = self
            .vehicles
            .iter()
            .filter(|v| v.kind == VehicleKind::Bus)
            .count();
        let cars = self
            .vehicles
            .iter()
            .filter(|v| v.kind == VehicleKind::Car)
            .count();
        format!("Сейчас: {} · легковых: {cars} · автобусов: {buses}. Закройте игру перед правкой; нужен транспорт нужного типа.", self.alt_label())
    }

    fn tab_buyshop(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::label(ui, &p, &self.buyshop_owned, 11.0, true);
        ctk::label(ui, &p, &self.buyshop_result, 11.0, true);
        ctk::section(ui, &p, "ФУРЫ ПО МОДЕЛЯМ", |ui| {
            ui.label(
                egui::RichText::new("ФУРЫ ПО МОДЕЛЯМ")
                    .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                    .size(13.0)
                    .strong(),
            );
            ctk::label(ui, &p, "Зелёная кнопка покупает одну выбранную модель в полной комплектации. Купленные модели помечены и не дублируются.", 11.0, true);
            ui.add_space(10.0);
            if !self.catalog_requested {
                self.load_catalog();
            } else if ctk::button(ui, &p, "↻  Прочитать каталог", false, 170.0) {
                self.load_catalog();
            }
            ctk::label(ui, &p, &self.catalog_status, 10.0, true);
            let options = self.buyshop_options.clone();
            if options.is_empty() {
                ctk::label(ui, &p, "Каталог моделей пока не загружен.", 11.0, true);
            }
            ui.horizontal_wrapped(|ui| {
                for option in options {
                    let current = self.single_phase_model.as_deref() == Some(option.model.as_str());
                    let label = if current {
                        single_buy_label(self.single_phase, &option)
                    } else {
                        truck_buy_label(&option)
                    };
                    let enabled = option.can_buy()
                        && matches!(self.single_phase, BuyPhase::Idle | BuyPhase::Confirmed);
                    let accent = option.can_buy();
                    ui.vertical(|ui| {
                        ui.set_min_width(210.0);
                        ui.add(
                            egui::Image::new(egui::include_image!("../../assets/truck_photo.png"))
                                .fit_to_exact_size(egui::vec2(116.0, 92.0)),
                        );
                        ctk::label(ui, &p, &option.name, 11.0, false);
                        ctk::label(
                            ui,
                            &p,
                            if option.owned {
                                "КУПЛЕНА"
                            } else {
                                "НЕ КУПЛЕНА"
                            },
                            10.0,
                            true,
                        );
                        let bg = if accent {
                            ctk::fill(&p, "SUCCESS", "#2DD4A0")
                        } else {
                            ctk::fill(&p, "SURFACE", "#1B1B22")
                        };
                        let fg = if accent {
                            ctk::fill(&p, "BG", "#0B0B0F")
                        } else {
                            ctk::fill(&p, "FAINT", "#5C5C69")
                        };
                        let button = egui::Button::new(
                            egui::RichText::new(label).color(fg).size(10.0).strong(),
                        )
                        .fill(bg)
                        .corner_radius(8.0)
                        .min_size(egui::vec2(150.0, 34.0));
                        if ui.add_enabled(enabled, button).clicked() {
                            self.buy_single(&option.model);
                        }
                    });
                }
            });
        });
    }

    fn buy_all_trucks(&mut self) {
        if self.save_text.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        self.reset_single_plan("");
        if matches!(self.buy_all_phase, BuyPhase::Preparing | BuyPhase::Writing) {
            self.toast(
                "Покупка Фур",
                "Операция уже выполняется — дождитесь результата",
                ToastKind::Info,
            );
            return;
        }
        if let Some(plan) = self.buy_plan.clone() {
            if buy_plan_is_stale(&plan, &self.game, &self.save_text, None) {
                self.reset_buy_plan("Сохранение изменилось — план сброшен.");
                self.toast(
                    "Покупка Фур",
                    "План устарел, подготовьте заново",
                    ToastKind::Warn,
                );
                return;
            }
            self.buy_all_phase = BuyPhase::Writing;
            self.buyshop_result = "ЗАПИСЫВАЮ…".into();
            let path = PathBuf::from(&self.save_path);
            let format = self.save_format.clone();
            let current_game = self.game.clone();
            let content = self.save_text.clone();
            self.dispatch_heavy("Покупка Фур", move || {
                if current_game != plan.game || content != plan.content {
                    return purchase_failed(true, "Сохранение изменилось — план сброшен".into());
                }
                let report = plan.report.clone();
                let toast = format!("Добавлено грузовиков: {}", plan.added);
                let edited = plan.text.clone();
                let result = prepare_save_change(
                    path,
                    content,
                    format,
                    "save",
                    "Покупка Фур".into(),
                    move |_| (edited, plan.added.max(1)),
                );
                with_purchase_feedback(result, report, toast)
            });
            return;
        }
        // Reuse an already-loaded catalog when possible to avoid rescanning
        // every .scs archive on each "buy all" click.
        let cached = self.catalog.clone();
        let exe = if cached.is_none() {
            match self.catalog_exe() {
                Some(exe) => Some(exe),
                None => {
                    self.toast(
                        "Игра не найдена",
                        format!(
                            "Для каталога нужна установленная игра ({})",
                            self.game.to_uppercase()
                        ),
                        ToastKind::Warn,
                    );
                    return;
                }
            }
        } else {
            None
        };
        self.buy_all_phase = BuyPhase::Preparing;
        self.buyshop_result = "Читаю описания грузовиков из установленной игры…".into();
        let game = self.game.clone();
        let mod_roots = self.catalog_mod_roots();
        let content = self.save_text.clone();
        self.dispatch_heavy("Готовлю грузовики", move || {
            let catalog = if let Some(catalog) = cached {
                catalog
            } else {
                let exe = exe.expect("exe checked above");
                match TruckCatalog::from_install_with_mods(&game, &exe, &mod_roots) {
                    Ok(catalog) => Arc::new(catalog),
                    Err(err) => return purchase_failed(true, err),
                }
            };
            match truck_purchase::prepare_purchase(&content, &game, &catalog, None) {
                Ok(plan) => HeavyResult::PurchasePrepared {
                    buy_all: true,
                    model: None,
                    game,
                    content,
                    text: plan.text,
                    report: plan.report,
                },
                Err(err) => purchase_failed(true, err),
            }
        });
    }

    fn buy_single(&mut self, model: &str) {
        let model = model.to_string();
        if self.save_text.is_empty() {
            self.toast(
                "Нет сохранения",
                "Загрузите сохранение в «Ремонт»",
                ToastKind::Warn,
            );
            return;
        }
        if matches!(self.single_phase, BuyPhase::Preparing | BuyPhase::Writing) {
            self.toast(
                "Покупка Фур",
                "Операция уже выполняется — дождитесь результата",
                ToastKind::Info,
            );
            return;
        }
        if let Some(plan) = self.single_plan.clone() {
            if buy_plan_is_stale(&plan, &self.game, &self.save_text, Some(&model)) {
                self.reset_single_plan("План устарел — подготовьте заново.");
                self.toast(
                    "Покупка Фур",
                    "План устарел, подготовьте заново",
                    ToastKind::Warn,
                );
                return;
            }
            self.single_phase = BuyPhase::Writing;
            self.single_phase_model = Some(model.to_string());
            self.buyshop_result = "ЗАПИСЫВАЮ…".into();
            let path = PathBuf::from(&self.save_path);
            let format = self.save_format.clone();
            let current_game = self.game.clone();
            let content = self.save_text.clone();
            let toast = format!("Добавлена модель: {model}");
            self.dispatch_heavy("Покупка Фур", move || {
                if current_game != plan.game || content != plan.content {
                    return purchase_failed(false, "Сохранение изменилось — план сброшен".into());
                }
                let report = plan.report.clone();
                let edited = plan.text.clone();
                let result = prepare_save_change(
                    path,
                    content,
                    format,
                    "save",
                    "Покупка Фур".into(),
                    move |_| (edited, 1),
                );
                with_purchase_feedback(result, report, toast)
            });
            return;
        }
        self.reset_buy_plan("");
        let option = self
            .buyshop_options
            .iter()
            .find(|option| option.model == model)
            .cloned();
        if let Some(option) = option.as_ref() {
            if !option.can_buy() {
                self.toast(
                    "Покупка Фур",
                    "Модель уже куплена или для неё нет шаблона",
                    ToastKind::Warn,
                );
                return;
            }
        }
        // Reuse an already-loaded catalog when possible.
        let cached = self.catalog.clone();
        let exe = if cached.is_none() {
            match self.catalog_exe() {
                Some(exe) => Some(exe),
                None => {
                    self.toast(
                        "Игра не найдена",
                        format!(
                            "Для каталога нужна установленная игра ({})",
                            self.game.to_uppercase()
                        ),
                        ToastKind::Warn,
                    );
                    return;
                }
            }
        } else {
            None
        };
        self.single_phase = BuyPhase::Preparing;
        self.single_phase_model = Some(model.to_string());
        let display = option
            .map(|option| option.name)
            .unwrap_or_else(|| model.to_string());
        self.buyshop_result = format!("Готовлю покупку: {display}…");
        let game = self.game.clone();
        let content = self.save_text.clone();
        let mod_roots = self.catalog_mod_roots();
        let only: BTreeSet<String> = [model.clone()].into_iter().collect();
        let worker_model = model.clone();
        self.dispatch_heavy(format!("Готовлю {model}"), move || {
            let catalog = if let Some(catalog) = cached {
                catalog
            } else {
                let exe = exe.expect("exe checked above");
                match TruckCatalog::from_install_with_mods(&game, &exe, &mod_roots) {
                    Ok(catalog) => Arc::new(catalog),
                    Err(err) => return purchase_failed(false, err),
                }
            };
            match truck_purchase::prepare_purchase(&content, &game, &catalog, Some(&only)) {
                Ok(plan) => HeavyResult::PurchasePrepared {
                    buy_all: false,
                    model: Some(worker_model),
                    game,
                    content,
                    text: plan.text,
                    report: plan.report,
                },
                Err(err) => purchase_failed(false, err),
            }
        });
    }

    fn tab_graphics(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "ВАЖНО", |ui| {
            ctk::label(ui, &p, "Закройте игру перед правкой. Пресеты ставят те же переменные config.cfg, что и игровые настройки; g_gfx_quality = -1 означает «свои настройки» — игра не перезапишет выбранные значения. Бэкап: config.cfg.bak.", 11.0, true);
        });
        ctk::section(ui, &p, "КАЧЕСТВО", |ui| {
            ui.horizontal_wrapped(|ui| {
                for preset in ["Низкие", "Средние", "Высокие", "Ультра"] {
                    if ctk::button(ui, &p, preset, false, 110.0) {
                        self.apply_graphics_preset(preset);
                    }
                }
            });
            ctk::label(ui, &p, "Низкие / Средние / Высокие / Ультра — как в игре, но через config.cfg (без запуска движка). Трафик и буфер страниц — в карточке ниже.", 10.0, true);
        });
        ctk::section(ui, &p, "FPS", |ui| {
            ui.horizontal_wrapped(|ui| {
                for (key, visible) in [
                    ("r_vsync", "Вертикальная синхронизация (0/1)"),
                    ("t_limit_fps", "FPS в игре"),
                    ("t_locked_fps", "FPS в фоне"),
                    ("g_fps", "Показывать FPS (0/1)"),
                ] {
                    ui.vertical(|ui| {
                        ui.set_min_width(190.0);
                        ctk::label(ui, &p, visible, 10.0, true);
                        let value = self.gfx_entries.get(key).cloned().unwrap_or_default();
                        let mut entry = value.clone();
                        ctk::entry(ui, &p, &mut entry, "", 170.0);
                        if entry != value {
                            self.gfx_entries.insert(key.to_string(), entry);
                        }
                    });
                }
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ctk::button(ui, &p, "Снять лимит 30 FPS", false, 170.0) {
                    self.apply_fps("Лучший FPS", true);
                }
                if ctk::button(ui, &p, "Лучший FPS", false, 120.0) {
                    self.apply_fps("Лучший FPS", false);
                }
                if ctk::button(ui, &p, "Лучшее качество", false, 150.0) {
                    self.apply_fps("Лучшее качество", false);
                }
                if ctk::button(ui, &p, "Применить FPS", true, 140.0) {
                    self.apply_config_entries(&[], "FPS сохранён");
                }
            });
        });
        ctk::section(ui, &p, "ТРАФИК И БУФЕР СТРАНИЦ", |ui| {
            ui.horizontal_wrapped(|ui| {
                for (key, visible, hint) in [
                    ("g_traffic", "Трафик", "1.0"),
                    ("r_buffer_page_size", "Буфер страниц", "10"),
                ] {
                    ui.vertical(|ui| {
                        ui.set_min_width(190.0);
                        ctk::label(ui, &p, visible, 10.0, true);
                        let value = self.gfx_entries.get(key).cloned().unwrap_or_default();
                        let mut entry = value.clone();
                        ctk::entry(ui, &p, &mut entry, hint, 170.0);
                        if entry != value {
                            self.gfx_entries.insert(key.to_string(), entry);
                        }
                    });
                }
            });
            if ctk::button(ui, &p, "Применить конфиг", false, 150.0) {
                self.apply_config_entries(&[], "Конфиг сохранён");
            }
        });
        if Self::pref_bool(&self.prefs, "graphics_custom") {
            ctk::section(ui, &p, "СВОИ CVAR", |ui| {
                ctk::label(ui, &p, "Только имена вида uset key. Значение пишется в config.cfg с бэкапом; пустое имя игнорируется.", 10.0, true);
                ui.horizontal(|ui| {
                    ctk::entry(ui, &p, &mut self.gfx_custom_key, "r_motion_blur", 180.0);
                    ctk::entry(ui, &p, &mut self.gfx_custom_value, "0", 120.0);
                    if ctk::button(ui, &p, "Записать cvar", false, 140.0) {
                        self.apply_custom_cvar();
                    }
                });
            });
        }
        ctk::section(ui, &p, "ЧТО ВЛИЯЕТ НА FPS", |ui| {
            ctk::label(ui, &p, "VSync и лимит в фоне (t_locked_fps) чаще всего дают ровно 30 FPS. Отражения, тени, растительность, зеркала и масштаб рендера — самые тяжёлые параметры. Трафик и буфер страниц влияют на загрузку и плавность. Пресет «Лучший FPS» не трогает качество, только FPS/VSync.", 10.0, true);
        });
    }

    fn apply_graphics_preset(&mut self, name: &str) {
        let values: &[(&str, &str)] = match name {
            "Низкие" => &[
                ("g_gfx_quality", "-1"),
                ("g_gfx_advanced", "0"),
                ("g_veg_detail", "0"),
                ("g_grass_density", "0"),
                ("g_reflection", "0"),
                ("g_rain_reflection", "0"),
                ("r_texture_detail", "1"),
                ("r_anisotropy_factor", "0"),
                ("r_sun_shadow_quality", "0"),
                ("r_sun_shadow_texture_size", "512"),
                ("r_fake_shadows", "0"),
                ("r_ssao", "0"),
                ("r_sunshafts", "0"),
                ("r_cloud_shadows", "0"),
                ("r_mirror_scale_x", "0.5"),
                ("r_mirror_scale_y", "0.5"),
                ("r_mirror_view_distance", "80"),
                ("r_mlaa", "0"),
                ("r_scale_x", "0.75"),
                ("r_scale_y", "0.75"),
            ],
            "Средние" => &[
                ("g_gfx_quality", "-1"),
                ("g_gfx_advanced", "0"),
                ("g_veg_detail", "1"),
                ("g_grass_density", "1"),
                ("g_reflection", "1"),
                ("g_rain_reflection", "1"),
                ("r_texture_detail", "0"),
                ("r_anisotropy_factor", "0.25"),
                ("r_sun_shadow_quality", "1"),
                ("r_sun_shadow_texture_size", "1024"),
                ("r_fake_shadows", "1"),
                ("r_ssao", "0"),
                ("r_sunshafts", "1"),
                ("r_cloud_shadows", "1"),
                ("r_mirror_scale_x", "0.75"),
                ("r_mirror_scale_y", "0.75"),
                ("r_mirror_view_distance", "100"),
                ("r_mlaa", "1"),
                ("r_scale_x", "1"),
                ("r_scale_y", "1"),
            ],
            "Высокие" => &[
                ("g_gfx_quality", "-1"),
                ("g_gfx_advanced", "1"),
                ("g_veg_detail", "2"),
                ("g_grass_density", "2"),
                ("g_reflection", "2"),
                ("g_rain_reflection", "2"),
                ("r_texture_detail", "0"),
                ("r_anisotropy_factor", "0.5"),
                ("r_sun_shadow_quality", "2"),
                ("r_sun_shadow_texture_size", "2048"),
                ("r_fake_shadows", "2"),
                ("r_ssao", "1"),
                ("r_sunshafts", "1"),
                ("r_cloud_shadows", "1"),
                ("r_mirror_scale_x", "1"),
                ("r_mirror_scale_y", "1"),
                ("r_mirror_view_distance", "120"),
                ("r_mlaa", "1"),
                ("r_scale_x", "1"),
                ("r_scale_y", "1"),
            ],
            _ => &[
                ("g_gfx_quality", "-1"),
                ("g_gfx_advanced", "1"),
                ("g_veg_detail", "2"),
                ("g_grass_density", "2"),
                ("g_reflection", "3"),
                ("g_rain_reflection", "3"),
                ("r_texture_detail", "0"),
                ("r_anisotropy_factor", "1"),
                ("r_sun_shadow_quality", "4"),
                ("r_sun_shadow_texture_size", "4096"),
                ("r_fake_shadows", "2"),
                ("r_ssao", "1"),
                ("r_sunshafts", "1"),
                ("r_cloud_shadows", "1"),
                ("r_mirror_scale_x", "1"),
                ("r_mirror_scale_y", "1"),
                ("r_mirror_view_distance", "160"),
                ("r_mlaa", "1"),
                ("r_scale_x", "1"),
                ("r_scale_y", "1"),
            ],
        };
        let keys: Vec<&str> = values.iter().map(|(key, _)| *key).collect();
        for (key, value) in values {
            self.gfx_entries
                .insert((*key).to_string(), (*value).to_string());
        }
        let _ = keys;
        self.apply_config_entries(&[], &format!("Графика: {name}"));
    }

    fn apply_fps(&mut self, name: &str, unlock: bool) {
        if unlock {
            for (key, value) in [
                ("r_vsync", "0"),
                ("t_limit_fps", "60"),
                ("t_locked_fps", "60"),
            ] {
                self.gfx_entries.insert(key.to_string(), value.to_string());
            }
            self.apply_config_entries(&[], "Лимит 30 FPS снят");
            return;
        }
        let values: &[(&str, &str)] = if name == "Лучший FPS" {
            &[
                ("r_vsync", "0"),
                ("t_limit_fps", "60"),
                ("t_locked_fps", "60"),
                ("g_fps", "1"),
            ]
        } else {
            &[
                ("r_vsync", "1"),
                ("t_limit_fps", "60"),
                ("t_locked_fps", "60"),
                ("g_fps", "0"),
            ]
        };
        for (key, value) in values {
            self.gfx_entries
                .insert((*key).to_string(), (*value).to_string());
        }
        self.apply_config_entries(&[], &format!("FPS: {name}"));
    }

    fn apply_custom_cvar(&mut self) {
        let key = self.gfx_custom_key.trim().to_string();
        if !Regex::new(r"^[a-z][a-z0-9_]{1,60}$")
            .unwrap()
            .is_match(&key)
        {
            self.toast(
                "Некорректный cvar",
                "Имя: латиница, цифры и подчёркивание",
                ToastKind::Warn,
            );
            return;
        }
        if self.gfx_custom_value.trim().is_empty() {
            self.toast("Нет значения", "Введите значение cvar", ToastKind::Warn);
            return;
        }
        let value = self.gfx_custom_value.trim().to_string();
        self.gfx_entries.insert(key.clone(), value);
        self.apply_config_entries(&[key.clone()], &format!("Cvar {key}"));
    }

    fn tab_features(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        let text = ctk::fill(&p, "TEXT", "#F4F4F7");
        let faint = ctk::fill(&p, "FAINT", "#5C5C69");
        let accent = ctk::fill(&p, "ACCENT", "#7C6CF6");
        let surface = ctk::fill(&p, "SURFACE", "#141419");
        let surface_hi = ctk::fill(&p, "SURFACE_HI", "#1B1B22");
        let border = ctk::fill(&p, "BORDER", "#24242E");

        ctk::section(ui, &p, "", |ui| {
            ui.label(RichText::new("ПОИСК ФУНКЦИЙ").color(faint).size(9.0));
            let width = (ui.available_width() - 32.0).max(240.0);
            ctk::entry(
                ui,
                &p,
                &mut self.feature_search,
                "Например: ADR, гаражи, консоль...",
                width,
            );
            ui.label(
                RichText::new(format!(
                    "{} функций · запись только с бэкапом",
                    FEATURES.len()
                ))
                .color(faint)
                .size(9.0),
            );
        });
        ui.add_space(10.0);

        ctk::section(ui, &p, "", |ui| {
            ui.label(RichText::new("ВЫБРАННАЯ МАШИНА").color(faint).size(9.0));
            ui.horizontal_wrapped(|ui| {
                for (label, action) in [
                    ("Починить", "repair"),
                    ("Заправить", "refuel"),
                    ("Пробег 0", "odometer"),
                    ("Статистика 0", "profit"),
                ] {
                    if ctk::sized_button(ui, label, surface_hi, text, 110.0, 28.0, 10.0, false) {
                        self.edit_selected(action);
                    }
                }
            });
        });
        ui.add_space(10.0);

        egui::Frame::new()
            .fill(surface)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(14.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let query = self.feature_search.trim().to_lowercase();
                        for group in game_features::feature_groups() {
                            let mut visible = Vec::new();
                            for feature in FEATURES {
                                if feature.category != group {
                                    continue;
                                }
                                let haystack =
                                    format!("{} {}", feature.title, group).to_lowercase();
                                if query.is_empty() || haystack.contains(&query) {
                                    visible.push(feature);
                                }
                            }
                            if visible.is_empty() {
                                continue;
                            }
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(group.to_uppercase())
                                    .color(accent)
                                    .size(10.0)
                                    .strong(),
                            );
                            ui.add_space(2.0);
                            for feature in visible {
                                egui::Frame::new()
                                    .fill(surface_hi)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(10.0)
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(feature.title)
                                                        .color(text)
                                                        .size(11.0),
                                                )
                                                .wrap(),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    let bg = if feature.scope == "report" {
                                                        surface
                                                    } else {
                                                        accent
                                                    };
                                                    if ctk::sized_button(
                                                        ui, "▶", bg, text, 42.0, 28.0, 10.0, true,
                                                    ) {
                                                        self.apply_feature(feature.key);
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(3.0);
                            }
                        }
                    });
            });
    }

    fn tab_easter(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "", |ui| {
            ui.label(
                egui::RichText::new("Кого ты выберешь?")
                    .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                    .size(13.0)
                    .strong(),
            );
            ui.add_space(10.0);
            ui.columns(2, |columns| {
                let cards = [
                    (
                        "IMG_4343.jpeg",
                        egui::include_image!("../../assets/easter_4343_preview.png"),
                    ),
                    (
                        "IMG_4308.png",
                        egui::include_image!("../../assets/easter_4308_preview.png"),
                    ),
                ];
                for (index, (name, image)) in cards.iter().enumerate() {
                    let ui = &mut columns[index];
                    egui::Frame::new()
                        .fill(ctk::fill(&p, "SURFACE_HI", "#1B1B22"))
                        .stroke(egui::Stroke::new(1.0, ctk::fill(&p, "BORDER", "#24242E")))
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                let picture = ui.add(
                                    egui::Image::new(image.clone())
                                        .fit_to_exact_size(egui::vec2(320.0, 360.0))
                                        .sense(egui::Sense::click()),
                                );
                                if picture.clicked() {
                                    self.easter_choose(index);
                                }
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(*name)
                                        .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                        .size(10.0)
                                        .strong(),
                                );
                                let button = egui::Button::new(
                                    egui::RichText::new("Выбрать")
                                        .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                        .size(10.0)
                                        .strong(),
                                )
                                .fill(ctk::fill(&p, "ACCENT_SOFT", "#3B346E"))
                                .corner_radius(9.0)
                                .min_size(egui::vec2(130.0, 36.0));
                                if ui.add(button).clicked() {
                                    self.easter_choose(index);
                                }
                            });
                        });
                }
            });
            ui.add_space(8.0);
            if self.easter_choice == Some(0) {
                ui.label(
                    egui::RichText::new("Хороший выбор!")
                        .color(ctk::fill(&p, "SUCCESS", "#2DD4A0"))
                        .size(14.0)
                        .strong(),
                );
                ctk::label(ui, &p, "Пиши уебище", 11.0, true);
                egui::Frame::new()
                    .fill(ctk::fill(&p, "SURFACE_HI", "#1B1B22"))
                    .stroke(egui::Stroke::new(1.0, ctk::fill(&p, "ACCENT", "#7C6CF6")))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let icon = ui.add(
                                egui::Image::new(egui::include_image!(
                                    "../../assets/easter_4343_thumb.png"
                                ))
                                .fit_to_exact_size(egui::vec2(40.0, 40.0))
                                .sense(egui::Sense::click()),
                            );
                            if icon.clicked() {
                                self.easter_copy(ui.ctx());
                            }
                            ui.add_space(8.0);
                            let phrase = ui.add(
                                egui::Label::new(
                                    egui::RichText::new("го женится Сонька")
                                        .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                        .size(15.0)
                                        .strong(),
                                )
                                .sense(egui::Sense::click()),
                            );
                            if phrase.clicked() {
                                self.easter_copy(ui.ctx());
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let button = egui::Button::new(
                                        egui::RichText::new("Копировать")
                                            .color(ctk::fill(&p, "BG", "#0B0B0F"))
                                            .size(10.0)
                                            .strong(),
                                    )
                                    .fill(ctk::fill(&p, "ACCENT", "#7C6CF6"))
                                    .corner_radius(9.0)
                                    .min_size(egui::vec2(120.0, 38.0));
                                    if ui.add(button).clicked() {
                                        self.easter_copy(ui.ctx());
                                    }
                                },
                            );
                        });
                    });
            }
        });
    }

    fn easter_choose(&mut self, index: usize) {
        self.easter_choice = Some(index);
        if index == 1 {
            self.easter_overlay = true;
        }
        self.persist();
    }

    fn easter_copy(&mut self, ctx: &egui::Context) {
        let text = "го женится Сонька";
        ctx.copy_text(text.to_string());
        self.toast("Скопировано", text, ToastKind::Success);
    }

    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "ТЕМА И ВИД", |ui| {
            let mut selected = self.theme_name.clone();
            ctk::combo(
                ui,
                &p,
                "theme_name",
                &mut selected,
                &theme::THEME_NAMES,
                "Тема",
            );
            if selected != self.theme_name {
                self.set_theme(&selected, ui.ctx());
            }
            let modes = ["System", "Dark", "Light"];
            let mut mode = self.theme_mode.clone();
            ctk::combo(ui, &p, "theme_mode", &mut mode, &modes, "Режим");
            if mode != self.theme_mode {
                self.apply_theme(&self.theme_name.clone(), Some(&mode), None, true, ui.ctx());
            }
            if ctk::button(ui, &p, "Сбросить цвета", false, 140.0) {
                let name = self.theme_name.clone();
                let mode = self.theme_mode.clone();
                let empty = HashMap::new();
                self.apply_theme(&name, Some(&mode), Some(&empty), true, ui.ctx());
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for (key, title) in SWATCH_TITLES {
                    let color = ctk::fill(&p, key, "#7C6CF6");
                    let text = ctk::fill(
                        &p,
                        if key == "TEXT" { "BG" } else { "TEXT" },
                        if key == "TEXT" { "#0B0B0F" } else { "#F4F4F7" },
                    );
                    let button = egui::Button::new(
                        egui::RichText::new(format!(" {title} "))
                            .color(text)
                            .size(8.0)
                            .strong(),
                    )
                    .fill(color)
                    .corner_radius(6.0)
                    .min_size(egui::vec2(64.0, 20.0));
                    if ui.add(button).clicked() {
                        let mut custom = self.theme_custom.clone();
                        if let Some(chosen) = native_dialogs::pick_color(&color.to_hex()) {
                            custom.insert((*key).to_string(), chosen);
                            let name = self.theme_name.clone();
                            let mode = self.theme_mode.clone();
                            self.apply_theme(&name, Some(&mode), Some(&custom), true, ui.ctx());
                        }
                    }
                }
            });
            ctk::label(ui, &p, "Нажмите на цвет, чтобы подобрать свой.", 9.0, true);
        });
        ctk::section(ui, &p, "ПУТИ", |ui| {
            ctk::label(
                ui,
                &p,
                format!(
                    "Документы {}",
                    if self.game == "ats" {
                        "American Truck Simulator"
                    } else {
                        "Euro Truck Simulator 2"
                    }
                ),
                10.0,
                true,
            );
            ui.horizontal(|ui| {
                ctk::entry(
                    ui,
                    &p,
                    &mut self.docs_entry,
                    "C:/Users/.../Documents/Euro Truck Simulator 2",
                    420.0,
                );
                if ctk::button(ui, &p, "Обзор", false, 80.0) {
                    let initial = (!self.docs_entry.is_empty()).then_some(self.docs_entry.as_str());
                    if let Some(folder) =
                        native_dialogs::pick_folder("Папка Euro Truck Simulator 2", initial)
                    {
                        self.docs_entry = folder;
                    }
                }
            });
            ctk::label(
                ui,
                &p,
                "Мастерская Steam (227300)",
                10.0,
                true,
            );
            ui.horizontal(|ui| {
                ctk::entry(
                    ui,
                    &p,
                    &mut self.steam_entry,
                    ".../steamapps/workshop/content/227300",
                    420.0,
                );
                if ctk::button(ui, &p, "Обзор", false, 80.0) {
                    let initial = (!self.steam_entry.is_empty()).then_some(self.steam_entry.as_str());
                    if let Some(folder) =
                        native_dialogs::pick_folder("Папка Steam Workshop 227300", initial)
                    {
                        self.steam_entry = folder;
                    }
                }
            });
            if ctk::button(ui, &p, "Применить пути", false, 150.0) {
                self.apply_paths();
            }
        });
        ctk::section(ui, &p, "ЗАПУСК ИГРЫ", |ui| {
            ctk::label(
                ui,
                &p,
                format!(
                    "Путь к exe игры (сейчас: {})",
                    if self.game == "ats" { "ATS" } else { "ETS2" }
                ),
                10.0,
                true,
            );
            // Each game keeps its own executable; switching tabs must never
            // launch the previously selected game.
            let exe_entry = if self.game == "ats" {
                &mut self.game_exe_ats
            } else {
                &mut self.game_exe_ets2
            };
            ui.horizontal(|ui| {
                ctk::entry(
                    ui,
                    &p,
                    exe_entry,
                    ".../bin/win_x64/amtrucks.exe",
                    420.0,
                );
                if ctk::button(ui, &p, "Обзор", false, 80.0) {
                    if let Some(file) = native_dialogs::pick_open_file(
                        "Исполняемый файл игры",
                        "EXE\0*.exe\0",
                        None,
                    ) {
                        *exe_entry = file;
                    }
                }
            });
            ctk::label(
                ui,
                &p,
                "Аргументы запуска (например: -windowed -nointro)",
                10.0,
                true,
            );
            if ctk::entry(ui, &p, &mut self.launch_args_entry, "-windowed", 420.0).changed() {
                self.launch_args = self.launch_args_entry.trim().to_string();
            }
        });
        ctk::section(ui, &p, "БЫСТРЫЕ ДЕЙСТВИЯ", |ui| {
            if Self::pref_bool(&self.prefs, "quick_folders") {
                ui.horizontal_wrapped(|ui| {
                    for label in ["Папка модов", "Сохранения", "game.log", "Правила модов"]
                    {
                        if ctk::button(ui, &p, label, false, 130.0) {
                            self.open_quick_folder(label);
                        }
                    }
                });
            }
        });
        ctk::section(ui, &p, "ПРОИЗВОДИТЕЛЬНОСТЬ", |ui| {
            let mut animations = self.animations_enabled;
            if ctk::checkbox(ui, &p, &mut animations, "Плавные анимации") {
                self.animations_enabled = animations;
                self.persist();
                self.toast(
                    "Анимации",
                    if animations {
                        "Включены"
                    } else {
                        "Выключены — интерфейс мгновенный"
                    },
                    ToastKind::Info,
                );
            }
            ctk::label(ui, &p, "Если интерфейс тормозит — выключите анимации: кнопки и переходы станут мгновенными.", 10.0, true);
        });
        ctk::section(ui, &p, "ДИАГНОСТИКА", |ui| {
            if Self::pref_bool(&self.prefs, "copy_diagnostics")
                && ctk::button(ui, &p, "Копировать диагностику", false, 190.0)
            {
                self.copy_diagnostics(ui.ctx());
            }
            if ctk::button(ui, &p, "Проверить лог", false, 140.0) {
                self.check_log();
            }
            ui.label(
                RichText::new(self.log_result.clone())
                    .color(ctk::fill(&p, &self.log_color, "#5C5C69"))
                    .size(10.0),
            );
        });
        self.preferences_ui(ui);
        self.service_ui(ui);
    }

    fn open_quick_folder(&mut self, label: &str) {
        match label {
            "Папка модов" => {
                if self.docs_path.is_empty() {
                    self.toast(
                        "Путь не найден",
                        "Укажите папку документов",
                        ToastKind::Warn,
                    );
                    return;
                }
                let path = PathBuf::from(&self.docs_path).join("mod");
                if !native_dialogs::open_url(&path.to_string_lossy()) {
                    self.toast("Не удалось открыть", path.to_string_lossy(), ToastKind::Warn);
                }
            }
            "Сохранения" => {
                let Some(profile) = self.profile_sii_path() else {
                    self.toast("Профиль не выбран", "Выберите профиль", ToastKind::Warn);
                    return;
                };
                let path = profile.join("save");
                if !native_dialogs::open_url(&path.to_string_lossy()) {
                    self.toast("Не удалось открыть", path.to_string_lossy(), ToastKind::Warn);
                }
            }
            "game.log" => {
                let log = PathBuf::from(&self.docs_path).join("game.log.txt");
                if !log.is_file() {
                    self.toast(
                        "game.log не найден",
                        "Запустите игру хотя бы раз",
                        ToastKind::Warn,
                    );
                    return;
                }
                if !native_dialogs::open_url(&log.to_string_lossy()) {
                    self.toast("Не удалось открыть", log.to_string_lossy(), ToastKind::Warn);
                }
            }
            "Правила модов" => {
                let path = env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(|dir| dir.join("mod_rules.json")))
                    .unwrap_or_else(|| PathBuf::from("mod_rules.json"));
                if !path.is_file() {
                    self.toast(
                        "Файл не найден",
                        "mod_rules.json рядом с main.py",
                        ToastKind::Warn,
                    );
                    return;
                }
                if let Err(error) = native_dialogs::open_url_result(&path.to_string_lossy()) {
                    self.toast("Не удалось открыть", error, ToastKind::Warn);
                }
            }
            other => self.toast(
                "Ошибка",
                format!("Неизвестная папка «{other}»"),
                ToastKind::Error,
            ),
        }
    }

    fn service_action(&mut self, label: &str) {
        match label {
            "Маршруты Ctrl+F1" => self.route.open = true,
            "Проверить целостность" => {
                let app_id = if self.game == "ats" { "270880" } else { "227300" };
                let url = format!("steam://validate/{app_id}");
                self.dispatch_heavy("Проверка целостности".to_string(), move || {
                    let opened = native_dialogs::open_url(&url);
                    HeavyResult::Message {
                        title: "Проверка целостности".to_string(),
                        message: if opened {
                            "Steam проверяет файлы игры".to_string()
                        } else {
                            "Не удалось открыть Steam".to_string()
                        },
                        kind: if opened {
                            ToastKind::Success
                        } else {
                            ToastKind::Error
                        },
                    }
                });
            }
            "Смена версии" => {
                let app_id = if self.game == "ats" { "270880" } else { "227300" };
                let url = format!("steam://appproperties/{app_id}");
                self.toast(
                    "Смена версии",
                    "Открыть бета-версии можно в Steam → Свойства → Бета",
                    ToastKind::Info,
                );
                if !native_dialogs::open_url(&url) {
                    self.toast(
                        "Ошибка",
                        "Не удалось открыть Steam",
                        ToastKind::Error,
                    );
                }
            }
            "Очистить кэш" | "Очистить логи" => {
                let docs = PathBuf::from(&self.docs_path);
                let label = label.to_string();
                let title = label.clone();
                self.dispatch_heavy(title.clone(), move || {
                    let result = if label == "Очистить кэш" {
                        let cache = docs.join("cache");
                        if cache.is_dir() {
                            match fs::remove_dir_all(&cache) {
                                Ok(()) => Ok("Папка cache удалена".to_string()),
                                Err(err) => Err(format!("Не удалось удалить cache: {err}")),
                            }
                        } else {
                            Err("Папка cache не найдена".to_string())
                        }
                    } else {
                        let log = docs.join("game.log.txt");
                        if log.is_file() {
                            match fs::write(&log, "") {
                                Ok(()) => Ok("game.log.txt пуст".to_string()),
                                Err(err) => Err(format!("Не удалось очистить лог: {err}")),
                            }
                        } else {
                            Err("game.log.txt не найден".to_string())
                        }
                    };
                    match result {
                        Ok(message) => HeavyResult::Message {
                            title: if label == "Очистить кэш" {
                                "Кэш очищен".to_string()
                            } else {
                                "Логи очищены".to_string()
                            },
                            message,
                            kind: ToastKind::Success,
                        },
                        Err(message) => HeavyResult::Message {
                            title: if label == "Очистить кэш" {
                                "Кэш".to_string()
                            } else {
                                "Логи".to_string()
                            },
                            message,
                            kind: ToastKind::Warn,
                        },
                    }
                });
            }
            _ => self.toast(
                label,
                format!("Действие «{label}» доступно в основной сборке"),
                ToastKind::Info,
            ),
        }
    }

    fn copy_diagnostics(&mut self, _ctx: &egui::Context) {
        let game = self.game.clone();
        let docs = self.docs_path.clone();
        let save = self.save_path.clone();
        let profile = self.selected_profile.clone();
        let plugin_dir = self.plugin_dir.clone();
        let profile_count = self.profiles.len();
        let save_text = self.save_text.clone();
        self.dispatch_heavy("Диагностика", move || {
            let full_ids = full_discovered_ids(&game);
            let (reference, source) = find_map_reference(&docs, &save);
            HeavyResult::Diagnostics {
                report: diagnostics_report(
                    &game,
                    &docs,
                    &save,
                    &profile,
                    &plugin_dir,
                    &save_text,
                    profile_count,
                    &full_ids,
                    &reference,
                    &source,
                ),
            }
        });
    }

    fn map_details_key_for(content: &str, reference: &[String], source: &str) -> String {
        let mut content_hasher = DefaultHasher::new();
        content.hash(&mut content_hasher);
        let mut reference_hasher = DefaultHasher::new();
        reference.hash(&mut reference_hasher);
        format!(
            "{}|{:x}|{}|{:x}|{}",
            content.len(),
            content_hasher.finish(),
            reference.len(),
            if reference.is_empty() {
                0
            } else {
                reference_hasher.finish()
            },
            source.trim()
        )
    }

    fn map_details_key(&self) -> String {
        Self::map_details_key_for(&self.save_text, &self.map_reference, &self.map_source)
    }

    fn current_map_reference(&self) -> (Vec<String>, String) {
        if self.save_path.is_empty() {
            return (Vec::new(), String::new());
        }
        self.map_reference_cache
            .get(&(self.game.clone(), self.save_path.clone()))
            .cloned()
            .unwrap_or_default()
    }

    fn sync_current_map_reference(&mut self) {
        let (reference, source) = self.current_map_reference();
        self.map_reference = reference;
        self.map_source = source;
    }

    /// Python `_refresh_map_details`: only a button press scans other saves;
    /// everything else reuses the cache keyed by `(game, path)`.
    fn refresh_map_details(&mut self, force: bool) {
        if self.save_path.is_empty() || self.save_text.is_empty() {
            self.map_details = "Карта: загрузите сохранение".into();
            self.map_details_key.clear();
            return;
        }
        if force {
            let path = self.save_path.clone();
            let game = self.game.clone();
            let docs = self.docs_path.clone();
            let text = self.save_text.clone();
            let toast = self.map_details_toast;
            self.dispatch_heavy("Сканирую сохранения", move || {
                let (reference, source) = find_map_reference(&docs, &path);
                let info = map_breakdown(
                    &full_discovered_ids(&game),
                    &read_discovered_items(&text),
                    &reference,
                    &source,
                );
                HeavyResult::MapDetails {
                    key: ToolsetApp::map_details_key_for(&text, &reference, &source),
                    text: format_map_info(&info),
                    toast,
                    reference,
                    source,
                    game,
                    path,
                }
            });
        }
        self.sync_current_map_reference();
        let key = self.map_details_key();
        if let Some(text) = self.map_details_cache.get(&key) {
            self.map_details = text.clone();
            self.map_details_key = key;
            return;
        }
        self.map_details = "Карта: считаю…".into();
        self.map_details_key = key;
    }

    /// Python `_show_map_details`: force a fresh reference scan, but announce
    /// the already cached text immediately when one exists.
    fn show_map_details(&mut self) {
        let key = self.map_details_key();
        let cached = self.map_details_cache.get(&key).cloned();
        self.refresh_map_details(true);
        if let Some(text) = cached {
            self.map_details_toast = false;
            self.toast("Карта: детали", text.replace('\n', " "), ToastKind::Info);
        } else if !self.save_path.is_empty() && !self.save_text.is_empty() {
            self.map_details_toast = true;
            self.toast("Карта: детали", "Считаю карту…", ToastKind::Info);
        } else {
            self.map_details_toast = false;
            self.toast("Карта: детали", "Загрузите сохранение", ToastKind::Info);
        }
    }

    fn check_log(&mut self) {
        let docs = self.docs_path.clone();
        let tail = Self::pref_int(&self.prefs, "log_tail_lines")
            .clamp(10, 500)
            .max(1) as usize;
        self.dispatch_heavy("Проверка лога", move || {
            let errors = log_errors_from_docs(&docs, tail);
            let label = if errors.is_empty() {
                "Ошибок в game.log не найдено".to_string()
            } else {
                let first: String = errors[0].chars().take(70).collect();
                format!("Найдено ошибок: {} · {first}", errors.len())
            };
            HeavyResult::LogChecked { label, errors }
        });
    }

    fn preferences_ui(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "НАСТРОЙКИ ИНТЕРФЕЙСА", |ui| {
            ctk::entry(ui, &p, &mut self.prefs_search, "Поиск настройки...", 300.0);
            let search = self.prefs_search.trim().to_lowercase();
            for section in PREF_SECTIONS {
                let fields: Vec<_> = PREF_FIELDS
                    .iter()
                    .filter(|(key, label, group)| {
                        *group == section
                            && (search.is_empty()
                                || format!("{label} {key}").to_lowercase().contains(&search))
                    })
                    .collect();
                if fields.is_empty() {
                    continue;
                }
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(section)
                        .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                        .size(9.0),
                );
                ui.horizontal_wrapped(|ui| {
                    for (key, label, _) in fields {
                        ui.vertical(|ui| {
                            ui.set_min_width(190.0);
                            ctk::label(ui, &p, *label, 9.0, true);
                            self.pref_control(ui, key);
                        });
                    }
                });
            }
        });
    }

    fn pref_control(&mut self, ui: &mut egui::Ui, key: &str) {
        let p = self.palette.clone();
        let choices = pref_choices(key);
        if !choices.is_empty() {
            let mut value = self.pref_str(key);
            let id = format!("pref_{key}");
            if ctk::combo(ui, &p, &id, &mut value, choices, "") {
                self.set_pref(key, Value::String(value));
            }
            return;
        }
        let is_bool = self.prefs.get(key).and_then(Value::as_bool).is_some();
        if is_bool {
            let current = Self::pref_bool(&self.prefs, key);
            let mut value = current;
            if ctk::checkbox(ui, &p, &mut value, "") && value != current {
                self.set_pref(key, Value::Bool(value));
            }
            return;
        }
        let current = self.pref_entries.get(key).cloned().unwrap_or_default();
        let mut value = current.clone();
        let response = ctk::entry(ui, &p, &mut value, "", 96.0);
        let enter = response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if response.lost_focus() || enter {
            let raw = value.trim();
            let parsed = if key == "ui_scale" {
                raw.parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
            } else {
                raw.parse::<i64>().ok().map(|n| json!(n))
            };
            match parsed {
                Some(parsed) => self.set_pref(key, parsed),
                None => {
                    if !raw.is_empty() {
                        self.toast(
                            "Настройка",
                            "Нужно целое число — старое значение сохранено",
                            ToastKind::Warn,
                        );
                    }
                    self.pref_entries
                        .insert(key.to_string(), current);
                }
            }
        }
    }

    fn set_pref(&mut self, key: &str, value: Value) {
        let mut map = self.prefs.clone();
        map.insert(key.to_string(), value);
        self.prefs = preferences::normalize_preferences(map);
        for (key, value) in &self.prefs {
            self.pref_entries
                .insert(key.clone(), pref_value_text(value));
        }
        self.apply_preferences(Some(key));
        // Python `_set_pref` coalesces rapid toggles into one 250 ms write.
        if self.persist_at.is_none() {
            self.persist_at = Some(Instant::now());
        }
    }

    fn apply_preferences(&mut self, changed: Option<&str>) {
        let ui_scale = Self::pref_float(&self.prefs, "ui_scale").clamp(0.8, 1.3);
        self.ctx.set_pixels_per_point(ui_scale as f32);
        // Effective animation state is `animations && !reduce_motion`; the
        // toast renderer recomputes it, just like Python's global setter.
        let _effective_animations =
            self.animations_enabled && !Self::pref_bool(&self.prefs, "reduce_motion");
        match changed {
            Some("overlay_custom_cities") => self.load_custom_cities(),
            Some("overlay_history") => {
                if !Self::pref_bool(&self.prefs, "overlay_history") {
                    self.route.history.clear();
                }
            }
            Some("order_history_limit") => self.refresh_order_history(),
            Some("money_format") => {
                let format = self.pref_str("money_format");
                self.entry_money = Self::normalize_money_entry(&self.entry_money, &format);
                self.alt_entry_money = Self::normalize_money_entry(&self.alt_entry_money, &format);
            }
            Some("auto_refresh") | Some("refresh_interval_s") => {
                self.auto_refresh_at = Instant::now();
            }
            _ => {}
        }
    }

    fn pref_float(prefs: &BTreeMap<String, Value>, key: &str) -> f64 {
        prefs
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or_else(|| prefs.get(key).and_then(Value::as_i64).unwrap_or(0) as f64)
    }

    fn pref_int(prefs: &BTreeMap<String, Value>, key: &str) -> i64 {
        prefs.get(key).and_then(Value::as_i64).unwrap_or(0)
    }

    fn service_ui(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ctk::section(ui, &p, "СЕРВИС", |ui| {
            let mut buttons: Vec<String> = vec![
                "Экспорт настроек".into(),
                "Импорт настроек".into(),
                "Сбросить настройки".into(),
                "Экспорт темы".into(),
                "Импорт темы".into(),
                "Очистить недавние".into(),
            ];
            if Self::pref_bool(&self.prefs, "quick_folders") {
                buttons.push("Папка логов".into());
            }
            if Self::pref_bool(&self.prefs, "crash_log_button") {
                buttons.push("game.crash.txt".into());
            }
            if Self::pref_bool(&self.prefs, "profile_backup") {
                buttons.push("Архив профиля".into());
            }
            if Self::pref_bool(&self.prefs, "overlay_custom_cities") {
                buttons.push("Свои города".into());
            }
            if Self::pref_bool(&self.prefs, "backup_browser") {
                buttons.push("Бэкапы".into());
            }
            buttons.push("Очистить кэш".into());
            ui.horizontal_wrapped(|ui| {
                for label in buttons {
                    if ctk::button(ui, &p, &label, false, 140.0) {
                        self.settings_service_action(&label, ui.ctx());
                    }
                }
            });
        });
    }

    fn settings_service_action(&mut self, label: &str, ctx: &egui::Context) {
        match label {
            "Экспорт настроек" => {
                if let Some(path) = native_dialogs::pick_save_file(label, SETTINGS_FILE, "JSON\0*.json\0", None) {
                    match write_json_file(&path, &self.settings) {
                        Ok(()) => self.toast("Настройки экспортированы", path, ToastKind::Success),
                        Err(err) => self.toast("Ошибка экспорта", err, ToastKind::Error),
                    }
                }
            }
            "Импорт настроек" => {
                if let Some(path) = native_dialogs::pick_open_file(label, "JSON\0*.json\0", None) {
                    match read_json_file(&path) {
                        Ok(data) => {
                            if let Some(map) = data.get("prefs").and_then(Value::as_object) {
                                self.prefs = preferences::normalize_preferences(
                                    map.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
                                );
                            }
                            self.pref_entries = self
                                .prefs
                                .iter()
                                .map(|(key, value)| (key.clone(), pref_value_text(value)))
                                .collect();
                            let name = data
                                .get("theme_name")
                                .and_then(Value::as_str)
                                .filter(|name| theme::THEME_NAMES.contains(name))
                                .unwrap_or(&self.theme_name)
                                .to_string();
                            let mode = normalized_theme_mode(
                                data.get("theme_mode").and_then(Value::as_str).unwrap_or(&self.theme_mode),
                            );
                            let custom = parse_palette(data.get("theme_custom"))
                                .unwrap_or_else(|| self.theme_custom.clone());
                            self.apply_theme(&name, Some(&mode), Some(&custom), false, ctx);
                            self.apply_preferences(None);
                            self.persist();
                            self.toast("Настройки импортированы", "Пути игры не изменены", ToastKind::Success);
                        }
                        Err(err) => self.toast("Ошибка импорта", err, ToastKind::Error),
                    }
                }
            }
            "Сбросить настройки" => {
                if native_dialogs::confirm("Сброс", "Вернуть настройки интерфейса к значениям по умолчанию?") {
                    self.prefs = preferences::defaults();
                    self.pref_entries = self
                        .prefs
                        .iter()
                        .map(|(key, value)| (key.clone(), pref_value_text(value)))
                        .collect();
                    self.apply_preferences(None);
                    self.persist();
                    self.toast("Настройки сброшены", "Пути и тема сохранены", ToastKind::Success);
                }
            }
            "Экспорт темы" => {
                if let Some(path) = native_dialogs::pick_save_file(label, THEME_FILE, "JSON\0*.json\0", None) {
                    let payload = json!({
                        "theme_name": self.theme_name,
                        "theme_custom": self.theme_custom,
                        "theme_mode": self.theme_mode,
                        "palette": self.palette,
                    });
                    match write_json_file(&path, &payload) {
                        Ok(()) => self.toast("Тема экспортирована", path, ToastKind::Success),
                        Err(err) => self.toast("Ошибка экспорта", err, ToastKind::Error),
                    }
                }
            }
            "Импорт темы" => {
                if let Some(path) = native_dialogs::pick_open_file(label, "JSON\0*.json\0", None) {
                    match read_json_file(&path) {
                        Ok(data) => {
                            let name = data
                                .get("theme_name")
                                .and_then(Value::as_str)
                                .unwrap_or(&self.theme_name)
                                .to_string();
                            let mode = normalized_theme_mode(
                                data.get("theme_mode").and_then(Value::as_str).unwrap_or(&self.theme_mode),
                            );
                            let custom = parse_palette(
                                data.get("theme_custom").or_else(|| data.get("palette")),
                            )
                            .unwrap_or_default();
                            self.apply_theme(&name, Some(&mode), Some(&custom), true, ctx);
                        }
                        Err(err) => self.toast("Ошибка импорта темы", err, ToastKind::Error),
                    }
                }
            }
            "Очистить недавние" => {
                if native_dialogs::confirm(
                    "Очистка",
                    "Удалить список недавних сохранений? Сами файлы не трогаются.",
                ) {
                    self.recent_saves.clear();
                    self.persist();
                    self.toast("Список очищен", "Файлы сохранений на месте", ToastKind::Success);
                }
            }
            "Папка логов" => {
                let path = self.docs_path.clone();
                if Path::new(&path).is_dir() {
                    if !native_dialogs::open_url(&path) {
                        self.toast("Не удалось открыть", path, ToastKind::Warn);
                    }
                } else {
                    self.toast("Папка не найдена", "Укажите папку игры", ToastKind::Warn);
                }
            }
            "game.crash.txt" => {
                let crash = Path::new(&self.docs_path).join("game.crash.txt");
                if crash.exists() {
                    if !native_dialogs::open_url(&crash.to_string_lossy()) {
                        self.toast("Не удалось открыть", crash.to_string_lossy(), ToastKind::Warn);
                    }
                } else {
                    self.toast("game.crash.txt не найден", "Краша не было — это хорошо", ToastKind::Info);
                }
            }
            "Архив профиля" => {
                if self.profile_path.is_empty() || !Path::new(&self.profile_path).is_dir() {
                    self.toast("Профиль не выбран", "Выберите профиль", ToastKind::Warn);
                } else {
                    let source = self.profile_path.clone();
                    let game = self.game.clone();
                    self.dispatch_heavy("Архив профиля", move || {
                        archive_profile(Path::new(&source), &game)
                    });
                }
            }
            "Свои города" => {
                let path = custom_cities_file();
                let result = (|| -> Result<(), String> {
                    ensure_custom_cities(&path)?;
                    if !native_dialogs::open_url(&path.to_string_lossy()) {
                        return Err("Не удалось открыть файл".into());
                    }
                    Ok(())
                })();
                match result {
                    Ok(()) => self.toast("Файл городов", "Измените список и включите настройку", ToastKind::Info),
                    Err(err) => self.toast("Ошибка", err, ToastKind::Error),
                }
            }
            "Бэкапы" => {
                let folder = home_documents().join(".ets2_toolset").join("backups");
                match fs::create_dir_all(&folder)
                    .map_err(|err| err.to_string())
                    .and_then(|_| {
                        if native_dialogs::open_url(&folder.to_string_lossy()) {
                            Ok(())
                        } else {
                            Err("Не удалось открыть папку".into())
                        }
                    }) {
                    Ok(()) => {}
                    Err(err) => self.toast("Папка бэкапов", err, ToastKind::Warn),
                }
            }
            "Очистить кэш" => {
                self.catalog_models.clear();
                self.buy_plan = None;
                self.single_plan = None;
                self.map_details.clear();
                self.map_details_key.clear();
                self.map_reference.clear();
                self.map_source.clear();
                self.map_reference_cache.clear();
                self.map_details_cache.clear();
                self.map_details_toast = false;
                self.toast("Кэш очищен", "Данные будут перечитаны заново", ToastKind::Success);
            }
            _ => {}
        }
    }

    fn ui_route(&mut self, ctx: &egui::Context) {
        if !self.route.open {
            return;
        }
        let id = egui::ViewportId::from_hash_of("route_overlay");
        let builder = egui::ViewportBuilder::default()
            .with_title("Маршруты")
            .with_position(egui::pos2(60.0, 60.0))
            .with_inner_size(egui::vec2(540.0, 380.0))
            .with_window_level(egui::WindowLevel::AlwaysOnTop);
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            if ui.input(|input| input.viewport().close_requested()) {
                self.route.open = false;
            }
            self.route_ui_contents(ui);
        });
    }

    fn route_ui_contents(&mut self, ui: &mut egui::Ui) {
        let p = self.palette.clone();
        ui.horizontal(|ui| {
            for (index, label) in ["Рандом", "Откуда → Куда"].iter().enumerate() {
                if ctk::tab_button(ui, &p, label, self.route.tab == index) {
                    self.route.tab = index;
                }
            }
        });
        ui.separator();
        if self.route.tab == 0 {
            ui.label(
                egui::RichText::new(&self.route.route)
                    .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                    .size(22.0)
                    .strong(),
            );
            ctk::label(ui, &p, &self.route.hint, 11.0, true);
            ctk::label(ui, &p, &self.route.history, 9.0, true);
            if ctk::button(ui, &p, "Новый маршрут", false, 180.0) {
                self.random_route();
            }
            ctk::section(ui, &p, "НАСТРОЙКИ РАНДОМА", |ui| {
                ctk::checkbox(ui, &p, &mut self.route.big_cities, "Только крупные города");
                ctk::checkbox(
                    ui,
                    &p,
                    &mut self.route.no_repeat,
                    "Без повторов в одном маршруте",
                );
                let choices = ["2 города", "3 города", "4 города"];
                let mut selected = route_count_label(self.route.count).to_string();
                if ctk::combo(ui, &p, "route_count", &mut selected, &choices, "") {
                    self.route.count = selected
                        .chars()
                        .next()
                        .and_then(|c| c.to_digit(10))
                        .unwrap_or(2) as usize;
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.set_min_width(460.0);
                ctk::label(ui, &p, "Откуда", 10.0, true);
                ctk::combo(
                    ui,
                    &p,
                    "route_from",
                    &mut self.route.from,
                    &self.route.cities,
                    "",
                );
            });
            ui.horizontal(|ui| {
                ui.set_min_width(460.0);
                ctk::label(ui, &p, "Куда", 10.0, true);
                ctk::combo(
                    ui,
                    &p,
                    "route_to",
                    &mut self.route.to,
                    &self.route.cities,
                    "",
                );
            });
            ctk::label(ui, &p, &self.route.manual_result, 13.0, false);
            if ctk::button(ui, &p, "Показать маршрут", false, 180.0) {
                self.manual_route();
            }
        }
        ctk::separator(ui, &p);
        ui.label(
            egui::RichText::new("ГОРЯЧАЯ КЛАВИША")
                .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                .size(9.0),
        );
        if ctk::combo(
            ui,
            &p,
            "route_hotkey",
            &mut self.route.hotkey,
            &HOTKEY_PRESETS,
            "",
        ) {
            self.hotkey_index
                .store(hotkey_preset_index(&self.route.hotkey), Ordering::Relaxed);
        }
        if ctk::combo(
            ui,
            &p,
            "route_game",
            &mut self.route.game,
            &["ETS2", "ATS"],
            "",
        ) {
            let game = self.route.game.clone();
            self.set_route_game(&game);
        }
        if ctk::button(ui, &p, "Закрыть", false, 80.0) {
            self.route.open = false;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn load_custom_cities(&mut self) {
        if !Self::pref_bool(&self.prefs, "overlay_custom_cities") {
            return;
        }
        if let Some(cities) = read_custom_cities() {
            self.route.custom_cities = true;
            self.route.cities = cities;
        }
    }

    fn set_route_game(&mut self, value: &str) {
        self.route.game = value.to_string();
        if !self.route.custom_cities {
            self.route.cities = default_cities(route_game_key(&self.route.game));
        }
        let first = self.route.cities.first().cloned().unwrap_or_default();
        self.route.from = first.clone();
        self.route.to = first;
    }

    fn random_route(&mut self) {
        let game_key = route_game_key(&self.route.game);
        let mut pool = self.route.cities.clone();
        if pool.len() < 2 {
            pool = default_cities(game_key);
        }
        if self.route.big_cities {
            pool.truncate(12);
        }
        if pool.len() < 2 {
            pool = default_cities(game_key);
        }
        let count = self.route.count.clamp(2, 4).min(pool.len());
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos() as u64)
            .unwrap_or_else(|_| 0x9e37_79b9_7f4a_7c15);
        seed ^= self.route.route.len() as u64;
        let mut picks = Vec::with_capacity(count);
        if self.route.no_repeat {
            let mut indices: Vec<usize> = (0..pool.len()).collect();
            for _ in 0..count {
                let at = (next_random(&mut seed) as usize) % indices.len();
                picks.push(pool[indices.remove(at)].clone());
            }
        } else {
            for _ in 0..count {
                let at = (next_random(&mut seed) as usize) % pool.len();
                picks.push(pool[at].clone());
            }
        }
        self.route.route = picks.join(" → ");
        self.route.hint = format!(
            "{} перехода · {}",
            picks.len().saturating_sub(1),
            game_key.to_uppercase()
        );
        self.remember_route(&self.route.route.clone());
    }

    fn remember_route(&mut self, route: &str) {
        if !Self::pref_bool(&self.prefs, "overlay_history") || route.is_empty() {
            return;
        }
        let mut history: Vec<String> = self
            .route
            .history
            .trim_start_matches("Недавние: ")
            .split(" · ")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect();
        history.insert(0, route.to_string());
        history.truncate(5);
        self.route.history = format!("Недавние: {}", history.join(" · "));
    }

    fn manual_route(&mut self) {
        let route = if self.route.from.is_empty() || self.route.to.is_empty() {
            String::new()
        } else {
            format!("{} → {}", self.route.from, self.route.to)
        };
        self.route.manual_result = if route.is_empty() {
            "Введите города".into()
        } else {
            route.clone()
        };
        self.remember_route(&route);
    }

    fn ui_dialogs(&mut self, ctx: &egui::Context) {
        let p = self.palette.clone();
        if self.dlc_open {
            let dlc = self.dlc_progress.lock().unwrap().clone();
            let mut open = true;
            egui::Window::new("DLC · загрузчик")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -24.0))
                .default_width(520.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ctk::label(ui, &p, "Версия DLC", 10.0, true);
                        ui.label(
                            RichText::new(if dlc.version.is_empty() { "—" } else { &dlc.version })
                                .color(ctk::text_color(&p, false))
                                .size(13.0)
                                .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if dlc.busy {
                                ui.label(RichText::new("ЗАГРУЗКА…").color(ctk::accent(&p)).size(10.0));
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ctk::button(
                            ui,
                            &p,
                            if dlc.busy { "Загрузка…" } else { "Скачать DLC" },
                            true,
                            150.0,
                        ) && !dlc.busy
                        {
                            self.start_dlc_download();
                        }
                        if ctk::button(ui, &p, "Очистить загрузки", false, 150.0) && !dlc.busy {
                            match dlc_manager::cleanup_downloads(&self.docs_path) {
                                Ok((count, bytes)) => {
                                    self.dlc_progress.lock().unwrap().push(format!(
                                        "Очищено файлов загрузки: {count} ({:.1} МБ)",
                                        bytes as f64 / 1024.0 / 1024.0
                                    ));
                                }
                                Err(error) => {
                                    self.dlc_progress
                                        .lock()
                                        .unwrap()
                                        .push(format!("Ошибка очистки: {error}"));
                                }
                            }
                        }
                    });
                    ui.add_space(10.0);
                    let ratio = if dlc.total > 0 {
                        dlc.downloaded as f32 / dlc.total as f32
                    } else if dlc.busy {
                        0.0
                    } else if dlc.ok {
                        1.0
                    } else {
                        0.0
                    };
                    ui.add(egui::ProgressBar::new(ratio.clamp(0.0, 1.0)).desired_width(480.0));
                    let mb = |v: u64| format!("{:.1} МБ", v as f64 / 1024.0 / 1024.0);
                    let done = mb(dlc.downloaded);
                    let all = mb(dlc.total);
                    let speed = if dlc.speed > 0.0 {
                        format!("{:.1} МБ/с", dlc.speed / 1024.0 / 1024.0)
                    } else {
                        "—".to_string()
                    };
                    let left = if dlc.total > dlc.downloaded {
                        mb(dlc.total - dlc.downloaded)
                    } else {
                        "0 МБ".to_string()
                    };
                    let eta = if dlc.eta_secs > 0.0 {
                        format!("{:.0} сек", dlc.eta_secs)
                    } else {
                        "—".to_string()
                    };
                    ctk::label(
                        ui,
                        &p,
                        format!("{done}/{all} · {speed} · осталось {left} · ~{eta}"),
                        10.0,
                        true,
                    );
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        for line in &dlc.log {
                            ctk::label(ui, &p, line, 10.0, true);
                        }
                    });
                });
            if !open {
                self.dlc_open = false;
            }
        }
        if self.pending_edit.is_some() {
            let title = self.pending_edit.as_ref().map(|e| e.title.clone()).unwrap_or_default();
            let message = format!(
                "Применить «{title}» к сохранению?\nБэкап будет создан автоматически."
            );
            let mut open = true;
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Подтверждение")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ctk::label(ui, &p, message, 12.0, false);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ctk::button(ui, &p, "Да", true, 90.0) {
                            confirm = true;
                        }
                        if ctk::button(ui, &p, "Нет", false, 90.0) {
                            cancel = true;
                        }
                    });
                });
            if cancel || !open {
                self.pending_edit = None;
            } else if confirm {
                if let Some(edit) = self.pending_edit.take() {
                    self.commit_save_edit(edit.title, edit.edit);
                }
            }
        }
        if let Some(index) = self.pending_mod_delete {
            let name = self
                .mods
                .get(index)
                .map(|row| row.name.clone())
                .unwrap_or_default();
            let message = format!(
                "Удалить мод «{name}» с диска?\nФайл будет безвозвратно удалён, а запись убрана из активных модов профиля."
            );
            let mut open = true;
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Удалить мод")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ctk::label(ui, &p, message, 12.0, false);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ctk::button(ui, &p, "Удалить", true, 100.0) {
                            confirm = true;
                        }
                        if ctk::button(ui, &p, "Отмена", false, 100.0) {
                            cancel = true;
                        }
                    });
                });
            if cancel || !open {
                self.pending_mod_delete = None;
            } else if confirm {
                self.pending_mod_delete = None;
                self.delete_mod(index);
            }
        }
        if let Some(report) = self.report_modal.clone() {
            let mut open = true;
            egui::Window::new(self.report_title.clone())
                .open(&mut open)
                .resizable(true)
                .default_width(560.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(500.0)
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(report)
                                    .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                    .size(11.0),
                            );
                        });
                    if ctk::button(ui, &p, "Закрыть", false, 100.0) {
                        self.report_modal = None;
                    }
                });
            if !open {
                self.report_modal = None;
            }
        }
        if self.mod_import_open {
            let mut open = true;
            let mut apply = false;
            let mut cancel = false;
            let mut toggle = false;
            let matches = self.mod_import_matches.clone();
            let unmatched = self.mod_import_unmatched.clone();
            let source = self.mod_import_source.clone();
            let allow_reverse = self.mod_import_allow_reverse;
            let reverse = self.mod_import_reverse;
            let found = matches.iter().filter(|(_, entry, _)| entry.is_some()).count();
            let count = format!(
                "Найдено модов: {found} из {}. Порядок: {}.",
                matches.len(),
                if reverse { "снизу вверх" } else { "сверху вниз" }
            );
            egui::Window::new("Импорт порядка модов")
                .open(&mut open)
                .resizable(true)
                .default_width(700.0)
                .default_height(560.0)
                .show(ctx, |ui| {
                    ctk::section(ui, &p, "", |ui| {
                        ui.label(
                            RichText::new(format!("Распознано: {source}"))
                                .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                .size(15.0)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(count)
                                .color(ctk::fill(&p, "MUTED", "#8A8A99"))
                                .size(11.0),
                        );
                        if allow_reverse {
                            ui.label(
                                RichText::new("НАПРАВЛЕНИЕ ЧТЕНИЯ")
                                    .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                                    .size(9.0),
                            );
                            let direction = if reverse {
                                "⇅  снизу вверх"
                            } else {
                                "⇅  сверху вниз"
                            };
                            if ctk::sized_button(
                                ui,
                                direction,
                                ctk::fill(&p, "ACCENT_SOFT", "#5C5C69"),
                                ctk::fill(&p, "TEXT", "#F4F4F7"),
                                160.0,
                                28.0,
                                9.0,
                                false,
                            ) {
                                toggle = true;
                            }
                        }
                    });
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for (index, (name, entry, score)) in matches.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{:02}", index + 1))
                                            .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                                            .size(11.0)
                                            .monospace(),
                                    );
                                    let shown: String = name.chars().take(62).collect();
                                    ui.label(
                                        RichText::new(shown)
                                            .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                            .size(11.0),
                                    );
                                    ui.label(
                                        RichText::new("→")
                                            .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                                            .size(12.0),
                                    );
                                    let (text, color) = if let Some(entry) = entry {
                                        let short: String = entry.name.chars().take(52).collect();
                                        (
                                            format!("{short}  ({}%)", (*score * 100.0) as u32),
                                            if *score > 0.75 {
                                                ctk::fill(&p, "SUCCESS", "#2DD4A0")
                                            } else {
                                                ctk::fill(&p, "WARN", "#F5B942")
                                            },
                                        )
                                    } else {
                                        (
                                            "не найден среди установленных".to_string(),
                                            ctk::fill(&p, "DANGER", "#FB7185"),
                                        )
                                    };
                                    ui.label(RichText::new(text).color(color).size(10.0));
                                });
                            }
                        });
                    if !unmatched.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "Остальные {} активных модов останутся внизу списка.",
                                unmatched.len()
                            ))
                            .color(ctk::fill(&p, "FAINT", "#5C5C69"))
                            .size(10.0),
                        );
                    }
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if ctk::sized_button(
                                ui,
                                "✓  Применить",
                                ctk::fill(&p, "SUCCESS", "#2DD4A0"),
                                ctk::fill(&p, "TEXT", "#F4F4F7"),
                                140.0,
                                36.0,
                                11.0,
                                true,
                            ) {
                                apply = true;
                            }
                            if ctk::sized_button(
                                ui,
                                "Отмена",
                                ctk::fill(&p, "SURFACE_HI", "#1B1B22"),
                                ctk::fill(&p, "TEXT", "#F4F4F7"),
                                100.0,
                                36.0,
                                11.0,
                                false,
                            ) {
                                cancel = true;
                            }
                        },
                    );
                });
            if toggle {
                self.toggle_import_direction();
            }
            if apply {
                self.apply_mod_import();
            }
            if cancel || !open {
                self.mod_import_open = false;
            }
        }
        if self.easter_overlay {
            let rect = ctx.content_rect();
            let mut close = false;
            egui::Area::new(egui::Id::unique("easter_overlay"))
                .fixed_pos(rect.min)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    ui.set_min_size(rect.size());
                    ui.painter().rect_filled(
                        rect,
                        0.0,
                        egui::Color32::from_hex("#050507").unwrap(),
                    );
                    if ui
                        .interact(rect, ui.scope_id().with("backdrop"), egui::Sense::click())
                        .clicked()
                    {
                        close = true;
                    }
                    let picture_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.center().x, rect.top() + rect.height() * 0.46),
                        egui::vec2(322.0, 700.0),
                    );
                    let picture = ui.put(
                        picture_rect,
                        egui::Image::new(egui::include_image!("../../assets/easter_4308_big.png"))
                            .fit_to_exact_size(egui::vec2(322.0, 700.0))
                            .sense(egui::Sense::click()),
                    );
                    if picture.clicked() {
                        close = true;
                    }
                    let title_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.center().x, rect.top() + rect.height() * 0.9),
                        egui::vec2(rect.width(), 40.0),
                    );
                    let title = ui.put(
                        title_rect,
                        egui::Label::new(
                            egui::RichText::new("Эт моя баба))))")
                                .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                .size(26.0)
                                .strong(),
                        )
                        .sense(egui::Sense::click()),
                    );
                    if title.clicked() {
                        close = true;
                    }
                    let close_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.right() - 62.0, rect.top() + 24.0),
                        egui::vec2(38.0, 38.0),
                    );
                    let button = ui.put(
                        close_rect,
                        egui::Button::new(
                            egui::RichText::new("×")
                                .color(ctk::fill(&p, "TEXT", "#F4F4F7"))
                                .size(20.0),
                        )
                        .fill(ctk::fill(&p, "SURFACE_HI", "#1B1B22"))
                        .corner_radius(19.0)
                        .min_size(egui::vec2(38.0, 38.0)),
                    );
                    if button.clicked() {
                        close = true;
                    }
                });
            if close {
                self.easter_overlay = false;
            }
        }
        if let Some(toast) = self.toast.clone() {
            let elapsed = toast.started.elapsed().as_millis() as u64;
            let lifetime = Self::pref_int(&self.prefs, "toast_ms")
                .clamp(1200, 20_000)
                .max(1200) as u64;
            let animations = self.animations_enabled && !Self::pref_bool(&self.prefs, "reduce_motion");
            let slide = toast_slide(elapsed, lifetime, animations);
            let visible = if animations { lifetime + 260 } else { lifetime };
            let toast_title = toast_display_text(&toast.title);
            let toast_message = toast_display_text(&toast.message);
            let height = toast_height(&ctx, &toast);
            if elapsed < visible {
                let (color, tone) = match toast.kind {
                    ToastKind::Info => (ctk::accent(&p), "accent"),
                    ToastKind::Success => (ctk::fill(&p, "SUCCESS", "#34E0A8"), "success"),
                    ToastKind::Warn => (ctk::fill(&p, "WARN", "#FFC94D"), "warn"),
                    ToastKind::Error => (ctk::fill(&p, "DANGER", "#FF7A95"), "danger"),
                };
                let symbol = toast.kind.symbol();
                let top = Self::pref_bool(&self.prefs, "toast_top");
                let anchor = if top {
                    egui::Align2::RIGHT_TOP
                } else {
                    egui::Align2::RIGHT_BOTTOM
                };
                let x = toast_offset_x(slide);
                let y = if top { 26.0 } else { -26.0 };
                // Derive the painted area from the anchor and the final size,
                // not from `ui.max_rect()`: the latter can still describe the
                // previous frame's height while egui applies `fixed_size`,
                // leaving the lower corners of the frame unfilled.
                let screen = ctx.content_rect();
                let right = screen.right() + x;
                let edge = if top { screen.top() + y } else { screen.bottom() + y };
                let (min_y, max_y) = if top {
                    (edge, edge + height)
                } else {
                    (edge - height, edge)
                };
                let frame_rect = egui::Rect::from_min_max(
                    egui::pos2(right - 400.0, min_y),
                    egui::pos2(right, max_y),
                );
                egui::Window::new("toast")
                    .title_bar(false)
                    .resizable(false)
                    .collapsible(false)
                    // The slide starts off-screen by design; egui's default
                    // screen clamping fought the animation and pinned the
                    // window to the edge while the text kept moving.
                    .constrain(false)
                    .anchor(anchor, egui::vec2(x, y))
                    // A fixed outer size stops egui from growing the window
                    // after the content is measured, which used to move the
                    // real bottom edge below the border painted in the closure.
                    .fixed_size(egui::vec2(400.0, height))
                    .frame(
                        egui::Frame::new()
                            // Match the gradient's top colour so the frame
                            // margin does not read as an empty strip above
                            // the title.
                            .fill(ctk::lighten(ctk::surface(&p), 0.07))
                            .stroke(egui::Stroke::new(1.0, ctk::with_alpha(color, 110)))
                            .corner_radius(18.0)
                            // No vertical frame margin: the painted card fills
                            // the whole frame, padding is added inside instead.
                            .inner_margin(egui::Margin {
                                left: 16,
                                right: 16,
                                top: 0,
                                bottom: 0,
                            }),
                    )
                    .show(ctx, |ui| {
                        // Paint the whole frame footprint, then clip every
                        // subsequent widget/glow to that exact rectangle so
                        // nothing can leak past the rounded border.
                        let card = frame_rect;
                        ui.set_clip_rect(card.shrink(1.0));
                        ui.add_space(16.0);
                        ctk::paint_gradient(
                            ui.painter(),
                            card,
                            18.0,
                            ctk::lighten(ctk::surface(&p), 0.07),
                            ctk::darken(ctk::surface(&p), 0.16),
                        );
                        ui.horizontal(|ui| {
                            let badge = egui::Rect::from_min_size(
                                ui.cursor().min,
                                egui::vec2(TOAST_BADGE, TOAST_BADGE),
                            );
                            ctk::paint_glow(ui.painter(), badge, 10.0, color, 3, 24);
                            ctk::paint_gradient(
                                ui.painter(),
                                badge,
                                10.0,
                                ctk::with_alpha(color, 80),
                                ctk::with_alpha(color, 30),
                            );
                            ui.painter().text(
                                badge.center(),
                                egui::Align2::CENTER_CENTER,
                                symbol,
                                egui::FontId::new(16.0, egui::FontFamily::Proportional),
                                ctk::lighten(color, 0.45),
                            );
                            ui.add_space(TOAST_BADGE);
                            ui.add_space(TOAST_GAP);
                            // Title sits next to the badge; the message gets
                            // the full inner width below, so long paths wrap
                            // into fewer rows instead of squeezing into a
                            // narrow column.
                            ui.vertical(|ui| {
                                ui.set_max_width(TOAST_TITLE_WIDTH);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&toast_title)
                                            .color(ctk::text_color(&p, false))
                                            .size(13.5)
                                            .strong(),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Wrap),
                                );
                            });
                        });
                        // The badge is painted, not allocated, so clear its
                        // lower edge before starting the full-width message.
                        ui.add_space((TOAST_BADGE - 18.0).max(0.0));
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            ui.set_max_width(TOAST_MESSAGE_WIDTH);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&toast_message)
                                        .color(ctk::text_color(&p, true))
                                        .size(11.5),
                                )
                                .wrap_mode(egui::TextWrapMode::Wrap),
                            );
                        });
                        // Stretch the remaining inner height so the progress
                        // bar sits on the lower frame instead of leaving an
                        // empty strip underneath the text.
                        let remaining = (ui.available_height() - 3.0 - 16.0).max(0.0);
                        ui.add_space(remaining);
                        ctk::progress(ui, &p, toast.progress.clamp(0.0, 1.0), tone, 3.0);
                    });
            }
        }
    }

    /// Compact dashboard strip shared by the busiest page.  It uses real data
    /// from the loaded profile and gives the new card/progress primitives a
    /// visible home instead of leaving them as unused library code.
    fn ui_overview_strip(&self, ui: &mut egui::Ui, p: &BTreeMap<String, String>) {
        let total = self.mods.len();
        let active = self.mods.iter().filter(|row| row.active).count();
        let conflicts = self.mods.iter().filter(|row| row.has_conflict).count();
        let ratio = if total == 0 { 0.0 } else { active as f32 / total as f32 };
        let profile = self
            .profiles
            .iter()
            .find(|(id, _)| *id == self.selected_profile)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| self.selected_profile.clone());
        let gap = 14.0_f32;
        let width = ((ui.available_width() - gap * 3.0) / 4.0).max(120.0);
        ui.horizontal(|ui| {
            ctk::stat_card(
                ui,
                p,
                "Всего модов",
                &total.to_string(),
                "в выбранном профиле",
                "accent",
                width,
            );
            ctk::stat_card(
                ui,
                p,
                "Активно",
                &active.to_string(),
                &format!("{:.0}% от списка", ratio * 100.0),
                "success",
                width,
            );
            ctk::stat_card(
                ui,
                p,
                "Конфликты",
                &conflicts.to_string(),
                if conflicts == 0 {
                    "порядок корректен"
                } else {
                    "нужна проверка"
                },
                if conflicts == 0 { "success" } else { "danger" },
                width,
            );
            ctk::stat_card(
                ui,
                p,
                "Платформа",
                &self.game_label(),
                &profile,
                "accent",
                width,
            );
        });
        ui.add_space(12.0);
        ctk::progress(ui, p, ratio, "accent", 4.0);
        ui.add_space(18.0);
    }

    fn ui_page(&mut self, ui: &mut egui::Ui) {
        let t = (self.nav_changed.elapsed().as_secs_f32() / 0.26).clamp(0.0, 1.0);
        let alpha = if Self::pref_bool(&self.prefs, "reduce_motion") {
            1.0
        } else {
            ease_out_cubic(t)
        };
        ui.set_opacity(alpha);
        match self.tab {
            0 => self.tab_mods(ui),
            1 => self.tab_repair(ui),
            2 => self.tab_trailers(ui),
            3 => self.tab_plugins(ui),
            4 => self.tab_tuner(ui),
            5 => self.tab_alt(ui),
            6 => self.tab_graphics(ui),
            7 => self.tab_features(ui),
            8 => self.tab_easter(ui),
            _ => self.tab_settings(ui),
        }
    }

}



impl eframe::App for ToolsetApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let toast_lifetime = Self::pref_int(&self.prefs, "toast_ms")
            .clamp(1200, 20_000)
            .max(1200) as u64;
        let animations =
            self.animations_enabled && !Self::pref_bool(&self.prefs, "reduce_motion");
        if let Some(toast) = self.toast.as_mut() {
            let elapsed = toast.started.elapsed().as_millis() as u64;
            let t = (elapsed.min(toast_lifetime) as f32 / toast_lifetime as f32).clamp(0.0, 1.0);
            let target = ease_out_cubic(t);
            if !animations {
                // Python's tween() applies 1.0 when animations are disabled.
                toast.progress = 1.0;
            } else if toast.progressed_at.elapsed() >= Duration::from_millis(50) {
                toast.progress = target;
                toast.progressed_at = Instant::now();
            }
            let visible = if animations {
                toast_lifetime + 260
            } else {
                toast_lifetime
            };
            if elapsed >= visible {
                self.toast = None;
            }
        }
        let repaint_after = if self.toast.is_some()
            || self.dlc_progress.lock().unwrap().busy
        {
            Some(Duration::from_millis(16))
        } else {
            None
        };
        if self
            .persist_at
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(250))
        {
            self.persist_at = None;
            self.persist();
        }
        self.drain_heavy();
        while self.hotkey_rx.try_recv().is_ok() {
            self.route.hotkey_pressed = true;
        }
        if self.route.hotkey_pressed {
            self.route.hotkey_pressed = false;
            self.route.open = !self.route.open;
            ctx.request_repaint();
        }
        let topmost = Self::pref_bool(&self.prefs, "always_on_top");
        if self.topmost_applied != Some(topmost) {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if topmost {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }));
            self.topmost_applied = Some(topmost);
        }
        let debounce = Self::pref_int(&self.prefs, "mod_scan_debounce_ms")
            .clamp(0, 2000)
            .max(0) as u64;
        if self.mod_search != self.mod_search_committed
            && self.mod_search_at.elapsed() >= Duration::from_millis(debounce)
        {
            self.mod_search_committed = self.mod_search.clone();
        }
        if Self::pref_bool(&self.prefs, "auto_refresh") {
            let seconds = Self::pref_int(&self.prefs, "refresh_interval_s")
                .clamp(15, 900)
                .max(15) as u64;
            if self.auto_refresh_at.elapsed() >= Duration::from_secs(seconds) {
                self.auto_refresh_at = Instant::now();
                self.queue_snapshot("Автообновление");
            }
        }
        if let Some(delay) = repaint_after {
            ctx.request_repaint_after(delay);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let title = if let Some(label) = self.heavy_busy.clone() {
            format!("{APP_NAME} — {label}")
        } else {
            format!(
                "{} Toolset",
                if self.game == "ats" { "ATS" } else { "ETS2" }
            )
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        if Self::pref_bool(&self.prefs, "keyboard_shortcuts") {
            let mut commands = Vec::new();
            ctx.input(|input| {
                for (index, key) in [
                    egui::Key::Num1,
                    egui::Key::Num2,
                    egui::Key::Num3,
                    egui::Key::Num4,
                    egui::Key::Num5,
                    egui::Key::Num6,
                    egui::Key::Num7,
                    egui::Key::Num8,
                    egui::Key::Num9,
                    egui::Key::Num0,
                ]
                .iter()
                .enumerate()
                {
                    if input.modifiers.ctrl && input.key_pressed(*key) {
                        commands.push(index);
                    }
                }
            });
            if let Some(index) = commands.first() {
                self.tab = *index;
            }
        }
        let p = self.palette.clone();
        let backdrop = ui.max_rect();
        let bg = ctk::fill(&p, "BG", "#07070B");
        ui.painter().rect_filled(backdrop, 0.0, bg);
        ctk::paint_gradient(
            ui.painter(),
            backdrop,
            0.0,
            bg,
            ctk::darken(bg, 0.12),
        );
        if !Self::pref_bool(&self.prefs, "hide_glows") {
            // No coloured ambient orbs: they read as a blue slab behind the
            // cards, especially in warm themes.  Only the subtle grid stays.
            let grid = ctk::with_alpha(ctk::border(&p), 16);
            let step = 44.0_f32;
            let mut x = backdrop.left() + step;
            while x < backdrop.right() {
                ui.painter().line_segment(
                    [
                        egui::pos2(x, backdrop.top()),
                        egui::pos2(x, backdrop.bottom()),
                    ],
                    egui::Stroke::new(1.0, grid),
                );
                x += step;
            }
            let mut y = backdrop.top() + step;
            while y < backdrop.bottom() {
                ui.painter().line_segment(
                    [
                        egui::pos2(backdrop.left(), y),
                        egui::pos2(backdrop.right(), y),
                    ],
                    egui::Stroke::new(1.0, grid),
                );
                y += step;
            }
        }
        egui::Panel::left("sidebar")
            .default_size(252.0)
            .resizable(false)
            .show_separator_line(false)
            .show(ui, |ui| self.ui_sidebar(ui));
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            self.ui_header(ui);
            egui::ScrollArea::vertical()
                .id_salt("pages")
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(600.0));
                    self.ui_page(ui);
                    ui.add_space(40.0);
                });
        });
        self.ui_route(&ctx);
        self.ui_dialogs(&ctx);
    }
}

// ─── helpers ─────────────────────────────────────────────────────────────────

/// Python status bar clock: `%H:%M:%S  %d.%m`.
fn clock_text() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let (_year, month, day) = civil_from_days(days);
    format!(
        "{:02}:{:02}:{:02}  {:02}.{:02}",
        day_secs / 3600,
        (day_secs / 60) % 60,
        day_secs % 60,
        day,
        month
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// Shared live/prefill formatter.  Space is the normal separator: commas were
/// the old default and are still accepted when parsing, but never produced in
/// the UI.  A regular space keeps copy/paste and search behaving predictably.
fn money_format_value(amount: i64, format: &str) -> String {
    match format {
        "raw" => amount.to_string(),
        _ => grouped_number(amount).replace(',', " "),
    }
}

/// Pure prefill calculation behind the quick money buttons.  It never writes
/// to disk: the caller only formats the returned value into the entry widget.
fn money_preset_value(entry: &str, save_text: &str, mode: &str, amount: i64) -> Option<i64> {
    let base = save_tools::parse_money_input(entry)
        .unwrap_or_else(|| save_tools::read_money(save_text));
    save_tools::money_preset(base, mode, amount)
}

fn grouped_number(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if negative {
        out.push('-');
    }
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Split `1 000кк` into (`1 000`, `кк`).  Only the exact trailing money
/// suffix is separated; it is re-appended unchanged after grouping.
fn split_money_suffix(text: &str) -> (&str, &str) {
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        if matches!(ch, 'k' | 'K' | 'к' | 'К' | 'm' | 'M' | 'м' | 'М') {
            start = index;
        } else {
            break;
        }
    }
    if start == text.len() {
        (text, "")
    } else {
        (&text[..start], &text[start..])
    }
}

/// Group the numeric part of a money entry.  `None` means "leave the field
/// alone", which covers empty input, malformed text and values too large for
/// `i64` — none of those may be silently converted to `0`.
fn group_money_body(body: &str, format: &str) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    let (integer, fraction) = match body.split_once('.') {
        Some((integer, fraction)) => {
            if fraction.is_empty() || !fraction.chars().all(|ch| ch.is_ascii_digit()) {
                return None;
            }
            (integer, Some(fraction))
        }
        None => (body, None),
    };
    if integer
        .chars()
        .any(|ch| !ch.is_ascii_digit() && !matches!(ch, ' ' | '\u{a0}' | '\'' | ','))
    {
        return None;
    }

    // Legacy comma groups (`1,000`) are converted to spaces in the field.
    // A lone comma (`2,5`) stays a decimal separator and is left alone.
    if integer.contains(',') {
        let compact: String = integer
            .chars()
            .filter(|ch| ch.is_ascii_digit() || *ch == ',')
            .collect();
        let groups: Vec<&str> = compact.split(',').collect();
        if groups.len() < 2
            || groups[0].is_empty()
            || groups[0].len() > 3
            || groups[1..].iter().any(|group| group.len() != 3)
            || groups.iter().any(|group| !group.chars().all(|ch| ch.is_ascii_digit()))
        {
            return None;
        }
    }

    let digits: String = integer.chars().filter(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let value = digits.parse::<i64>().ok()?;
    let grouped = money_format_value(value, format);
    Some(match fraction {
        Some(fraction) => format!("{grouped}.{fraction}"),
        None => grouped,
    })
}

/// Group integer fields (level/experience) with plain spaces while typing.
/// Anything that is not a whole number is returned untouched so a half-typed
/// value never jumps to zero.
fn normalize_int_entry(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| !ch.is_ascii_digit() && ch != '-' && ch != ' ' && ch != '\u{a0}')
    {
        return text.to_string();
    }
    let compact: String = trimmed
        .chars()
        .filter(|ch| ch.is_ascii_digit() || *ch == '-')
        .collect();
    let Ok(value) = compact.parse::<i64>() else {
        return text.to_string();
    };
    grouped_number(value).replace(',', " ")
}

/// Parse an integer field that may contain the live space separators.
fn parse_int_entry(text: &str) -> Option<i64> {
    let compact: String = text
        .chars()
        .filter(|ch| ch.is_ascii_digit() || *ch == '-')
        .collect();
    if compact.is_empty() || compact == "-" {
        None
    } else {
        compact.parse::<i64>().ok()
    }
}

fn feature_key(key: &str) -> &str {
    match key {
        "drivers_skills" => "drivers_skills_max",
        "adr7" => "skills_adr_only",
        "language_en" => "lang_en",
        "language_ru" => "lang_ru",
        other => other,
    }
}

fn pref_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

/// Per-game executable path.  The old single `game_exe_path` key is only used
/// as a fallback when it visibly belongs to the requested game, so an ETS2
/// path can never leak into ATS (or vice versa).
fn game_exe_path(settings: &Value, game: &str) -> String {
    let key = if game == "ats" {
        "game_exe_path_ats"
    } else {
        "game_exe_path_ets2"
    };
    let stored = settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !stored.is_empty() {
        return stored;
    }
    let legacy = settings
        .get("game_exe_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let lower = legacy.to_lowercase();
    let belongs = if game == "ats" {
        lower.contains("american") || lower.contains("ats")
    } else {
        lower.contains("euro") || lower.contains("ets2")
    };
    if belongs { legacy } else { String::new() }
}

fn settings_path() -> PathBuf {
    if let Ok(path) = env::var("ETS2_TOOLSET_SETTINGS") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let rust_settings = exe_dir.join("app_settings_rust.json");
    if rust_settings.exists() {
        return rust_settings;
    }
    let work_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let repo_settings = work_dir.join("rust_port").join("app_settings.json");
    if repo_settings.exists() {
        return repo_settings;
    }
    rust_settings
}

/// Python `_sync_plugin_dir()` derives the folder from `game_exe_path()` so a
/// user-configured Steam path is honoured; a missing EXE falls back to the
/// classic `PluginManager.detect_dir()` candidates.
fn sha256_file(path: &Path) -> String {
    use sha2::Digest;
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let digest = sha2::Sha256::digest(&bytes);
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
}

fn plugin_paths_for_diagnostics(game: &str, plugin_dir: &str) -> Vec<(String, String, String)> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for code in ["ets2", "ats"] {
        let mut candidates = Vec::new();
        if let Some(dir) = crate::plugin_manager::detect_dir(code) {
            candidates.push(dir);
        }
        if game == code && !plugin_dir.is_empty() {
            candidates.push(PathBuf::from(plugin_dir));
        }
        for dir in candidates {
            let dll = dir.join("CargoControl.dll");
            let key = dll.to_string_lossy().to_lowercase();
            if !seen.insert(key) {
                continue;
            }
            let sha = if dll.is_file() {
                sha256_file(&dll)
            } else {
                String::new()
            };
            entries.push((code.to_uppercase(), dll.to_string_lossy().into_owned(), sha));
        }
    }
    entries
}

fn log_errors_from_docs(docs: &str, limit: usize) -> Vec<String> {
    if docs.is_empty() {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(Path::new(docs).join("game.log.txt")) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    for line in raw.lines() {
        if !line.contains("<ERROR>") && !line.contains("Incompatible mod") {
            continue;
        }
        let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        errors.push(normalized);
        if errors.len() >= limit {
            break;
        }
    }
    errors
}

pub(crate) fn full_discovered_ids(game: &str) -> Vec<String> {
    let key = if game.trim().to_lowercase().starts_with("ats") {
        "ats"
    } else {
        "ets2"
    };
    let packed: &[u8] = if key == "ats" {
        ATS_DISCOVERY
    } else {
        ETS2_DISCOVERY
    };
    let mut decoder = ZlibDecoder::new(packed);
    let mut raw = Vec::new();
    if decoder.read_to_end(&mut raw).is_err() || raw.len() % 8 != 0 {
        return Vec::new();
    }
    raw.chunks_exact(8)
        .map(|chunk| {
            let bytes: [u8; 8] = chunk.try_into().expect("8-byte chunk");
            u64::from_le_bytes(bytes).to_string()
        })
        .collect()
}

fn read_discovered_items(text: &str) -> Vec<String> {
    sii::array_values(text, "discovered_items")
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .collect()
}

#[derive(Default)]
struct MapBreakdown {
    base: usize,
    mods: usize,
    total: usize,
    source: String,
}

fn map_breakdown(
    full_ids: &[String],
    current_ids: &[String],
    reference_items: &[String],
    source_path: &str,
) -> MapBreakdown {
    let trim_set = |values: &[String]| -> HashSet<String> {
        values
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect()
    };
    let base = trim_set(full_ids);
    let current = trim_set(current_ids);
    let local = trim_set(reference_items);
    let mut total = base.clone();
    total.extend(current.iter().cloned());
    total.extend(local.iter().cloned());
    MapBreakdown {
        base: base.len(),
        mods: local.difference(&base).count(),
        total: total.len(),
        source: source_path.trim().to_string(),
    }
}

fn format_map_info(info: &MapBreakdown) -> String {
    format!(
        "Базовая карта: {} · Моды/локальные сохранения: {} · Итого после объединения: {}\nИсточник: {}",
        info.base,
        info.mods,
        info.total,
        if info.source.is_empty() {
            "—".to_string()
        } else {
            info.source.clone()
        }
    )
}

fn discovery_from_save(path: &str) -> Vec<String> {
    let Ok((text, _, _, _)) = load_save_data(Path::new(path)) else {
        return Vec::new();
    };
    read_discovered_items(&text)
}

fn find_map_reference(docs: &str, exclude: &str) -> (Vec<String>, String) {
    let (saves, _) = scan_saves_data(docs, "");
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let mut best_count = 0usize;
    let mut best_path = String::new();
    for path in saves {
        if !exclude.is_empty() && path == exclude {
            continue;
        }
        let items = discovery_from_save(&path);
        if items.len() > best_count {
            best_count = items.len();
            best_path = path.clone();
        }
        for item in items {
            if seen.insert(item.clone()) {
                merged.push(item);
            }
        }
    }
    (merged, best_path)
}

fn log_errors_last10(docs: &str) -> Vec<String> {
    let mut errors = log_errors_from_docs(docs, 50);
    if errors.len() > 10 {
        errors.drain(..errors.len() - 10);
    }
    errors
}

fn py_sys_platform() -> &'static str {
    match env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn py_platform_string() -> String {
    if cfg!(windows) {
        let mut command = Command::new("cmd");
        hide_console(&mut command);
        let version = command
            .args(["/C", "ver"])
            .output()
            .ok()
            .and_then(|output| {
                let text = String::from_utf8_lossy(&output.stdout).into_owned();
                Regex::new(r"Version\s+(\d+\.\d+\.\d+)")
                    .ok()
                    .and_then(|regex| regex.captures(&text).map(|caps| caps[1].to_string()))
            })
            .unwrap_or_else(|| "10.0.0".to_string());
        let parts: Vec<u32> = version
            .split('.')
            .filter_map(|part| part.parse::<u32>().ok())
            .collect();
        let release = match parts.as_slice() {
            [10, _, build] if *build >= 22000 => "11",
            [10, _, _] => "10",
            [6, 3, _] => "8.1",
            [6, 2, _] => "8",
            [6, 1, _] => "7",
            [6, 0, _] => "Vista",
            _ => "10",
        };
        format!("Windows-{release}-{version}-SP0")
    } else if cfg!(target_os = "macos") {
        format!("macOS-{}", env::consts::ARCH)
    } else {
        format!("Linux-{}", env::consts::ARCH)
    }
}

fn py_run_mode() -> &'static str {
    let frozen = env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains("ETS2_Toolset_Rust"))
        })
        .unwrap_or(false);
    if frozen {
        "frozen"
    } else {
        "source"
    }
}

fn diagnostics_report(
    game: &str,
    docs: &str,
    save: &str,
    profile: &str,
    plugin_dir: &str,
    save_text: &str,
    profile_count: usize,
    full_ids: &[String],
    reference: &[String],
    source: &str,
) -> String {
    fn value(text: &str) -> String {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            "—".to_string()
        } else {
            trimmed.to_string()
        }
    }
    let plugins = plugin_paths_for_diagnostics(game, plugin_dir);
    let errors = log_errors_last10(docs);
    let current = read_discovered_items(save_text);
    let map = map_breakdown(full_ids, &current, reference, source);
    let mut lines = vec![
        format!("{APP_NAME} — диагностика"),
        "=".repeat(52),
        format!("Приложение: {APP_NAME}"),
        format!("Версия: {APP_VERSION}"),
        format!("Режим запуска: {}", py_run_mode()),
        format!("ОС: {}", py_platform_string()),
        format!("Платформа: {}", py_sys_platform()),
        format!("Игра: {}", value(game)),
        format!("Путь документации: {}", value(docs)),
        format!("Текущее сохранение: {}", value(save)),
        format!("Текущий профиль: {}", value(profile)),
        String::new(),
        "ПЛАГИНЫ (CargoControl.dll):".to_string(),
    ];
    if plugins.is_empty() {
        lines.push("  не найдены".to_string());
    } else {
        for (code, path, sha) in plugins {
            lines.push(format!("  {code}: {path}"));
            lines.push(format!(
                "    SHA-256: {}",
                if sha.is_empty() {
                    "не найден"
                } else {
                    &sha
                }
            ));
        }
    }
    lines.extend([
        String::new(),
        "КАРТА:".to_string(),
        format!("  Базовая карта: {}", map.base),
        format!("  Моды/локальные сохранения: {}", map.mods),
        format!("  Итого после объединения: {}", map.total),
        format!(
            "  Источник: {}",
            if map.source.is_empty() {
                "—".to_string()
            } else {
                map.source
            }
        ),
        String::new(),
        "game.log.txt (последние ошибки):".to_string(),
    ]);
    if errors.is_empty() {
        lines.push("  ошибок нет".to_string());
    } else {
        lines.extend(errors.into_iter().map(|line| format!("  {line}")));
    }
    lines.push(String::new());
    lines.push(format!("Обнаружено профилей: {profile_count}"));
    format!("{}\n", lines.join("\n"))
}

fn steam_root_from_config(steam: &str) -> Option<PathBuf> {
    let path = Path::new(steam);
    if path.as_os_str().is_empty() {
        return None;
    }
    let parts: Vec<_> = path.components().collect();
    if let Some(index) = parts
        .iter()
        .position(|part| part.as_os_str() == "steamapps")
    {
        let root: PathBuf = parts[..index].iter().collect();
        if root.as_os_str().is_empty() {
            return None;
        }
        return Some(root);
    }
    path.join("steamapps").is_dir().then(|| path.to_path_buf())
}

fn plugin_manager_dir(game: &str, steam: &str) -> String {
    let root = steam_root_from_config(steam);
    if let Some(exe) = paths::game_exe(game, root.as_deref()) {
        if let Some(dir) = exe.parent().map(|path| path.join("plugins")) {
            return dir.to_string_lossy().into_owned();
        }
    }
    crate::plugin_manager::detect_dir(game)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn game_version_for(game: &str, docs: &str) -> String {
    let override_path = (!docs.is_empty()).then(|| PathBuf::from(docs));
    paths::detect_game(game, override_path)
        .exe
        .map(|exe| version_check::exe_version(&exe))
        .unwrap_or_default()
}

fn plugin_scan_data(dir: &str) -> (Vec<GamePlugin>, String) {
    if dir.is_empty() {
        (Vec::new(), "Папка плагинов не найдена".to_string())
    } else {
        crate::plugin_manager::scan_with_error(Some(Path::new(dir)))
    }
}

fn default_gfx_entries() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("r_vsync".into(), "0".into()),
        ("t_limit_fps".into(), "60".into()),
        ("t_locked_fps".into(), "60".into()),
        ("g_fps".into(), "0".into()),
        ("g_traffic".into(), "1.0".into()),
        ("r_buffer_page_size".into(), "10".into()),
    ])
}

fn default_cities(game: &str) -> Vec<String> {
    const ETS2: &[&str] = &[
        "Berlin",
        "Paris",
        "London",
        "Madrid",
        "Rome",
        "Prague",
        "Vienna",
        "Amsterdam",
        "Brussels",
        "Warsaw",
        "Budapest",
        "Milan",
        "Munich",
        "Hamburg",
        "Lyon",
        "Barcelona",
        "Zurich",
        "Copenhagen",
        "Stockholm",
        "Oslo",
        "Helsinki",
        "Istanbul",
        "Bucharest",
        "Sofia",
        "Athens",
        "Lisbon",
        "Dublin",
        "Edinburgh",
        "Krakow",
        "Gdansk",
        "Bremen",
        "Nuremberg",
        "Florence",
        "Venice",
        "Marseille",
        "Toulouse",
        "Lille",
    ];
    const ATS: &[&str] = &[
        "Los Angeles",
        "San Francisco",
        "Las Vegas",
        "Phoenix",
        "Denver",
        "Dallas",
        "Houston",
        "Chicago",
        "Detroit",
        "New York",
        "Boston",
        "Seattle",
        "Portland",
        "Salt Lake City",
        "Albuquerque",
        "El Paso",
        "Kansas City",
        "St. Louis",
        "Memphis",
        "Atlanta",
        "Miami",
        "Orlando",
        "Charlotte",
        "Nashville",
        "Louisville",
        "Columbus",
        "Pittsburgh",
        "Minneapolis",
        "Cheyenne",
        "Billings",
        "Boise",
        "Sacramento",
    ];
    let source = if game == "ats" { ATS } else { ETS2 };
    source.iter().map(|city| (*city).to_string()).collect()
}

fn hotkey_code(part: &str) -> Option<u16> {
    let lower = part.to_ascii_lowercase();
    match lower.as_str() {
        "ctrl" => Some(0x11),
        "shift" => Some(0x10),
        "alt" => Some(0x12),
        key if key.starts_with('f') => {
            let number: u16 = key[1..].parse().ok()?;
            (1..=12).contains(&number).then_some(0x70 + number - 1)
        }
        key if key.len() == 1 => {
            let letter = key.as_bytes()[0];
            (b'a'..=b'z').contains(&letter).then_some(0x41 + (letter - b'a') as u16)
        }
        _ => None,
    }
}

fn hotkey_codes(index: u8) -> Vec<u16> {
    let preset = HOTKEY_PRESETS
        .get(index as usize)
        .copied()
        .unwrap_or(HOTKEY_PRESETS[0]);
    preset
        .split('+')
        .filter_map(hotkey_code)
        .collect()
}

fn route_game_key(value: &str) -> &'static str {
    if value.eq_ignore_ascii_case("ats") {
        "ats"
    } else {
        "ets2"
    }
}

fn next_random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

/// Use the same Windows fonts as the Python customtkinter UI, with egui's
/// bundled Cyrillic fonts as the fallback when the system fonts are absent.
fn install_fonts(ctx: &egui::Context) {
    let fonts = [
        (
            "Segoe UI",
            r"C:\Windows\Fonts\segoeui.ttf",
            egui::FontFamily::Proportional,
        ),
        (
            "Consolas",
            r"C:\Windows\Fonts\consola.ttf",
            egui::FontFamily::Monospace,
        ),
        (
            "Aurora Bold",
            r"C:\Windows\Fonts\segoeuib.ttf",
            egui::FontFamily::Name("Aurora Bold".into()),
        ),
        (
            "Aurora Mono Bold",
            r"C:\Windows\Fonts\consolab.ttf",
            egui::FontFamily::Name("Aurora Mono Bold".into()),
        ),
    ];
    for (name, path, family) in fonts {
        if let Ok(bytes) = fs::read(path) {
            ctx.add_font(egui::FontInsert::new(
                name,
                egui::FontData::from_owned(bytes),
                vec![egui::InsertFontFamily {
                    family,
                    priority: egui::FontPriority::Highest,
                }],
            ));
        }
    }
}

fn apply_visuals(
    ctx: &egui::Context,
    palette: &BTreeMap<String, String>,
    theme_mode: &str,
) {
    ctx.set_theme(match theme_mode {
        "Dark" => egui::ThemePreference::Dark,
        "Light" => egui::ThemePreference::Light,
        _ => egui::ThemePreference::System,
    });
    let dark = matches!(ctx.theme(), egui::Theme::Dark);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let bg = ctk::fill(palette, "BG", "#07070B");
    let surface = ctk::surface(palette);
    let surface_hi = ctk::surface_hi(palette);
    let edge = ctk::border(palette);
    let accent = ctk::accent(palette);
    visuals.panel_fill = bg;
    visuals.window_fill = bg;
    visuals.faint_bg_color = ctk::darken(surface, 0.20);
    visuals.code_bg_color = ctk::darken(surface_hi, 0.25);
    visuals.extreme_bg_color = ctk::darken(surface, 0.30);
    visuals.text_edit_bg_color = Some(ctk::darken(surface, 0.18));
    visuals.widgets.noninteractive.fg_stroke.color = ctk::text_color(palette, true);
    visuals.widgets.inactive.fg_stroke.color = ctk::text_color(palette, false);
    visuals.widgets.hovered.fg_stroke.color = ctk::text_color(palette, false);
    visuals.widgets.active.fg_stroke.color = ctk::text_color(palette, false);
    visuals.widgets.noninteractive.bg_fill = bg;
    visuals.widgets.inactive.bg_fill = surface_hi;
    visuals.widgets.inactive.weak_bg_fill = surface;
    visuals.widgets.hovered.weak_bg_fill = ctk::lighten(surface_hi, 0.10);
    visuals.widgets.hovered.bg_fill = ctk::lighten(surface_hi, 0.10);
    visuals.widgets.active.bg_fill = ctk::darken(surface_hi, 0.05);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, edge);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ctk::with_alpha(accent, 120));
    visuals.widgets.inactive.corner_radius = 11.0.into();
    visuals.widgets.hovered.corner_radius = 11.0.into();
    visuals.widgets.active.corner_radius = 11.0.into();
    visuals.selection.bg_fill = accent;
    visuals.selection.stroke.color = ctk::lighten(accent, 0.35);
    visuals.slider_trailing_fill = true;
    visuals.weak_text_alpha = 0.72;
    visuals.window_shadow.color = egui::Color32::from_black_alpha(150);
    ctx.set_visuals(visuals);
}

fn split_lines_keepends(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            lines.push(&text[start..=i]);
            start = i + 1;
        } else if bytes[i] == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                lines.push(&text[start..=i + 1]);
                start = i + 2;
                i += 1;
            } else {
                lines.push(&text[start..=i]);
                start = i + 1;
            }
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn unit_block(lines: &[&str], start: usize, end: usize) -> String {
    lines
        .iter()
        .skip(start)
        .take(end.saturating_sub(start) + 1)
        .copied()
        .collect()
}

fn field_value(block: &str, key: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?m)^\s*{}\s*:\s*([^\s]+)", regex::escape(key))).ok()?;
    re.captures(block)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim_matches('"').to_string())
}

fn owned_ids(text: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    for key in ["trucks", "cars", "buses", "trailers", "vehicles"] {
        for value in sii::array_values(text, key) {
            let id = value.trim();
            if !id.is_empty() && id != "null" {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

fn pick_vehicle(vehicles: &[Vehicle], previous: Option<String>) -> Option<String> {
    previous
        .filter(|uid| vehicles.iter().any(|vehicle| vehicle.uid == *uid))
        .or_else(|| vehicles.first().map(|vehicle| vehicle.uid.clone()))
}

fn parse_vehicles(text: &str) -> Vec<Vehicle> {
    if text.is_empty() {
        return Vec::new();
    }
    let lines = split_lines_keepends(text);
    let owned = owned_ids(text);
    let mut vehicles = Vec::new();
    for unit in sii::parse_units(text) {
        if unit.unit_type != "vehicle" && unit.unit_type != "trailer" {
            continue;
        }
        if !owned.is_empty() && !owned.contains(&unit.id) {
            continue;
        }
        let block = unit_block(&lines, unit.start, unit.end);
        let get = |key: &str| {
            field_value(&block, key)
                .and_then(|v| v.parse::<f32>().ok())
                .map(|value| value.clamp(0.0, 1.0))
        };
        let wear = [
            get("wear_chassis")
                .or_else(|| get("wear_chassis[0]"))
                .unwrap_or(0.0),
            get("wear_engine")
                .or_else(|| get("wear_engine[0]"))
                .unwrap_or(0.0),
            get("wear_transmission")
                .or_else(|| get("wear_transmission[0]"))
                .unwrap_or(0.0),
            get("wear_cabin")
                .or_else(|| get("wear_cabin[0]"))
                .unwrap_or(0.0),
            get("wear_wheels")
                .or_else(|| get("wear_wheels[0]"))
                .unwrap_or(0.0),
        ];
        if wear.iter().all(|value| *value == 0.0)
            && field_value(&block, "wear_engine").is_none()
            && field_value(&block, "wear_chassis").is_none()
        {
            continue;
        }
        let model = field_value(&block, "model").unwrap_or_else(|| unit.id.clone());
        let brand = field_value(&block, "brand").unwrap_or_default();
        let label = if brand.is_empty() {
            model.clone()
        } else {
            format!("{brand} {model}")
        };
        let condition = (100.0 - wear.iter().copied().fold(0.0f32, f32::max) * 100.0).max(0.0);
        vehicles.push(Vehicle {
            uid: unit.id.clone(),
            short_label: label,
            kind: if unit.unit_type == "trailer" {
                VehicleKind::Trailer
            } else {
                VehicleKind::Truck
            },
            condition,
            fuel: field_value(&block, "fuel")
                .and_then(|v| v.parse::<f32>().ok())
                .map(|value| value.clamp(0.0, 1.0))
                .unwrap_or(0.0),
            odometer: field_value(&block, "odometer")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0),
            wear,
        });
    }
    vehicles.sort_by(|a, b| {
        let order = |v: &Vehicle| if v.kind == VehicleKind::Trailer { 1 } else { 0 };
        order(a).cmp(&order(b)).then(
            a.short_label
                .to_lowercase()
                .cmp(&b.short_label.to_lowercase()),
        )
    });
    vehicles
}

fn parse_owned_models(text: &str) -> Vec<String> {
    let lines = split_lines_keepends(text);
    let owned = owned_ids(text);
    let mut models = Vec::new();
    for unit in sii::parse_units(text) {
        if unit.unit_type != "vehicle" {
            continue;
        }
        if !owned.is_empty() && !owned.contains(&unit.id) {
            continue;
        }
        let block = unit_block(&lines, unit.start, unit.end);
        if let Some(model) = field_value(&block, "model") {
            if !models.contains(&model) {
                models.push(model);
            }
        }
    }
    models.sort();
    models
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "Неизвестная ошибка фоновой задачи".to_string()
    }
}

fn truck_buy_label(option: &TruckOption) -> &'static str {
    if option.owned {
        "УЖЕ КУПЛЕНА"
    } else if !option.template {
        "НЕТ ШАБЛОНА"
    } else {
        "КУПИТЬ ФУРУ"
    }
}

fn buy_all_label(phase: BuyPhase) -> &'static str {
    match phase {
        BuyPhase::Preparing => "ГОТОВЛЮ КОМПЛЕКТАЦИИ…",
        BuyPhase::Writing => "ЗАПИСЫВАЮ…",
        BuyPhase::Confirmed => "ПОДТВЕРДИТЬ И ЗАПИСАТЬ",
        BuyPhase::Idle => "КУПИТЬ ВСЕ ФУРЫ",
    }
}

fn buy_all_enabled(phase: BuyPhase) -> bool {
    matches!(phase, BuyPhase::Idle | BuyPhase::Confirmed)
}

fn single_buy_label(phase: BuyPhase, option: &TruckOption) -> &'static str {
    match phase {
        BuyPhase::Preparing => "ГОТОВЛЮ…",
        BuyPhase::Writing => "ЗАПИСЫВАЮ…",
        BuyPhase::Confirmed => "ПОДТВЕРДИТЬ",
        BuyPhase::Idle => truck_buy_label(option),
    }
}

/// Exact staleness rule shared by buy-all and single-truck plans: Python
/// invalidates a prepared plan only when the game or the entire save content
/// changed, never on a hash or on unrelated UI state.
fn buy_plan_is_stale(plan: &BuyPlan, game: &str, content: &str, model: Option<&str>) -> bool {
    plan.game != game || plan.content != content || plan.model.as_deref() != model
}

fn buyshop_owned_text(owned: usize, total: usize) -> String {
    format!("Куплено моделей: {owned} из {total}")
}

fn purchase_failed(buy_all: bool, message: String) -> HeavyResult {
    HeavyResult::PurchaseFailed { buy_all, message }
}

/// Python's `SaveManager.write_content()` reports `Готово. Бэкап: <path>`.
/// The generic edit pipeline appends a field count, so purchase writes need
/// their own message to keep the buyshop report byte-identical.
fn python_purchase_message(generic: &str) -> String {
    match generic.rsplit_once("бэкап ") {
        Some((_, backup)) if !backup.is_empty() => format!("Готово. Бэкап: {backup}"),
        _ => generic.to_string(),
    }
}

fn with_purchase_feedback(result: HeavyResult, report: String, toast: String) -> HeavyResult {
    match result {
        HeavyResult::FileWritten {
            title,
            message,
            is_save,
            format,
            edited_text,
            vehicles,
            owned,
            ..
        } => HeavyResult::FileWritten {
            title,
            message: python_purchase_message(&message),
            is_save,
            format,
            edited_text,
            vehicles,
            owned,
            report: Some(report),
            toast: Some(toast),
        },
        other => other,
    }
}

/// Pick the game for the status panel at startup.  Both installed means ETS2;
/// a single available game wins regardless of a stale setting; when neither is
/// available the saved choice is left untouched.
fn choose_startup_game(requested: &str, available: &BTreeMap<String, bool>) -> String {
    let ets2 = available.get("ets2").copied().unwrap_or(false);
    let ats = available.get("ats").copied().unwrap_or(false);
    // Keep the game the user selected.  Only fall back when that title is not
    // actually installed; preferring ETS2 unconditionally made ATS unusable.
    if requested == "ats" && ats {
        "ats".to_string()
    } else if requested == "ets2" && ets2 {
        "ets2".to_string()
    } else if ets2 {
        "ets2".to_string()
    } else if ats {
        "ats".to_string()
    } else {
        requested.to_string()
    }
}

/// Custom Documents folders saved in settings.  Python counts any existing
/// folder as a usable game even when Steam cannot find the installation.
fn saved_docs_paths(settings: &Value) -> BTreeMap<String, String> {
    settings
        .get("docs")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    value
                        .as_str()
                        .filter(|path| !path.is_empty())
                        .map(|path| (key.clone(), path.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn status_from_info(info: &paths::GameInfo) -> String {
    match info.state.as_str() {
        "installed" => {
            let name = info
                .docs
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "ETS2".into());
            format!("Найдено\n{name}")
        }
        "documents" => {
            let name = info
                .docs
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Documents".into());
            format!("Найдено\n{name} · игра не найдена")
        }
        _ => "Игра не найдена\nПроверьте установку".into(),
    }
}

fn load_save_data(path: &Path) -> Result<(String, String, Vec<Vehicle>, Vec<String>), String> {
    let raw = fs::read(path).map_err(|err| err.to_string())?;
    let (text, format) = sii_binary::decode_sii(&raw).map_err(|err| err.to_string())?;
    let vehicles = parse_vehicles(&text);
    let owned = parse_owned_models(&text);
    Ok((text, format, vehicles, owned))
}

fn scan_saves_data(docs: &str, current_save: &str) -> (Vec<String>, Vec<String>) {
    let mut saves = Vec::new();
    if !docs.is_empty() {
        let root = PathBuf::from(docs).join("profiles");
        if let Ok(profiles) = fs::read_dir(root) {
            for profile in profiles.flatten() {
                let Ok(folders) = fs::read_dir(profile.path().join("save")) else {
                    continue;
                };
                for folder in folders.flatten() {
                    let file = folder.path().join("game.sii");
                    if file.is_file() {
                        saves.push(file.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    if !current_save.is_empty() && !saves.contains(&current_save.to_string()) {
        saves.insert(0, current_save.to_string());
    }
    saves.sort();
    let recent = saves.iter().rev().take(8).cloned().collect();
    (saves, recent)
}

/// Startup save candidates: recent saves, the last opened save and the newest
/// save in the active game's Documents folder.  Every candidate is checked for
/// existence; among the survivors the file with the newest modification time
/// wins.  A stale but still-present `last_save` must never hide a newer local
/// save after a packaged settings file drifts out of date.
fn auto_load_candidates(settings: &Value, game: &str, docs: &str) -> Vec<String> {
    let mut candidates = recent_paths_from_settings(settings, game);
    let last = settings
        .get("last_save")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !last.is_empty() && Path::new(last).is_file() {
        let last = last.to_string();
        if !candidates.contains(&last) {
            candidates.push(last);
        }
    }
    let detected = paths::detect_game(game, None)
        .docs
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let source = if docs.is_empty() {
        detected.as_str()
    } else {
        docs
    };
    if let Some(path) = newest_save_in_docs(source) {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    candidates.sort_by_key(|path| {
        std::cmp::Reverse(
            fs::metadata(path)
                .and_then(|meta| meta.modified())
                .unwrap_or(UNIX_EPOCH),
        )
    });
    candidates
}

/// Last-resort startup candidate for a fresh one-file EXE: the most recently
/// modified `game.sii` under the active game's Documents folder.
fn newest_save_in_docs(docs: &str) -> Option<String> {
    if docs.is_empty() {
        return None;
    }
    let mut best: Option<(SystemTime, String)> = None;
    let profiles = fs::read_dir(Path::new(docs).join("profiles")).ok()?;
    for profile in profiles.flatten() {
        let saves = match fs::read_dir(profile.path().join("save")) {
            Ok(saves) => saves,
            Err(_) => continue,
        };
        for folder in saves.flatten() {
            let file = folder.path().join("game.sii");
            if !file.is_file() {
                continue;
            }
            let modified = fs::metadata(&file)
                .and_then(|meta| meta.modified())
                .unwrap_or(UNIX_EPOCH);
            let path = file.to_string_lossy().into_owned();
            if best
                .as_ref()
                .map_or(true, |(stamp, _)| modified > *stamp)
            {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Mirror Python `recent_save_paths()`: accept both its dict records and the
/// compact string list written by the Rust port, filtered by the active game.
fn recent_paths_from_settings(settings: &Value, game: &str) -> Vec<String> {
    let Some(items) = settings.get("recent_saves").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for item in items {
        let path = match item {
            Value::String(path) => path.clone(),
            Value::Object(map) => {
                if let Some(item_game) = map.get("game").and_then(Value::as_str) {
                    if !item_game.is_empty() && item_game != game {
                        continue;
                    }
                }
                match map.get("path").and_then(Value::as_str) {
                    Some(path) => path.to_string(),
                    None => continue,
                }
            }
            _ => continue,
        };
        let lower = path.to_lowercase();
        let belongs_to_game = if game == "ats" {
            lower.contains("american truck simulator")
        } else {
            lower.contains("euro truck simulator 2") || lower.contains("eurotrucksimulator2")
        };
        if belongs_to_game && !path.is_empty() && Path::new(&path).is_file() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn workshop_dir_for(steam: &str, game: &str) -> Option<PathBuf> {
    let app_id = if game == "ats" { "270880" } else { "227300" };
    let configured = PathBuf::from(steam);
    if !configured.as_os_str().is_empty() {
        let nested = configured
            .join("steamapps")
            .join("workshop")
            .join("content")
            .join(app_id);
        if nested.is_dir() {
            return Some(nested);
        }
        // Python treats the configured path itself as the game's workshop
        // folder — never a parent `content/` directory shared by all games.
        if configured.is_dir() {
            return Some(configured);
        }
    }
    let root = steam_root_from_config(steam)
        .or_else(|| paths::detect_game(game, None).steam.map(|path| path))?;
    let detected = root
        .join("steamapps")
        .join("workshop")
        .join("content")
        .join(app_id);
    detected.is_dir().then_some(detected)
}

/// Resolve a scanned mod row back to the file/folder on disk.  Workshop rows
/// store only the workshop id in `path` and the archive name in `filename`, so
/// the real location has to be rebuilt from the workshop root.
fn mod_delete_path(row: &ModRow, steam: &str, game: &str) -> Option<PathBuf> {
    if row.is_workshop {
        let folder = workshop_dir_for(steam, game)?.join(&row.path);
        let file = folder.join(&row.filename);
        if file.is_file() {
            Some(file)
        } else if folder.is_dir() {
            Some(folder)
        } else {
            None
        }
    } else {
        let path = PathBuf::from(&row.path);
        (path.is_file() || path.is_dir()).then_some(path)
    }
}

fn mod_matches(row: &ModRow, query: &str, active_only: bool, conflicts_only: bool) -> bool {
    if active_only && !row.active {
        return false;
    }
    if conflicts_only && !row.has_conflict {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    format!(
        "{} {} {} {} {} {} {} {}",
        row.name,
        row.filename,
        row.category,
        row.rule_note,
        row.version,
        row.description,
        row.conflict,
        row.conflict_with.join(" ")
    )
    .to_lowercase()
    .contains(query)
}

/// Paint a mod preview from bytes captured during scanning.  Falling back to
/// a neutral tile keeps list/grid rows aligned when a mod has no icon.
fn mod_thumbnail(ui: &mut egui::Ui, p: &BTreeMap<String, String>, row: &ModRow, size: f32) {
    if row.icon.is_empty() {
        let rect = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover()).0;
        ui.painter()
            .rect_filled(rect, 6.0, ctk::darken(ctk::surface_hi(p), 0.18));
        ui.painter().rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(1.0, ctk::with_alpha(ctk::faint(p), 90)),
            egui::StrokeKind::Middle,
        );
        return;
    }
    let uri = format!("bytes://mod/{}", row.filename);
    let bytes = egui::load::Bytes::Shared(Arc::from(row.icon.clone()));
    ui.add(
        egui::Image::from_bytes(uri, bytes)
            .fit_to_exact_size(egui::vec2(size, size))
            .corner_radius(6.0),
    );
}

fn mod_details_text(row: &ModRow) -> String {
    let mut lines = vec![row.name.clone(), format!("Файл: {}", row.filename)];
    if !row.raw_version.is_empty() {
        lines.push(format!("Версия мода: {}", row.raw_version));
    }
    lines.push(format!("Проверка версии: {}", row.version_tip));
    if row.has_conflict {
        lines.push(String::new());
        lines.push(format!("⚠ {}", row.conflict));
        if !row.conflict_with.is_empty() {
            lines.push(format!("Конфликтующие: {}", row.conflict_with.join(", ")));
        }
        lines.push(if row.conflict.contains("Коннектор") {
            "Нужно: поднять коннектор над картой, которую он патчит.".to_string()
        } else {
            "Нужно: оставить только один мод этой категории.".to_string()
        });
    }
    if !row.rule_note.is_empty() {
        lines.push(format!("Правило: {}", row.rule_note));
    }
    lines.join("\n")
}

fn mod_row_from(entry: &mod_order::ScannedMod, index: usize, game_ver: &str) -> ModRow {
    let (version, version_tip) =
        version_check::version_status(&entry.version, &entry.name, game_ver, &entry.description);
    let path = if entry.is_workshop && !entry.workshop_id.is_empty() {
        entry.workshop_id.clone()
    } else {
        entry.path.to_string_lossy().into_owned()
    };
    ModRow {
        index,
        name: entry.name.clone(),
        filename: entry.filename.clone(),
        category: entry.category_label.clone(),
        category_color: entry.category_color.clone(),
        version,
        raw_version: entry.version.clone(),
        version_tip,
        description: entry.description.clone(),
        rule_note: entry.rule_note.clone(),
        conflict: entry.conflict_reason.clone(),
        has_conflict: !entry.conflict_reason.is_empty(),
        conflict_with: entry.conflict_with.clone(),
        profile_key: entry.profile_key.clone(),
        path,
        rank: entry.rank,
        force_last: entry.force_last,
        is_workshop: entry.is_workshop,
        active: entry.active,
        icon: entry.icon.clone(),
    }
}

/// Stable identity for a scanned mod. Python relies on object identity while
/// the dialog is open; the Rust port keeps the same row through the preview
/// and falls back to profile key / Workshop id / path when it round-trips.
fn scanned_mod_identity(entry: &mod_order::ScannedMod) -> String {
    if !entry.profile_key.is_empty() {
        format!("key:{}", entry.profile_key)
    } else if entry.is_workshop && !entry.workshop_id.is_empty() {
        format!("ws:{}", entry.workshop_id)
    } else {
        format!("path:{}", entry.path.to_string_lossy())
    }
}

fn scanned_mod_from_row(row: &ModRow) -> mod_order::ScannedMod {
    mod_order::ScannedMod {
        name: row.name.clone(),
        filename: row.filename.clone(),
        path: PathBuf::from(&row.path),
        category: mod_order::category_id(&row.category),
        category_label: row.category.clone(),
        category_color: row.category_color.clone(),
        version: if row.raw_version.is_empty() {
            row.version.clone()
        } else {
            row.raw_version.clone()
        },
        description: row.description.clone(),
        rule_note: row.rule_note.clone(),
        rank: row.rank,
        force_last: row.force_last,
        is_workshop: row.is_workshop,
        workshop_id: if row.is_workshop {
            row.path.clone()
        } else {
            String::new()
        },
        aliases: Vec::new(),
        profile_key: row.profile_key.clone(),
        load_order: row.index.saturating_sub(1),
        active: row.active,
        conflict_reason: row.conflict.clone(),
        conflict_with: row.conflict_with.clone(),
        manifest_categories: Vec::new(),
        icon: row.icon.clone(),
    }
}

fn scan_mods_data(
    docs: &str,
    steam: &str,
    game: &str,
    requested_profile: &str,
) -> (
    Vec<(String, String)>,
    String,
    Vec<ModRow>,
    Vec<String>,
    String,
) {
    let docs_path = if docs.is_empty() {
        None
    } else {
        Some(PathBuf::from(docs))
    };
    let mut profiles = crate::mod_manager::get_profiles(docs_path.as_deref());
    let selected_profile = if requested_profile.is_empty()
        || !profiles.iter().any(|(id, _)| id == requested_profile)
    {
        profiles
            .first()
            .map(|(id, _)| id.clone())
            .unwrap_or_default()
    } else {
        requested_profile.to_string()
    };
    let workshop = workshop_dir_for(steam, game);
    let mut mods = docs_path
        .as_deref()
        .map(|docs| mod_order::scan(docs, workshop.as_deref()))
        .unwrap_or_default();

    let mut active = Vec::new();
    let mut profile_error = String::new();
    if selected_profile.is_empty() {
        profile_error = "Профиль не выбран".to_string();
    } else if let Some(docs) = docs_path.as_deref() {
        let profile = crate::mod_manager::profile_dir(docs, &selected_profile);
        if !profile.join("profile.sii").exists() {
            profile_error = "profile.sii не найден".to_string();
        } else {
            match mod_order::apply_profile_order(&mut mods, &profile) {
                Ok(keys) => active = keys,
                Err(err) => profile_error = err,
            }
        }
    }
    mod_order::check_conflicts(&mut mods);
    let game_ver = game_version_for(game, docs);
    let rows = mods
        .iter()
        .enumerate()
        .map(|(index, entry)| mod_row_from(entry, index + 1, &game_ver))
        .collect();
    profiles.sort_by(|a, b| a.1.cmp(&b.1));
    (profiles, selected_profile, rows, active, profile_error)
}

fn write_mod_order_data(
    profile: PathBuf,
    keys: Vec<String>,
    original: Vec<String>,
    suffix: String,
    _docs: PathBuf,
    _game: String,
    snapshot_id: Option<String>,
) -> HeavyResult {
    match mod_order::save_keys(&profile, &keys, &original) {
        Ok(detail) => {
            let mut saved = keys.clone();
            for key in &original {
                if !saved.contains(key) {
                    saved.push(key.clone());
                }
            }
            HeavyResult::ModOrderWritten {
                profile_active_mods: saved,
                message: format!("{detail}{suffix}"),
                ok: true,
                snapshot_id,
            }
        }
        Err(err) => HeavyResult::ModOrderWritten {
            profile_active_mods: original,
            message: err,
            ok: false,
            snapshot_id,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn build_snapshot(
    game: &str,
    docs_path: &str,
    steam_path: &str,
    save_path: &str,
    selected_profile: &str,
    _plugin_dir: &str,
    hidden_plugins: HashSet<String>,
    docs_by_game: &BTreeMap<String, String>,
) -> HeavySnapshot {
    let override_path = if docs_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(docs_path))
    };
    let info = paths::detect_game(game, override_path);
    let docs = if docs_path.is_empty() {
        info.docs
            .as_ref()
            .and_then(|p| p.to_str())
            .unwrap_or_default()
            .to_string()
    } else {
        docs_path.to_string()
    };
    let steam = if steam_path.is_empty() {
        info.steam
            .as_ref()
            .and_then(|p| p.to_str())
            .unwrap_or_default()
            .to_string()
    } else {
        steam_path.to_string()
    };
    let status = status_from_info(&info);
    let game_available = ["ets2", "ats"]
        .iter()
        .map(|key| {
            let override_path = docs_by_game
                .get(*key)
                .map(PathBuf::from)
                .filter(|path| path.exists());
            (
                (*key).to_string(),
                paths::detect_game(key, override_path).state != "missing",
            )
        })
        .collect();
    let (profiles, selected_profile, mods, profile_active_mods, profile_error) =
        scan_mods_data(&docs, &steam, game, selected_profile);
    let (saves, recent_saves) = scan_saves_data(&docs, save_path);
    // Python re-syncs the plugin directory from the configured game path on
    // every path/game refresh, so a stale cached directory must never win.
    let dir = plugin_manager_dir(game, &steam);
    let (plugins, plugin_last_error) = plugin_scan_data(&dir);
    let (save_text, save_format, vehicles, owned) = if save_path.is_empty() {
        (String::new(), String::new(), Vec::new(), Vec::new())
    } else {
        load_save_data(Path::new(save_path)).unwrap_or_default()
    };
    let config_entries = read_config_entries(&docs);
    HeavySnapshot {
        game: game.to_string(),
        game_available,
        plugin_dir: dir,
        hidden_plugins,
        docs_path: docs,
        steam_path: steam,
        status,
        profiles,
        selected_profile,
        mods,
        profile_active_mods,
        profile_error,
        saves,
        recent_saves,
        plugins,
        plugin_last_error,
        save_path: save_path.to_string(),
        save_text,
        save_format,
        vehicles,
        owned,
        config_entries,
    }
}

fn read_config_entries(docs: &str) -> BTreeMap<String, String> {
    if docs.is_empty() {
        return default_gfx_entries();
    }
    read_config_entries_from(&Path::new(docs).join("config.cfg"))
}

fn read_config_entries_from(path: &Path) -> BTreeMap<String, String> {
    let mut entries = default_gfx_entries();
    let Ok(raw) = fs::read(path) else {
        return entries;
    };
    let text = String::from_utf8_lossy(&raw);
    for (key, value) in entries.iter_mut() {
        if let Some(found) = get_config_value(&text, key) {
            *value = found;
        }
    }
    entries
}

fn get_config_value(text: &str, key: &str) -> Option<String> {
    let regex = Regex::new(&format!(
        r#"(?m)^\s*(?:;\s*)?uset\s+{}\s+"([^"]*)""#,
        regex::escape(key)
    ))
    .ok()?;
    regex.captures(text).map(|capture| capture[1].to_string())
}

fn write_backup(path: &Path, edited: &str, title: &str) -> Result<String, String> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|err| format!("Блокировка записи недоступна: {err}"))?;
    save_manager::backup_first_write(path, edited, title)
        .map(|backup| backup.to_string_lossy().into_owned())
        .map_err(|err| err.to_string())
}

/// Read, transform, validate, back up and write a file entirely off the UI
/// thread.  The returned result is data-only; no UI state is touched here.
fn prepare_save_change<F>(
    path: PathBuf,
    source_text: String,
    format: String,
    scope: &str,
    title: String,
    transform: F,
) -> HeavyResult
where
    F: FnOnce(&str) -> (String, usize) + Send + 'static,
{
    let (text, file_format) = if scope == "save" {
        (source_text, format)
    } else if scope == "config" {
        let raw = match read_path(&path) {
            Ok(raw) => raw,
            Err(err) => return error_result(err),
        };
        (
            String::from_utf8_lossy(&raw).into_owned(),
            "text".to_string(),
        )
    } else {
        let raw = match read_path(&path) {
            Ok(raw) => raw,
            Err(err) => return error_result(err),
        };
        match sii_binary::decode_sii(&raw) {
            Ok(decoded) => decoded,
            Err(err) => {
                return error_result(format!("Не удалось расшифровать файл: {err}"));
            }
        }
    };
    if scope == "save" {
        // `decode_sii` has already turned encrypted/binary saves into text.
        // Python writes that decoded text straight back; a non-empty format
        // only proves the decode succeeded.  Validation below is the real
        // fail-closed guard, and the backup keeps the original bytes.
        if file_format.is_empty() || !text.trim_start_matches('\u{feff}').starts_with("SiiNunit") {
            return HeavyResult::Message {
                title: "Нужен текстовый SII".to_string(),
                message: "Не удалось прочитать сохранение — правка отменена".to_string(),
                kind: ToastKind::Warn,
            };
        }
    }
    let (edited, changed) = transform(&text);
    if changed == 0 {
        return HeavyResult::Message {
            title: "Готово".to_string(),
            message: "Нечего менять — файл остался прежним".to_string(),
            kind: ToastKind::Info,
        };
    }
    if let Err(err) = save_manager::validate_save_edit(&text, &edited) {
        return HeavyResult::Message {
            title: "Ошибка".to_string(),
            message: format!("Правка отклонена проверкой: {err}"),
            kind: ToastKind::Error,
        };
    }
    let backup = match write_backup(&path, &edited, &title) {
        Ok(backup) => backup,
        Err(err) => {
            return HeavyResult::Message {
                title: "Ошибка".to_string(),
                message: format!("Ошибка записи: {err}"),
                kind: ToastKind::Error,
            }
        }
    };
    let is_save = scope == "save";
    let (vehicles, owned) = if is_save {
        (parse_vehicles(&edited), parse_owned_models(&edited))
    } else {
        (Vec::new(), Vec::new())
    };
    let message = if is_save {
        format!("Готово: {changed} полей · бэкап {backup}")
    } else {
        format!("Перезапустите игру; бэкап {backup}")
    };
    HeavyResult::FileWritten {
        title,
        message,
        is_save,
        format: if is_save { "text".to_string() } else { file_format },
        edited_text: if is_save { edited } else { String::new() },
        vehicles,
        owned,
        report: None,
        toast: None,
    }
}

/// Python `_feature_run` non-save path: read the target file, transform it,
/// skip a no-op, validate, then back up and write on the worker thread.
fn prepare_feature_file_edit<F>(
    path: PathBuf,
    scope: &str,
    title: String,
    transform: F,
) -> HeavyResult
where
    F: FnOnce(&str) -> (String, usize) + Send + 'static,
{
    let raw = match read_path(&path) {
        Ok(raw) => raw,
        Err(err) => return error_result(err),
    };
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (edited, changed) = transform(&text);
    if changed == 0 {
        return HeavyResult::Message {
            title,
            message: "Уже настроено — запись не нужна".to_string(),
            kind: ToastKind::Info,
        };
    }
    if let Err(reason) = save_manager::validate_save_edit(&text, &edited) {
        let lowered = reason.to_lowercase();
        let title = if lowered.contains("отменен") {
            "Правка отменена"
        } else {
            "Ошибка"
        };
        return HeavyResult::Message {
            title: title.to_string(),
            message: reason,
            kind: ToastKind::Error,
        };
    }
    if let Err(err) = write_backup(&path, &edited, &title) {
        return error_result(format!("Ошибка записи: {err}"));
    }
    let message = format!("Изменено полей: {changed}. Бэкап создан.");
    if scope == "config" {
        HeavyResult::ConfigWritten {
            title,
            message,
            entries: read_config_entries_from(&path),
        }
    } else {
        HeavyResult::FileWritten {
            title,
            message: message.clone(),
            is_save: false,
            format: "text".to_string(),
            edited_text: String::new(),
            vehicles: Vec::new(),
            owned: Vec::new(),
            report: None,
            toast: Some(message),
        }
    }
}

/// Mirror Python `_t_edit`: transform, validate, backup-first write and
/// reload-ready result, with the exact success/failure toast wording.
fn prepare_tuner_edit<F>(
    path: PathBuf,
    source_text: String,
    format: String,
    title: String,
    transform: F,
) -> HeavyResult
where
    F: FnOnce(&str) -> (String, usize) + Send + 'static,
{
    // Python's `_t_edit` accepts a decoded save whatever its on-disk format:
    // encrypted `ScsC` and BSII saves are decoded before the edit and written
    // back as text SII, with the original bytes kept in the backup.  Requiring
    // `format == "text"` here made every button on a real encrypted save do
    // nothing, so only require a successfully decoded SiiNunit document.
    if format.is_empty() || !source_text.trim_start_matches('\u{feff}').starts_with("SiiNunit") {
        return HeavyResult::Message {
            title: "Нужен текстовый SII".to_string(),
            message: "Не удалось прочитать сохранение — правка отменена".to_string(),
            kind: ToastKind::Warn,
        };
    }
    let (edited, changed) = transform(&source_text);
    if changed == 0 {
        return HeavyResult::Message {
            title: "Готово".to_string(),
            message: "Нечего менять — файл остался прежним".to_string(),
            kind: ToastKind::Info,
        };
    }
    if let Err(reason) = save_manager::validate_save_edit(&source_text, &edited) {
        let lowered = reason.to_lowercase();
        let title = if lowered.contains("отменен") {
            "Правка отменена"
        } else {
            "Ошибка"
        };
        return HeavyResult::Message {
            title: title.to_string(),
            message: reason,
            kind: ToastKind::Error,
        };
    }
    let backup = match write_backup(&path, &edited, &title) {
        Ok(backup) => backup,
        Err(err) => return error_result(err),
    };
    let message = format!("Готово. Бэкап: {backup}");
    let toast = format!("Изменено полей: {changed}. {message}");
    HeavyResult::FileWritten {
        title,
        message,
        is_save: true,
        format: "text".to_string(),
        edited_text: edited.clone(),
        vehicles: parse_vehicles(&edited),
        owned: parse_owned_models(&edited),
        report: None,
        toast: Some(toast),
    }
}

fn prepare_config_change(
    path: PathBuf,
    values: Vec<(String, String)>,
    title: String,
) -> HeavyResult {
    let raw = match read_path(&path) {
        Ok(raw) => raw,
        Err(err) => return error_result(err),
    };
    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut edited = text.clone();
    let mut changed = 0;
    for (key, value) in values {
        let (next, count) = set_config_value(&edited, &key, &value);
        edited = next;
        changed += count;
    }
    let _ = changed;
    if edited.trim().is_empty() {
        return HeavyResult::Message {
            title: "Правка отменена".to_string(),
            message: "Конфиг получился пустым".to_string(),
            kind: ToastKind::Error,
        };
    }
    if let Err(err) = save_manager::validate_save_edit(&text, &edited) {
        return HeavyResult::Message {
            title: "Ошибка конфига".to_string(),
            message: err,
            kind: ToastKind::Error,
        };
    }
    match write_backup(&path, &edited, &title) {
        Ok(_backup) => HeavyResult::ConfigWritten {
            title,
            message: "Перезапустите игру; бэкап config.cfg.bak".to_string(),
            entries: read_config_entries_from(&path),
        },
        Err(err) => error_result(format!("Ошибка записи: {err}")),
    }
}

fn error_result(message: String) -> HeavyResult {
    HeavyResult::Message {
        title: "Ошибка".to_string(),
        message,
        kind: ToastKind::Error,
    }
}

fn read_path(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|err| format!("Не удалось прочитать файл: {err}"))
}

fn read_json_file(path: &str) -> Result<Value, String> {
    let text = fs::read_to_string(path)
        .map_err(|err| format!("Не удалось прочитать файл: {err}"))?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("Некорректный JSON: {err}"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("Ожидался JSON-объект".to_string())
    }
}

fn write_json_file(path: &str, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| format!("Ошибка экспорта: {err}"))?;
    fs::write(path, text).map_err(|err| format!("Ошибка экспорта: {err}"))
}

fn normalized_theme_mode(mode: &str) -> String {
    match mode {
        "Dark" | "Light" => mode.to_string(),
        _ => "System".to_string(),
    }
}

fn parse_palette(value: Option<&Value>) -> Option<std::collections::HashMap<String, String>> {
    let value = value?;
    serde_json::from_value(value.clone()).ok()
}

fn normalized_theme_custom(custom: &HashMap<String, String>) -> HashMap<String, String> {
    let hex = Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap();
    custom
        .iter()
        .filter(|(key, value)| {
            theme::PALETTE_KEYS.contains(&key.as_str()) && hex.is_match(value.trim())
        })
        .map(|(key, value)| (key.clone(), value.trim().to_string()))
        .collect()
}

fn format_money_value(amount: i64, prefs: &BTreeMap<String, Value>) -> String {
    money_format_value(
        amount,
        prefs
            .get("money_format")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
}

fn home_documents() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Documents")
}

fn backup_dir() -> PathBuf {
    home_documents().join(".ets2_toolset").join("backups")
}

fn ensure_custom_cities(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    if !path.exists() {
        let text = serde_json::to_string_pretty(&json!(["Москва", "Казань", "Сочи"]))
            .map_err(|err| err.to_string())?;
        fs::write(path, text).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn archive_profile(source: &Path, game: &str) -> HeavyResult {
    let mut stamp_command = Command::new("powershell.exe");
    hide_console(&mut stamp_command);
    let stamp_output = stamp_command
        .arg("-NoProfile")
        .arg("-Command")
        .arg("(Get-Date).ToString('yyyyMMdd-HHmmss')")
        .output();
    let stamp = match stamp_output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => "backup".to_string(),
    };
    let target_dir = backup_dir();
    if let Err(err) = fs::create_dir_all(&target_dir) {
        return error_result(format!("Ошибка архива: {err}"));
    }
    let archive = target_dir.join(format!("profile_{game}_{stamp}.zip"));
    let quote = |text: &str| text.replace('\'', "''");
    let script = format!(
        "Get-ChildItem -LiteralPath '{}' -Force | Compress-Archive -DestinationPath '{}' -Force",
        quote(&source.to_string_lossy()),
        quote(&archive.to_string_lossy())
    );
    let mut archive_command = Command::new("powershell.exe");
    hide_console(&mut archive_command);
    let status = archive_command
        .arg("-NoProfile")
        .arg("-Command")
        .arg(&script)
        .status();
    match status {
        Ok(status) if status.success() => HeavyResult::Message {
            title: "Архив создан".into(),
            message: archive.to_string_lossy().into_owned(),
            kind: ToastKind::Success,
        },
        Ok(status) => HeavyResult::Message {
            title: "Ошибка архива".into(),
            message: format!("PowerShell завершился с кодом {status}"),
            kind: ToastKind::Error,
        },
        Err(err) => HeavyResult::Message {
            title: "Ошибка архива".into(),
            message: err.to_string(),
            kind: ToastKind::Error,
        },
    }
}

fn set_config_value(text: &str, key: &str, value: &str) -> (String, usize) {
    if !Regex::new(r"^[a-z][a-z0-9_]{1,60}$").unwrap().is_match(key) {
        return (text.to_string(), 0);
    }
    let pattern = Regex::new(&format!(
        r#"(?m)^([ \t]*;?[ \t]*uset[ \t]+{}[ \t]+")[^"]*(")"#,
        regex::escape(key)
    ))
    .unwrap();
    let replaced = pattern.replace_all(text, |caps: &regex::Captures| {
        format!("{}{}{}", &caps[1], value, &caps[2])
    });
    if replaced.as_ref() != text {
        return (replaced.into_owned(), 1);
    }
    let mut out = text.trim_end_matches(['\r', '\n']).to_string();
    out.push_str(&format!("\nuset {key} \"{value}\"\n"));
    (out, 1)
}

fn report_inventory(text: &str) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for unit in sii::parse_units(text) {
        *counts.entry(unit.unit_type).or_insert(0) += 1;
    }
    let lines: Vec<String> = [
        ("vehicle", "Грузовики"),
        ("trailer", "Прицепы"),
        ("bus", "Автобусы"),
        ("car", "Легковые"),
        ("driver", "Водители"),
    ]
    .iter()
    .map(|(key, label)| format!("{label}: {}", counts.get(*key).copied().unwrap_or(0)))
    .collect();
    format!("Инвентарь:\n{}", lines.join("\n"))
}

fn report_duplicates(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut duplicates = Vec::new();
    for unit in sii::parse_units(text) {
        if !seen.insert(unit.id.clone()) {
            duplicates.push(unit.id);
        }
    }
    duplicates.sort();
    if duplicates.is_empty() {
        "Повторных ID нет".to_string()
    } else {
        format!(
            "Повторяющиеся ID:\n{}",
            duplicates
                .into_iter()
                .take(40)
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
}

fn garage_state(block: &str) -> (Option<i64>, i64, i64) {
    let number = |key: &str| -> i64 {
        Regex::new(&format!(r"(?m)^[ \t]*:?{key}:[ \t]*(\d+)[ \t]*\r?$"))
            .ok()
            .and_then(|re| re.captures(block))
            .and_then(|caps| caps[1].parse().ok())
            .unwrap_or(0)
    };
    let status = Regex::new(r"(?m)^[ \t]*status:[ \t]*(-?\d+)[ \t]*\r?$")
        .ok()
        .and_then(|re| re.captures(block))
        .and_then(|caps| caps[1].parse().ok());
    (status, number("vehicles"), number("drivers"))
}

fn garage_is_open(block: &str) -> bool {
    let (status, vehicles, _) = garage_state(block);
    matches!(status, Some(2 | 3 | 6)) || (status == Some(1) && vehicles > 0)
}

fn broken_data_paths(text: &str) -> usize {
    let re = Regex::new(r#"(?m)^(\s*data_path:\s*")(?!/)(?=def/)"#).unwrap();
    re.find_iter(text).count()
}

fn report_garages(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut opened = 0;
    let mut total = 0;
    let mut broken = 0;
    for unit in sii::parse_units(text) {
        if unit.unit_type != "garage" {
            continue;
        }
        total += 1;
        let block = unit_block(&lines, unit.start, unit.end);
        if garage_is_open(&block) {
            opened += 1;
        } else {
            broken += 1;
        }
    }
    format!(
        "Открыто гаражей: {opened} из {total}\nТребуют починки: {broken}\nБитых data_path: {}",
        broken_data_paths(text)
    )
}

fn report_map(text: &str) -> String {
    let discovered: Vec<String> = sii::array_values(text, "discovered_items")
        .into_iter()
        .filter(|value| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()))
        .collect();
    format!(
        "Посещено городов: {}\nОткрыто дилеров: {}\nТочек discovery: {}",
        sii::array_values(text, "visited_cities").len(),
        sii::array_values(text, "unlocked_dealers").len(),
        discovered.len()
    )
}

fn report_skills(text: &str) -> String {
    let keys = save_tools::player_skill_keys();
    let values = save_tools::read_skills(text, &keys);
    let body: Vec<String> = values
        .iter()
        .map(|(key, value)| format!("  {key}: {value}"))
        .collect();
    format!("Навыки:\n{}", body.join("\n"))
}

fn report_drivers(text: &str) -> String {
    let mut ids: Vec<String> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "driver")
        .map(|unit| unit.id)
        .collect();
    ids.sort();
    let total = ids.len();
    let body: Vec<String> = ids
        .into_iter()
        .take(30)
        .map(|id| format!("  {id}"))
        .collect();
    format!("Водителей в сохранении: {total}\n{}", body.join("\n"))
}

fn config_value(text: &str, key: &str) -> String {
    let re = Regex::new(&format!(
        r#"(?m)^[ \t]*;?[ \t]*uset[ \t]+{}[ \t]+"([^"]*)""#,
        regex::escape(key)
    ))
    .unwrap();
    re.captures(text)
        .map(|caps| caps[1].to_string())
        .unwrap_or_else(|| "—".to_string())
}

fn report_config(text: &str) -> String {
    let keys = [
        "g_developer",
        "g_console",
        "g_save_format",
        "t_limit_fps",
        "t_locked_fps",
        "g_traffic",
        "r_buffer_page_size",
        "g_lang",
    ];
    let lines: Vec<String> = keys
        .iter()
        .map(|key| format!("  {key} = {}", config_value(text, key)))
        .collect();
    format!("config.cfg:\n{}", lines.join("\n"))
}

fn active_mods(text: &str) -> Vec<String> {
    let re = Regex::new(r#"active_mods\[\d+\]\s*:\s*"([^"]+)""#).unwrap();
    re.captures_iter(text)
        .map(|caps| caps[1].to_string())
        .collect()
}

fn report_mods(text: &str) -> String {
    let keys = active_mods(text);
    let duplicates = keys.len() - keys.iter().collect::<HashSet<_>>().len();
    let body: Vec<String> = keys.iter().take(30).map(|key| format!("  {key}")).collect();
    format!(
        "Активных модов: {}\nДубликатов: {duplicates}\n{}",
        keys.len(),
        body.join("\n")
    )
}

fn report_crash(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let garages = sii::parse_units(text)
        .into_iter()
        .filter(|unit| {
            unit.unit_type == "garage" && !garage_is_open(&unit_block(&lines, unit.start, unit.end))
        })
        .count();
    format!(
        "Риски краша:\n  битые data_path: {}\n  пустые гаражи: {garages}",
        broken_data_paths(text)
    )
}

fn build_report(key: &str, save_text: &str, config_text: &str, profile_text: &str) -> String {
    match key {
        "report_config" => report_config(config_text),
        "report_mods" => report_mods(profile_text),
        "report_inventory" => report_inventory(save_text),
        "report_duplicates" => report_duplicates(save_text),
        "report_garages" => report_garages(save_text),
        "report_map" => report_map(save_text),
        "report_skills" => report_skills(save_text),
        "report_drivers" => report_drivers(save_text),
        "report_crash" => report_crash(save_text),
        _ => "Отчёт готов".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn plan(game: &str, content: &str, model: Option<&str>) -> BuyPlan {
        BuyPlan {
            game: game.to_string(),
            content: content.to_string(),
            text: content.to_string(),
            report: "Игра: ATS".to_string(),
            added: 1,
            model: model.map(str::to_string),
        }
    }

    fn option(model: &str, owned: bool, template: bool) -> TruckOption {
        TruckOption {
            model: model.to_string(),
            name: model.to_string(),
            owned,
            template,
        }
    }

    fn temp_save_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ets2_manager_{tag}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn toast_slide_stays_inside_the_screen() {
        let lifetime = 4600;
        let mut max = 0.0_f32;
        for ms in 0..=lifetime + 260 {
            let slide = toast_slide(ms, lifetime, true);
            assert!((0.0..=1.0).contains(&slide), "slide at {ms}ms was {slide}");
            let x = toast_offset_x(slide);
            assert!((-26.0..=440.0).contains(&x), "x at {ms}ms was {x}");
            max = max.max(x);
        }
        assert_eq!(toast_offset_x(1.0), -26.0);
        assert_eq!(toast_offset_x(0.0), 440.0);
        assert_eq!(toast_slide(100, lifetime, false), 1.0);
        assert!(max > 400.0, "entry animation should start off-screen");
    }

    #[test]
    fn toast_kinds_have_distinct_icons() {
        let icons = [
            ToastKind::Info.symbol(),
            ToastKind::Success.symbol(),
            ToastKind::Warn.symbol(),
            ToastKind::Error.symbol(),
        ];
        for (index, icon) in icons.iter().enumerate() {
            assert!(!icon.is_empty());
            assert!(!icons[..index].contains(icon), "duplicate toast icon: {icon}");
        }
    }

    #[test]
    fn toast_text_column_starts_after_the_badge() {
        // The badge is painted on the canvas, so the horizontal layout has to
        // reserve its width explicitly.  Otherwise long messages slide under
        // the icon as soon as they wrap.
        let text_left = TOAST_BADGE + TOAST_GAP;
        assert!(text_left > TOAST_BADGE);
        let text_width = 400.0 - 32.0 - text_left;
        assert!((318.0..=322.0).contains(&text_width), "text_width={text_width}");
        // 16 top margin + title row + badge clearance + message row + 12px
        // gap + 3px progress + 7px lower margin.
        assert_eq!(TOAST_BASE_HEIGHT, 96.0);
        assert!(TOAST_BASE_HEIGHT >= 16.0 + 18.0 + (TOAST_BADGE - 18.0) + 14.0 + 12.0 + 3.0 + 16.0);
        let wrapped = toast_display_text("C:\\Users\\Administrator\\Documents\\American Truck Simulator\\save\\game.sii");
        assert!(wrapped.contains('\u{200b}'), "long paths need break opportunities");
    }

    #[test]
    fn game_exe_paths_are_kept_separate() {
        let legacy = json!({
            "game_exe_path": r"C:\Games\Euro Truck Simulator 2\bin\win_x64\eurotrucks2.exe"
        });
        let ets2 = game_exe_path(&legacy, "ets2");
        let ats = game_exe_path(&legacy, "ats");
        assert!(ets2.contains("Euro Truck Simulator 2"));
        assert!(ats.is_empty(), "ETS2 legacy path must not leak into ATS");
        let both = json!({
            "game_exe_path_ets2": r"E:\ETS2\eurotrucks2.exe",
            "game_exe_path_ats": r"E:\ATS\amtrucks.exe"
        });
        assert!(game_exe_path(&both, "ets2").contains("ETS2"));
        assert!(game_exe_path(&both, "ats").contains("ATS"));
    }

    #[test]
    fn recent_saves_are_filtered_by_active_game() {
        let dir = temp_save_dir("recent_game");
        let ats = dir.join("American Truck Simulator").join("game.sii");
        let ets2 = dir.join("Euro Truck Simulator 2").join("game.sii");
        fs::create_dir_all(ats.parent().unwrap()).unwrap();
        fs::create_dir_all(ets2.parent().unwrap()).unwrap();
        fs::write(&ats, b"save").unwrap();
        fs::write(&ets2, b"save").unwrap();
        let settings = json!({
            "recent_saves": [ats.to_string_lossy(), ets2.to_string_lossy()]
        });
        let ats_paths = recent_paths_from_settings(&settings, "ats");
        let ets2_paths = recent_paths_from_settings(&settings, "ets2");
        assert_eq!(ats_paths.len(), 1);
        assert!(ats_paths[0].contains("American Truck Simulator"));
        assert_eq!(ets2_paths.len(), 1);
        assert!(ets2_paths[0].contains("Euro Truck Simulator 2"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mod_delete_path_resolves_workshop_and_local_rows() {
        let dir = temp_save_dir("mod_delete");
        let workshop = dir.join("workshop");
        let id_dir = workshop.join("123456");
        fs::create_dir_all(&id_dir).expect("workshop id dir");
        let ws_file = id_dir.join("mod.scs");
        fs::write(&ws_file, b"x").expect("workshop mod");
        let ws_row = ModRow {
            is_workshop: true,
            path: "123456".into(),
            filename: "mod.scs".into(),
            ..Default::default()
        };
        assert_eq!(
            mod_delete_path(&ws_row, workshop.to_str().unwrap(), "ats"),
            Some(ws_file)
        );

        let local = dir.join("mod").join("local.scs");
        fs::create_dir_all(local.parent().unwrap()).expect("local mod dir");
        fs::write(&local, b"x").expect("local mod");
        let local_row = ModRow {
            is_workshop: false,
            path: local.to_string_lossy().into_owned(),
            filename: "local.scs".into(),
            ..Default::default()
        };
        assert_eq!(mod_delete_path(&local_row, "", "ats"), Some(local));
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn remembered_tab_and_profile_restore_only_when_enabled() {
        let mut prefs = preferences::normalize_preferences(BTreeMap::new());
        prefs.insert("remember_tab".into(), json!(true));
        prefs.insert("remember_profile".into(), json!(true));
        let settings = json!({
            "remembered_tab": "graphics",
            "remembered_profile": "F3A081B3"
        });
        assert_eq!(remembered_tab_index(&settings, &prefs), 6);
        assert_eq!(remembered_profile_id(&settings, &prefs), "F3A081B3");

        // Removed buyshop tab and stale ids must not hijack startup.
        let stale = json!({
            "remembered_tab": "buyshop",
            "remembered_profile": "OLD"
        });
        assert_eq!(remembered_tab_index(&stale, &prefs), 0);
        assert_eq!(remembered_profile_id(&stale, &prefs), "OLD");

        prefs.insert("remember_tab".into(), json!(false));
        prefs.insert("remember_profile".into(), json!(false));
        assert_eq!(remembered_tab_index(&settings, &prefs), 0);
        assert_eq!(remembered_profile_id(&settings, &prefs), "");
    }

    #[test]
    fn startup_game_respects_selection_and_falls_back_when_missing() {
        let both = BTreeMap::from([("ets2".to_string(), true), ("ats".to_string(), true)]);
        assert_eq!(choose_startup_game("ats", &both), "ats");
        assert_eq!(choose_startup_game("ets2", &both), "ets2");
        let only_ats = BTreeMap::from([("ets2".to_string(), false), ("ats".to_string(), true)]);
        assert_eq!(choose_startup_game("ets2", &only_ats), "ats");
        let only_ets2 = BTreeMap::from([("ets2".to_string(), true), ("ats".to_string(), false)]);
        assert_eq!(choose_startup_game("ats", &only_ets2), "ets2");
        let none = BTreeMap::new();
        assert_eq!(choose_startup_game("ats", &none), "ats");
    }

    #[test]
    fn empty_config_edit_is_rejected_with_python_message() {
        let dir = temp_save_dir("config_empty");
        let path = dir.join("config.cfg");
        fs::write(&path, "").expect("write empty config");
        let result = prepare_config_change(path, Vec::new(), "FPS сохранён".to_string());
        match result {
            HeavyResult::Message { title, message, .. } => {
                assert_eq!(title, "Правка отменена");
                assert_eq!(message, "Конфиг получился пустым");
            }
            _other => panic!("expected rejection, got another result"),
        }
    }

    #[test]
    fn custom_documents_folders_keep_both_games_available() {
        let dir = temp_save_dir("game_docs");
        let path = dir.to_string_lossy().into_owned();
        let docs_by_game = BTreeMap::from([
            ("ets2".to_string(), path.clone()),
            ("ats".to_string(), path.clone()),
        ]);
        let settings = json!({ "docs": docs_by_game });
        assert_eq!(saved_docs_paths(&settings), docs_by_game);

        let snapshot = build_snapshot(
            "ets2",
            "",
            "",
            "",
            "",
            "",
            HashSet::new(),
            &docs_by_game,
        );
        assert!(snapshot.game_available.get("ets2").copied().unwrap_or(false));
        assert!(snapshot.game_available.get("ats").copied().unwrap_or(false));
    }

    #[test]
    fn recent_save_paths_accept_python_dicts_and_rust_strings() {
        let dir = temp_save_dir("recent_paths").join("American Truck Simulator");
        fs::create_dir_all(&dir).unwrap();
        let current = dir.join("current.sii");
        let other_game = dir.join("other.sii");
        fs::write(&current, b"save").unwrap();
        fs::write(&other_game, b"save").unwrap();
        let settings = json!({
            "recent_saves": [
                {
                    "path": other_game.to_string_lossy(),
                    "game": "ets2"
                },
                {
                    "path": current.to_string_lossy(),
                    "game": "ats"
                },
                current.to_string_lossy(),
                {
                    "path": dir.join("missing.sii").to_string_lossy(),
                    "game": "ats"
                }
            ]
        });
        let paths = recent_paths_from_settings(&settings, "ats");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], current.to_string_lossy());
    }

    #[test]
    fn sidebar_tabs_keep_python_order_and_labels() {
        let expected = [
            ("mods", "Моды"),
            ("repair", "Ремонт"),
            ("trailers", "Прицепы"),
            ("plugins", "Плагины"),
            ("tuner", "Фуры"),
            ("alt", "Легковые"),
            ("graphics", "Графика"),
            ("features", "Фичи"),
            ("easter", "Пасхалочка"),
            ("settings", "Настройки"),
        ];
        assert_eq!(TABS.len(), expected.len());
        for (tab, (key, label)) in TABS.iter().zip(expected.iter()) {
            assert_eq!(tab.key, *key);
            assert_eq!(tab.label, *label);
        }
    }

    #[test]
    fn embedded_settings_keep_one_file_exe_auto_loading() {
        let settings: Value = serde_json::from_str(EMBEDDED_SETTINGS).unwrap();
        assert_eq!(settings["prefs"]["auto_load_save"], json!(true));
    }

    #[test]
    fn money_entry_groups_digits_live_and_preserves_suffixes() {
        for (input, format, expected) in [
            ("1000", "space", "1 000"),
            ("1000000", "space", "1 000 000"),
            ("1000000000", "space", "1 000 000 000"),
            // Old comma setting and pasted comma groups migrate to spaces.
            ("1000", "comma", "1 000"),
            ("1,000,000", "space", "1 000 000"),
            ("1000000", "raw", "1000000"),
            ("1кк", "space", "1кк"),
            ("1000000кк", "space", "1 000 000кк"),
            ("10kk", "space", "10kk"),
            ("2,5м", "space", "2,5м"),
            ("", "space", ""),
            ("abc", "space", "abc"),
            ("1ккк", "space", "1ккк"),
        ] {
            assert_eq!(
                ToolsetApp::normalize_money_entry(input, format),
                expected,
                "input {input:?}, format {format:?}"
            );
        }
    }

    #[test]
    fn int_entry_groups_with_spaces_and_parses_back() {
        for (input, expected) in [
            ("1000", "1 000"),
            ("1 000", "1 000"),
            ("1\u{a0}000", "1 000"),
            ("100000", "100 000"),
            ("100", "100"),
            ("", ""),
            ("abc", "abc"),
        ] {
            assert_eq!(normalize_int_entry(input), expected, "input {input:?}");
        }
        assert_eq!(parse_int_entry("1 000"), Some(1000));
        assert_eq!(parse_int_entry("100 000"), Some(100_000));
        assert_eq!(parse_int_entry(""), None);
        assert_eq!(parse_int_entry("abc"), None);
    }

    #[test]
    fn money_parse_accepts_grouped_values_and_rejects_empty_or_malformed() {
        assert_eq!(save_tools::parse_money_input("1,000,000"), Some(1_000_000));
        assert_eq!(save_tools::parse_money_input("1\u{a0}000\u{a0}000"), Some(1_000_000));
        assert_eq!(save_tools::parse_money_input("1кк"), Some(1_000_000));
        assert_eq!(save_tools::parse_money_input("2,5м"), Some(2_500_000));
        for invalid in ["", " ", "abc", "кк", "1ккк", "-1", "999999999999999999999999"] {
            assert_eq!(
                save_tools::parse_money_input(invalid),
                None,
                "{invalid:?} must never become a real amount"
            );
        }
        let source = "SiiNunit\n{\nplayer : .player {\nmoney_account: 100\n}\n}\n";
        for invalid in ["", " ", "abc", "1ккк"] {
            let (edited, changed) = save_tools::set_money(source, invalid);
            assert_eq!(changed, 0, "{invalid:?} must be a no-op");
            assert_eq!(edited, source);
        }
    }

    #[test]
    fn quick_money_buttons_prefill_without_writing() {
        let save = "SiiNunit\n{\nplayer : .player {\nmoney_account: 5000000\n}\n}\n";
        let display = |value| money_format_value(value, "space");
        assert_eq!(
            money_preset_value("", save, "set", 1_000_000).map(display),
            Some("1 000 000".to_string())
        );
        assert_eq!(
            money_preset_value("", save, "add", 1_000_000).map(display),
            Some("6 000 000".to_string())
        );
        assert_eq!(
            money_preset_value("", "", "add", 1_000_000).map(display),
            Some("1 000 000".to_string())
        );
        assert_eq!(
            money_preset_value("1кк", save, "add", 1_000_000).map(display),
            Some("2 000 000".to_string())
        );
        assert_eq!(money_preset_value("", save, "clear", 0), None);
    }

    #[test]
    fn decoded_binary_save_edit_is_backup_first_and_reloads_as_text() {
        let dir = temp_save_dir("tuner_binary");
        let path = dir.join("game.sii");
        let source = "SiiNunit\n{\nplayer : .player {\nmoney_account: 100\n}\n}\n";
        let edited = source.replace("money_account: 100", "money_account: 2000000");
        fs::write(&path, source).expect("write original");
        let result = prepare_tuner_edit(
            path.clone(),
            source.to_string(),
            "binary".to_string(),
            "Деньги".to_string(),
            |text| save_tools::set_money(text, "2000000"),
        );
        let HeavyResult::FileWritten {
            format,
            toast,
            edited_text,
            ..
        } = &result
        else {
            panic!("decoded binary save was rejected: {}", heavy_kind(&result));
        };
        assert_eq!(format, "text");
        assert!(toast
            .as_deref()
            .unwrap_or("")
            .starts_with("Изменено полей: 1. Готово. Бэкап: "));
        assert_eq!(edited_text, &edited);
        assert_eq!(fs::read_to_string(&path).expect("edited save"), edited);
        let backups: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("game.sii.") && name.ends_with(".bak"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), source);

        let undecodeable = prepare_tuner_edit(
            path,
            "not a SiiNunit document".to_string(),
            "binary".to_string(),
            "Деньги".to_string(),
            |text| save_tools::set_money(text, "1"),
        );
        assert!(matches!(undecodeable, HeavyResult::Message { .. }));
        assert_eq!(fs::read_to_string(dir.join("game.sii")).unwrap(), edited);
    }

    #[test]
    fn purchase_write_accepts_decoded_binary_save_format() {
        let dir = temp_save_dir("purchase_binary");
        let path = dir.join("save.sii");
        let source = "SiiNunit\n{\nplayer : .player {\nmoney_account: 100\n}\n}\n";
        fs::write(&path, source).expect("write original");
        let result = prepare_save_change(
            path.clone(),
            source.to_string(),
            "binary".to_string(),
            "save",
            "Покупка Фур".to_string(),
            |text| (text.replace("money_account: 100", "money_account: 200"), 1),
        );
        let HeavyResult::FileWritten { format, .. } = &result else {
            panic!("decoded binary purchase was rejected: {}", heavy_kind(&result));
        };
        assert_eq!(format, "text");
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("money_account: 200"));
    }

    #[test]
    fn startup_auto_load_falls_back_to_last_save_then_discovered_save() {
        let dir = temp_save_dir("auto_load");
        let last = dir.join("last.sii");
        fs::write(&last, b"save").unwrap();
        let settings = json!({ "last_save": last.to_string_lossy() });
        assert_eq!(
            auto_load_candidates(&settings, "ats", "")
                .first()
                .map(String::as_str),
            Some(last.to_str().unwrap())
        );

        let docs = dir.join("docs");
        let discovered = docs
            .join("profiles")
            .join("P1")
            .join("save")
            .join("autosave")
            .join("game.sii");
        fs::create_dir_all(discovered.parent().unwrap()).unwrap();
        fs::write(&discovered, b"save").unwrap();
        assert_eq!(
            auto_load_candidates(&json!({}), "ats", docs.to_str().unwrap())
                .first()
                .map(String::as_str),
            Some(discovered.to_str().unwrap())
        );
    }

    #[test]
    fn startup_auto_load_prefers_newest_existing_save() {
        let dir = temp_save_dir("auto_load_newest");
        let stale = dir.join("stale.sii");
        fs::write(&stale, b"old save").expect("stale save");
        std::thread::sleep(std::time::Duration::from_millis(25));
        let docs = dir.join("docs");
        let newest = docs
            .join("profiles")
            .join("P1")
            .join("save")
            .join("autosave")
            .join("game.sii");
        fs::create_dir_all(newest.parent().unwrap()).expect("save dir");
        fs::write(&newest, b"new save").expect("new save");
        let settings = json!({
            "last_save": stale.to_string_lossy(),
            "recent_saves": [stale.to_string_lossy()]
        });
        let candidates = auto_load_candidates(&settings, "ats", docs.to_str().unwrap());
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(newest.to_str().unwrap()),
            "a stale recent/last path must not beat the newest local save"
        );
    }

    #[test]
    fn buy_phases_expose_python_button_labels_and_enabled_states() {
        assert_eq!(buy_all_label(BuyPhase::Idle), "КУПИТЬ ВСЕ ФУРЫ");
        assert_eq!(buy_all_label(BuyPhase::Preparing), "ГОТОВЛЮ КОМПЛЕКТАЦИИ…");
        assert_eq!(buy_all_label(BuyPhase::Confirmed), "ПОДТВЕРДИТЬ И ЗАПИСАТЬ");
        assert_eq!(buy_all_label(BuyPhase::Writing), "ЗАПИСЫВАЮ…");
        assert!(buy_all_enabled(BuyPhase::Idle));
        assert!(buy_all_enabled(BuyPhase::Confirmed));
        assert!(!buy_all_enabled(BuyPhase::Preparing));
        assert!(!buy_all_enabled(BuyPhase::Writing));

        let buyable = option("volvo.vnl", false, true);
        assert_eq!(truck_buy_label(&buyable), "КУПИТЬ ФУРУ");
        assert_eq!(single_buy_label(BuyPhase::Idle, &buyable), "КУПИТЬ ФУРУ");
        assert_eq!(single_buy_label(BuyPhase::Preparing, &buyable), "ГОТОВЛЮ…");
        assert_eq!(
            single_buy_label(BuyPhase::Confirmed, &buyable),
            "ПОДТВЕРДИТЬ"
        );
        assert_eq!(single_buy_label(BuyPhase::Writing, &buyable), "ЗАПИСЫВАЮ…");
        assert_eq!(
            truck_buy_label(&option("volvo.vnl", true, true)),
            "УЖЕ КУПЛЕНА"
        );
        assert_eq!(
            truck_buy_label(&option("mack.anthem", false, false)),
            "НЕТ ШАБЛОНА"
        );
    }

    #[test]
    fn buy_plan_staleness_uses_exact_game_and_full_content() {
        let source = "SiiNunit\n{\n}\n";
        let all = plan("ats", source, None);
        assert!(!buy_plan_is_stale(&all, "ats", source, None));
        assert!(buy_plan_is_stale(&all, "euts2", source, None));
        assert!(buy_plan_is_stale(
            &all,
            "ats",
            "SiiNunit\n{\n // changed\n}\n",
            None
        ));
        // A hash collision or a truncated prefix must not be treated as equal.
        assert!(buy_plan_is_stale(&all, "ats", "SiiNunit\n{\n}", None));

        let single = plan("ats", source, Some("volvo.vnl"));
        assert!(!buy_plan_is_stale(
            &single,
            "ats",
            source,
            Some("volvo.vnl")
        ));
        assert!(buy_plan_is_stale(
            &single,
            "ats",
            source,
            Some("scania.rjl")
        ));
        assert!(buy_plan_is_stale(&single, "ats", source, None));
    }

    #[test]
    fn buyshop_inventory_labels_count_only_owned_models() {
        let options = vec![
            option("volvo.vnl", true, true),
            option("scania.rjl", false, true),
            option("mack.anthem", false, false),
        ];
        let owned = options
            .iter()
            .filter(|option| option.owned)
            .map(|option| option.model.clone())
            .collect::<Vec<_>>();
        assert_eq!(owned, vec!["volvo.vnl"]);
        assert_eq!(
            buyshop_owned_text(owned.len(), options.len()),
            "Куплено моделей: 1 из 3"
        );
    }

    #[test]
    fn purchase_write_is_backup_first_validated_and_reports_to_ui() {
        let dir = temp_save_dir("purchase_write");
        let path = dir.join("save.sii");
        let source = "SiiNunit\n{\nplayer : .player {\nmoney_account: 100\n}\n}\n";
        let edited = source.replace("money_account: 100", "money_account: 200");
        fs::write(&path, source).expect("write original");

        let result = prepare_save_change(
            path.clone(),
            source.to_string(),
            "text".to_string(),
            "save",
            "Покупка Фур".to_string(),
            {
                let edited = edited.clone();
                move |_| (edited, 1)
            },
        );
        let result = with_purchase_feedback(
            result,
            "Игра: ATS\nДобавлено грузовиков: 1".to_string(),
            "Добавлено грузовиков: 1".to_string(),
        );
        let (message, report, toast) = match result {
            HeavyResult::FileWritten {
                message,
                report,
                toast,
                ..
            } => (message, report, toast),
            other => panic!("unexpected result: {}", heavy_kind(&other)),
        };
        assert!(message.starts_with("Готово. Бэкап: "));
        assert!(message.contains("save.sii."));
        assert_eq!(
            report.as_deref(),
            Some("Игра: ATS\nДобавлено грузовиков: 1")
        );
        assert_eq!(toast.as_deref(), Some("Добавлено грузовиков: 1"));
        assert_eq!(fs::read_to_string(&path).expect("edited save"), edited);

        let backups = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("save.sii.") && name.ends_with(".bak"))
                    .unwrap_or(false)
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1, "exactly one backup expected");
        assert_eq!(fs::read_to_string(&backups[0]).expect("backup"), source);
    }

    #[test]
    fn rejected_purchase_edit_never_touches_disk() {
        let dir = temp_save_dir("purchase_reject");
        let path = dir.join("save.sii");
        let source = "SiiNunit\n{\nplayer : .player {\nmoney_account: 100\n}\n}\n";
        fs::write(&path, source).expect("write original");

        let result = prepare_save_change(
            path.clone(),
            source.to_string(),
            "text".to_string(),
            "save",
            "Покупка Фур".to_string(),
            |_| ("broken {".to_string(), 1),
        );
        assert!(matches!(result, HeavyResult::Message { .. }));
        assert_eq!(fs::read_to_string(&path).expect("original"), source);
        let backups = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.ends_with(".bak"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(backups, 0, "validation failure must not create a backup");
    }

    #[test]
    fn mod_order_scan_uses_profile_keys_and_marks_conflicts() {
        let dir = temp_save_dir("mod_order_full");
        let docs = dir.join("docs");
        let local = docs.join("mod");
        let profile = crate::mod_manager::profile_dir(&docs, "p1");
        fs::create_dir_all(&local).expect("local mod dir");
        fs::create_dir_all(&profile).expect("profile dir");
        let empty_workshop = dir.join("empty_workshop");
        fs::create_dir_all(&empty_workshop).expect("empty workshop");
        fs::write(local.join("a.scs"), b"x").expect("a.scs");
        fs::write(local.join("b.scs"), b"x").expect("b.scs");
        fs::write(
            profile.join("profile.sii"),
            "SiiNunit\n{\n active_mods: 1\n active_mods[0]: \"mod/b.scs\"\n}\n",
        )
        .expect("profile.sii");
        let (_, _, rows, active, error) = scan_mods_data(
            docs.to_str().unwrap(),
            empty_workshop.to_str().unwrap(),
            "ats",
            "p1",
        );
        assert!(error.is_empty());
        assert_eq!(active, vec!["mod/b.scs"]);
        assert_eq!(rows.len(), 2);
        let active_row = rows
            .iter()
            .find(|row| row.profile_key == "mod/b.scs")
            .unwrap();
        assert_eq!(active_row.filename, "b.scs");
        assert!(active_row.active);
        let inactive = rows.iter().find(|row| row.filename == "a.scs").unwrap();
        assert!(!inactive.active);
    }

    #[test]
    fn write_mod_order_data_is_backup_first_validated_and_reports_to_ui() {
        let dir = temp_save_dir("mod_order_write");
        let profile = dir.join("p1");
        fs::create_dir_all(&profile).expect("profile dir");
        let original = "SiiNunit\n{\n active_mods: 1\n active_mods[0]: \"mod/a.scs\"\n}\n";
        fs::write(profile.join("profile.sii"), original).expect("profile.sii");
        let result = write_mod_order_data(
            profile.clone(),
            vec!["mod/b.scs".to_string()],
            vec!["mod/a.scs".to_string()],
            " · тест".into(),
            dir.clone(),
            "ets2".into(),
            None,
        );
        let HeavyResult::ModOrderWritten {
            profile_active_mods,
            message,
            ok,
            snapshot_id: _,
        } = result
        else {
            panic!("unexpected result");
        };
        assert!(ok);
        assert!(message.contains("Бэкап:"));
        assert!(message.ends_with(" · тест"));
        assert_eq!(profile_active_mods, vec!["mod/b.scs", "mod/a.scs"]);
        let text = fs::read_to_string(profile.join("profile.sii")).expect("edited profile");
        assert!(text.contains("active_mods[0]: \"mod/b.scs\""));
        let backups = fs::read_dir(&profile)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("profile.sii.") && name.ends_with(".bak"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(backups, 1, "exactly one backup expected");
    }

    #[test]
    fn bundled_discovery_counts_match_python() {
        assert_eq!(full_discovered_ids("ets2").len(), 313_823);
        assert_eq!(full_discovered_ids("ATS 1.62").len(), 311_911);
    }

    #[test]
    fn map_breakdown_matches_python_union_and_mod_delta() {
        let full = vec!["1".to_string(), "2".to_string()];
        let current = vec!["3".to_string()];
        let reference = vec!["2".to_string(), "4".to_string()];
        let map = map_breakdown(&full, &current, &reference, "  /tmp/ref.sii  ");
        assert_eq!(map.base, 2);
        assert_eq!(map.mods, 1);
        assert_eq!(map.total, 4);
        assert_eq!(map.source, "/tmp/ref.sii");
    }

    #[test]
    fn diagnostics_log_errors_are_the_last_ten_of_first_fifty() {
        let dir = temp_save_dir("diagnostics_log");
        let mut lines = String::new();
        for index in 1..=60 {
            lines.push_str(&format!("00:00:00.000 <ERROR> тестовая ошибка {index}\n"));
        }
        fs::write(dir.join("game.log.txt"), lines).expect("log");
        let docs = dir.to_string_lossy();
        let capped = log_errors_from_docs(&docs, 50);
        assert_eq!(capped.len(), 50);
        assert_eq!(capped[0], "00:00:00.000 <ERROR> тестовая ошибка 1");
        let last = log_errors_last10(&docs);
        assert_eq!(last.len(), 10);
        assert_eq!(last[0], "00:00:00.000 <ERROR> тестовая ошибка 41");
        assert_eq!(last[9], "00:00:00.000 <ERROR> тестовая ошибка 50");
    }

    #[test]
    fn diagnostics_report_uses_bundled_map_counts_and_python_sections() {
        let full = vec!["1".to_string(), "2".to_string()];
        let reference = vec!["2".to_string(), "4".to_string()];
        let save_text = "SiiNunit\n{\n discovered_items[0]: 3\n}\n";
        let report = diagnostics_report(
            "ats",
            "",
            "/tmp/save.sii",
            "profile1",
            "",
            save_text,
            7,
            &full,
            &reference,
            "/tmp/ref.sii",
        );
        assert!(report.starts_with("ETS2 Toolset — диагностика\n"));
        assert!(report.contains("Платформа: win32"));
        assert!(report.contains("ПЛАГИНЫ (CargoControl.dll):\n"));
        assert!(report.contains("  Базовая карта: 2\n"));
        assert!(report.contains("  Моды/локальные сохранения: 1\n"));
        assert!(report.contains("  Итого после объединения: 4\n"));
        assert!(report.contains("  Источник: /tmp/ref.sii\n"));
        assert!(report.contains("game.log.txt (последние ошибки):\n  ошибок нет"));
        assert!(report.ends_with("Обнаружено профилей: 7\n"));
    }

    fn heavy_kind(result: &HeavyResult) -> &'static str {
        match result {
            HeavyResult::Message { .. } => "Message",
            HeavyResult::Snapshot(_) => "Snapshot",
            HeavyResult::SaveLoaded { .. } => "SaveLoaded",
            HeavyResult::SaveList { .. } => "SaveList",
            HeavyResult::ModsScanned { .. } => "ModsScanned",
            HeavyResult::ModOrderWritten { .. } => "ModOrderWritten",
            HeavyResult::ModOrderRestored { .. } => "ModOrderRestored",
            HeavyResult::PluginsScanned { .. } => "PluginsScanned",
            HeavyResult::PluginToggled { .. } => "PluginToggled",
            HeavyResult::CatalogLoaded { .. } => "CatalogLoaded",
            HeavyResult::BuyshopInventory { .. } => "BuyshopInventory",
            HeavyResult::Report { .. } => "Report",
            HeavyResult::MapDetails { .. } => "MapDetails",
            HeavyResult::MapUnlocked { .. } => "MapUnlocked",
            HeavyResult::LogChecked { .. } => "LogChecked",
            HeavyResult::Diagnostics { .. } => "Diagnostics",
            HeavyResult::FileWritten { .. } => "FileWritten",
            HeavyResult::ConfigWritten { .. } => "ConfigWritten",
            HeavyResult::PurchasePrepared { .. } => "PurchasePrepared",
            HeavyResult::PurchaseFailed { .. } => "PurchaseFailed",
            HeavyResult::ModImportNames { .. } => "ModImportNames",
        }
    }
}
