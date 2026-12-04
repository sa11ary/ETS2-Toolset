//! Safe file writes and structural save validation, ported from the relevant
//! parts of `src/save_manager.py` and `src/save_tools.py`.
//!
//! A save edit is always backup-first: the original file is copied to a unique
//! timestamped `.bak` before the new content is installed atomically.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;

const ARRAY_KEYS: [&str; 8] = [
    "visited_cities",
    "visited_cities_count",
    "unlocked_dealers",
    "unlocked_recruitments",
    "discovered_items",
    "companies",
    "cars",
    "buses",
];

static STAMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn stamp() -> u128 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    nanos * 1000 + u128::from(STAMP_COUNTER.fetch_add(1, Ordering::Relaxed) % 1000)
}

/// Write `content` to `path` through a temporary file in the same directory.
pub fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    atomic_write_bytes(path, content.as_bytes())
}

fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать папку: {e}"))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| "Не удалось определить имя файла".to_string())?
        .to_string_lossy()
        .into_owned();

    let mut last_error = String::new();
    for attempt in 0..16u128 {
        let tmp = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name,
            std::process::id(),
            stamp() + attempt
        ));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(mut file) => {
                let result = file
                    .write_all(data)
                    .and_then(|_| file.sync_all())
                    .map_err(|e| format!("Ошибка записи файла: {e}"));
                drop(file);
                if let Err(error) = result {
                    let _ = fs::remove_file(&tmp);
                    return Err(error);
                }
                let renamed = match fs::rename(&tmp, path) {
                    Ok(()) => Ok(()),
                    // Windows cannot rename over an existing file.
                    Err(_) if path.exists() => fs::remove_file(path)
                        .map_err(|e| format!("Ошибка замены файла: {e}"))
                        .and_then(|_| {
                            fs::rename(&tmp, path).map_err(|e| format!("Ошибка замены файла: {e}"))
                        }),
                    Err(error) => Err(format!("Ошибка замены файла: {error}")),
                };
                if let Err(error) = renamed {
                    let _ = fs::remove_file(&tmp);
                    return Err(error);
                }
                return Ok(());
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(format!("Не удалось создать временный файл: {last_error}"))
}

fn write_new(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("Не удалось создать бэкап {}: {e}", path.display()))?;
    file.write_all(data)
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("Ошибка записи бэкапа {}: {e}", path.display()))
}

fn safe_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "backup".to_string()
    } else {
        cleaned
    }
}

/// Back up an existing file to a unique `.<label>-<timestamp>.bak` name, then
/// atomically write the new content.  An occupied backup is never overwritten.
///
/// Returns the backup path (it does not exist when `path` did not exist).  If
/// the write fails, the original is restored from the backup.
pub fn backup_first_write(path: &Path, content: &str, label: &str) -> Result<PathBuf, String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать папку: {e}"))?;
    let name = path
        .file_name()
        .ok_or_else(|| "Не удалось определить имя файла".to_string())?
        .to_string_lossy()
        .into_owned();
    let label = safe_label(label);

    let mut backup = parent.join(format!("{}.{}-{}.bak", name, label, stamp()));
    for _ in 0..16 {
        if !backup.exists() {
            break;
        }
        backup = parent.join(format!("{}.{}-{}.bak", name, label, stamp()));
    }

    if path.exists() {
        let original = fs::read(path).map_err(|e| format!("Ошибка чтения файла: {e}"))?;
        write_new(&backup, &original)?;
    }

    if let Err(error) = atomic_write(path, content) {
        if backup.exists() {
            let _ = rollback(path, &backup);
        }
        return Err(error);
    }
    Ok(backup)
}

/// Restore `path` from `backup` atomically.  The backup itself is kept.
pub fn rollback(path: &Path, backup: &Path) -> Result<(), String> {
    let mut file = File::open(backup).map_err(|e| format!("Бэкап не найден: {e}"))?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)
        .map_err(|e| format!("Ошибка чтения бэкапа: {e}"))?;
    atomic_write_bytes(path, &data)
}

fn brace_balance(text: &str) -> i64 {
    let without_strings = Regex::new(r#""(?:\\.|[^"\\])*""#).unwrap();
    let without_comments = Regex::new(r"//[^\r\n]*").unwrap();
    let no_strings = without_strings.replace_all(text, "");
    let stripped = without_comments.replace_all(&no_strings, "");
    stripped.chars().filter(|c| *c == '{').count() as i64
        - stripped.chars().filter(|c| *c == '}').count() as i64
}

/// `(scalar value, number of indexed entries)` for one SII array key.
fn array_state(text: &str, key: &str) -> (Option<i64>, usize) {
    let escaped = regex::escape(key);
    let scalar_re = Regex::new(&format!(r"(?m)^\s*{escaped}\s*:\s*(\d+)")).unwrap();
    let indexed_re = Regex::new(&format!(r"(?m)^\s*{escaped}\s*\[\d+\]\s*:")).unwrap();
    let scalar = scalar_re
        .captures(text)
        .and_then(|cap| cap[1].parse::<i64>().ok());
    (scalar, indexed_re.find_iter(text).count())
}

fn looks_like_config(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("uset ") || line.starts_with(";uset ") || line.starts_with("; uset ")
    })
}

/// Fail-closed structural check for `config.cfg` text edits.
fn validate_config_edit(before: &str, after: &str) -> Result<(), String> {
    if after.contains('\0') {
        return Err("В конфиге найден нулевой байт — правка отменена".to_string());
    }
    if after.trim().is_empty() {
        return Err("Конфиг получился пустым — правка отменена".to_string());
    }
    if after.len() > before.len().saturating_add(1 << 20) {
        return Err("Конфиг выглядит повреждённым — правка отменена".to_string());
    }
    if after.len() < before.len().saturating_mul(4) / 5 {
        return Err("Конфиг стал подозрительно коротким — правка отменена".to_string());
    }
    if looks_like_config(before) && !looks_like_config(after) {
        return Err("В конфиге нет строк uset — правка отменена".to_string());
    }
    let line_re = Regex::new(r#"^\s*(?:;\s*)?uset\s+([A-Za-z0-9_]+)\s+"([^"]*)"\s*$"#)
        .expect("config line regex is valid");
    for line in after.lines() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if trimmed.starts_with("uset ")
            || trimmed.starts_with(";uset ")
            || trimmed.starts_with("; uset ")
        {
            if !line_re.is_match(line) {
                return Err("Некорректная строка uset — правка отменена".to_string());
            }
        }
    }
    Ok(())
}

/// Cheap structural check before a tuner edit is allowed to touch disk.
///
/// Mirrors `save_tools.validate_save_edit` plus an extra guard against losing
/// an existing `money_account` field.
pub fn validate_save_edit(before: &str, after: &str) -> Result<(), String> {
    // config.cfg is not an SII save; it is still routed through this single
    // validator so every Rust write stays backup-first and fail-closed.
    if !before.contains("SiiNunit") && (looks_like_config(before) || looks_like_config(after)) {
        return validate_config_edit(before, after);
    }
    if !after.trim_start_matches('\u{feff}').starts_with("SiiNunit") {
        return Err("В файле нет заголовка SiiNunit — правка отменена".to_string());
    }
    if brace_balance(after) != 0 {
        return Err("Нарушен баланс фигурных скобок — правка отменена".to_string());
    }

    let money_re = Regex::new(r"(?m)^\s*money_account\s*:").unwrap();
    if money_re.is_match(before) && !money_re.is_match(after) {
        return Err("Счёт money_account пропал — правка отменена".to_string());
    }

    let mut states: Vec<(Option<i64>, usize)> = Vec::new();
    for key in ARRAY_KEYS {
        let (_old_scalar, old_count) = array_state(before, key);
        let (new_scalar, new_count) = array_state(after, key);
        if old_count > 0 && new_count == 0 {
            return Err(format!("Массив {key} пропал — правка отменена"));
        }
        if let Some(value) = new_scalar {
            if value != new_count as i64 {
                return Err(format!(
                    "Счётчик {key} ({value}) не совпадает с числом элементов ({new_count}) — правка отменена"
                ));
            }
        }
        states.push((new_scalar, new_count));
    }

    let before_len = before.chars().count();
    let after_len = after.chars().count();
    if (after_len as f64) < (before_len as f64) * 0.8 {
        return Err("Файл стал подозрительно коротким — правка отменена".to_string());
    }

    if states[0].1 != states[1].1 {
        return Err(
            "Разная длина visited_cities и visited_cities_count — правка отменена".to_string(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ets2_save_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SAVE: &str = "SiiNunit\n{\n money_account: 1000\n visited_cities: 1\n visited_cities[0]: \"Prague\"\n visited_cities_count: 1\n visited_cities_count[0]: 2\n}\n";

    #[test]
    fn atomic_write_preserves_exact_content() {
        let dir = temp_dir("atomic");
        let file = dir.join("game.sii");
        let content = "SiiNunit\r\n{\r\n комментарий: «привет»\r\n}\r\n";
        atomic_write(&file, content).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), content);
        // Writing again replaces rather than appends.
        atomic_write(&file, "second").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backup_first_write_creates_one_backup_and_never_clobbers_it() {
        let dir = temp_dir("backup");
        let file = dir.join("game.sii");
        fs::write(&file, "original").unwrap();

        let backup1 = backup_first_write(&file, "edited one", "before-repair").unwrap();
        assert!(backup1.exists());
        assert!(backup1.to_string_lossy().contains("before-repair-"));
        assert!(backup1.to_string_lossy().ends_with(".bak"));
        assert_eq!(fs::read_to_string(&backup1).unwrap(), "original");
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited one");
        let backups1: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().to_string_lossy().ends_with(".bak"))
            .collect();
        assert_eq!(backups1.len(), 1);

        let backup2 = backup_first_write(&file, "edited two", "before-repair").unwrap();
        assert_ne!(backup1, backup2);
        assert_eq!(
            fs::read_to_string(&backup1).unwrap(),
            "original",
            "first backup was clobbered"
        );
        assert_eq!(fs::read_to_string(&backup2).unwrap(), "edited one");
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited two");
        let backups2: usize = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().to_string_lossy().ends_with(".bak"))
            .count();
        assert_eq!(backups2, 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollback_restores_the_original_file() {
        let dir = temp_dir("rollback");
        let file = dir.join("game.sii");
        fs::write(&file, "original").unwrap();
        let backup = backup_first_write(&file, "changed", "edit").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "changed");
        rollback(&file, &backup).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        assert!(backup.exists(), "rollback must keep the backup");
        assert!(rollback(&file, &dir.join("missing.bak")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn validate_save_edit_accepts_a_safe_money_change() {
        let edited = SAVE.replace("money_account: 1000", "money_account: 2000");
        assert!(validate_save_edit(SAVE, &edited).is_ok());
    }

    #[test]
    fn validate_save_edit_rejects_structural_damage() {
        let unbalanced = SAVE.replace("}\n", "");
        assert!(validate_save_edit(SAVE, &unbalanced).is_err());

        let lost_money = SAVE.replace(" money_account: 1000\n", "");
        let error = validate_save_edit(SAVE, &lost_money).unwrap_err();
        assert!(error.contains("money_account"), "{error}");

        let no_header = SAVE.replace("SiiNunit", "Broken");
        assert!(validate_save_edit(SAVE, &no_header).is_err());

        let lost_array = SAVE.replace(" visited_cities[0]: \"Prague\"\n", "");
        assert!(validate_save_edit(SAVE, &lost_array).is_err());

        let truncated = "SiiNunit\n{\n}\n";
        assert!(validate_save_edit(SAVE, truncated).is_err());
    }

    #[test]
    fn validate_save_edit_accepts_config_and_rejects_damage() {
        let before = "uset r_vsync \"1\"\nuset g_fps \"0\"\n";
        let after = "uset r_vsync \"0\"\nuset g_fps \"0\"\n";
        assert!(validate_save_edit(before, after).is_ok());
        assert!(validate_save_edit(before, "uset r_vsync 0\n").is_err());
        assert!(validate_save_edit(before, "").is_err());
    }
}
