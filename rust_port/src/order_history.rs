//! Disk-backed `profile.sii` snapshots, ported from `src/history_store.py`.
//!
//! Snapshots live under `<docs>/.ets2_toolset/order_history/<game>/`; restoring
//! one is treated as a real SII edit and therefore goes through the same
//! validated, backup-first write path as every other profile change.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_SNAPSHOTS: usize = 12;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub time: String,
    pub profile: String,
    pub file: String,
}

pub struct OrderHistory {
    root: PathBuf,
    index_path: PathBuf,
    pub entries: Vec<Snapshot>,
}

/// Civil date from days since 1970-01-01 (UTC), good enough for display labels.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (y + if month <= 2 { 1 } else { 0 }, month as u32, day as u32)
}

fn stamp(epoch: SystemTime) -> String {
    let secs = epoch
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let remainder = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    )
}

fn file_id(epoch: SystemTime) -> String {
    let millis = epoch
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let secs = (millis / 1000) as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let remainder = secs.rem_euclid(86_400);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}-{:03}",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60,
        millis % 1000
    )
}

impl OrderHistory {
    pub fn new(docs: &Path, game: &str) -> Self {
        let root = docs.join(".ets2_toolset").join("order_history").join(game);
        let index_path = root.join("index.json");
        let entries = fs::read_to_string(&index_path)
            .ok()
            .and_then(|raw| {
                serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(&raw)).ok()
            })
            .and_then(|value| {
                value.get("entries")?.as_array().map(|items| {
                    items
                        .iter()
                        .filter_map(|item| serde_json::from_value::<Snapshot>(item.clone()).ok())
                        .collect()
                })
            })
            .unwrap_or_default();
        Self {
            root,
            index_path,
            entries,
        }
    }

    fn save_index(&self) {
        if fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let entries: Vec<Value> = self
            .entries
            .iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();
        let text = serde_json::to_string_pretty(&serde_json::json!({ "entries": entries }))
            .unwrap_or_else(|_| "{\"entries\":[]}".to_string());
        let temp = self.index_path.with_extension("json.tmp");
        if fs::write(&temp, text).is_err() {
            return;
        }
        let _ = fs::rename(&temp, &self.index_path);
    }

    /// Copy the current `profile.sii` into history before an order change.
    pub fn snapshot(&mut self, profile_path: &Path, profile_name: &str) -> Option<Snapshot> {
        if profile_path.as_os_str().is_empty() {
            return None;
        }
        let source = profile_path.join("profile.sii");
        if !source.is_file() {
            return None;
        }
        fs::create_dir_all(&self.root).ok()?;
        let id = file_id(SystemTime::now());
        let name = format!("{id}.sii");
        fs::copy(&source, self.root.join(&name)).ok()?;
        let entry = Snapshot {
            id: id.clone(),
            time: stamp(SystemTime::now()),
            profile: profile_name.to_string(),
            file: name,
        };
        self.entries.insert(0, entry.clone());
        self.entries.truncate(MAX_SNAPSHOTS);
        let keep: Vec<&str> = self
            .entries
            .iter()
            .map(|entry| entry.file.as_str())
            .collect();
        if let Ok(items) = fs::read_dir(&self.root) {
            for item in items.flatten() {
                let path = item.path();
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("");
                if path.extension().and_then(|ext| ext.to_str()) == Some("sii")
                    && !keep.contains(&name)
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
        self.save_index();
        Some(entry)
    }

    pub fn forget(&mut self, id: &str) {
        let removed: Vec<Snapshot> = self
            .entries
            .iter()
            .filter(|entry| entry.id == id)
            .cloned()
            .collect();
        if removed.is_empty() {
            return;
        }
        self.entries.retain(|entry| entry.id != id);
        for entry in removed {
            let _ = fs::remove_file(self.root.join(entry.file));
        }
        self.save_index();
    }

    pub fn list_for(&self, profile_name: &str) -> Vec<&Snapshot> {
        self.entries
            .iter()
            .filter(|entry| entry.profile == profile_name)
            .collect()
    }

    /// Restore a snapshot into `profile.sii` through the validated write path.
    pub fn restore(&self, id: &str, profile_path: &Path) -> Result<String, String> {
        if profile_path.as_os_str().is_empty() {
            return Err("Профиль не выбран".to_string());
        }
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| "Снимок не найден".to_string())?;
        let snapshot = self.root.join(&entry.file);
        if !snapshot.is_file() {
            return Err("Файл снимка отсутствует".to_string());
        }
        let target = profile_path.join("profile.sii");
        let raw = fs::read(&snapshot).map_err(|err| format!("Не удалось восстановить: {err}"))?;
        let (content, _) = crate::sii_binary::decode_sii(&raw)
            .map_err(|err| format!("Не удалось восстановить: {err}"))?;
        let existing = fs::read(&target)
            .ok()
            .and_then(|bytes| crate::sii_binary::decode_sii(&bytes).ok())
            .map(|(text, _)| text)
            .unwrap_or_default();
        crate::save_manager::validate_save_edit(&existing, &content)
            .map_err(|err| format!("Не удалось восстановить: {err}"))?;
        crate::save_manager::backup_first_write(&target, &content, "before-order-restore")
            .map_err(|err| format!("Не удалось восстановить: {err}"))?;
        Ok(format!("Порядок от {} восстановлен", entry.time))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_forget_and_restore_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "ets2_order_history_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let docs = dir.join("docs");
        let profile = docs.join("profiles").join("p1");
        fs::create_dir_all(&profile).unwrap();
        let original = "SiiNunit\n{\n active_mods: 1\n active_mods[0]: \"mod/a.scs\"\n}\n";
        fs::write(profile.join("profile.sii"), original).unwrap();

        let mut history = OrderHistory::new(&docs, "ats");
        let entry = history.snapshot(&profile, "p1").unwrap();
        assert_eq!(history.list_for("p1").len(), 1);
        assert!(history.list_for("other").is_empty());

        fs::write(
            profile.join("profile.sii"),
            "SiiNunit\n{\n active_mods: 1\n active_mods[0]: \"mod/b.scs\"\n}\n",
        )
        .unwrap();
        let message = history.restore(&entry.id, &profile).unwrap();
        assert!(message.starts_with("Порядок от "));
        assert_eq!(
            fs::read_to_string(profile.join("profile.sii")).unwrap(),
            original
        );
        assert!(fs::read_dir(&profile)
            .unwrap()
            .flatten()
            .any(|item| item.path().to_string_lossy().ends_with(".bak")));

        let mut reloaded = OrderHistory::new(&docs, "ats");
        assert_eq!(reloaded.list_for("p1").len(), 1);
        reloaded.forget(&entry.id);
        let empty = OrderHistory::new(&docs, "ats");
        assert!(empty.list_for("p1").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
