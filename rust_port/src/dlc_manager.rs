//! DLC Unlocker downloader for both games.
//!
//! The PlayGround pages are the only source of truth: every run re-reads the
//! page, finds the newest attached archive and resolves a fresh download link
//! through the site API.  No version or link is hardcoded by the user.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use regex::Regex;
use serde_json::Value;

pub const ETS2_PAGE: &str = "https://www.playground.ru/euro_truck_simulator_2/cheat/ets_2_dlc_unlocker_razblokirovschik_dopolnenij_1_62_3_3s_steam_nicholaspooh-1660372";
pub const ATS_PAGE: &str = "https://www.playground.ru/american_truck_simulator/cheat/ats_dlc_unlocker_razblokirovschik_dopolnenij_1_62_2_2s_steam_nicholaspooh-1660567";
const API: &str = "https://www.playground.ru/api/file.download";

#[derive(Clone, Default)]
pub struct DlcProgress {
    pub busy: bool,
    pub ok: bool,
    pub version: String,
    pub file_name: String,
    pub downloaded: u64,
    pub total: u64,
    pub speed: f64,
    pub eta_secs: f64,
    pub log: Vec<String>,
}

impl DlcProgress {
    pub fn push(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 60 {
            self.log.remove(0);
        }
    }
}

pub fn page_url(game: &str) -> &'static str {
    if game == "ats" {
        ATS_PAGE
    } else {
        ETS2_PAGE
    }
}

#[derive(Clone)]
struct DlcMeta {
    file_id: String,
    post_id: String,
    file_name: String,
    version: String,
}

fn capture(re: &Regex, text: &str) -> Option<String> {
    re.captures(text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().trim().to_string())
}

fn fetch_meta(game: &str, progress: &Arc<Mutex<DlcProgress>>) -> Result<DlcMeta, String> {
    let url = page_url(game);
    progress
        .lock()
        .unwrap()
        .push(format!("Читаю страницу: {url}"));
    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .build()
        .map_err(|e| e.to_string())?;
    let html = client
        .get(url)
        .send()
        .map_err(|e| e.to_string())?
        .text()
        .map_err(|e| e.to_string())?;

    let file_id = capture(&Regex::new(r#"data-file-id="(\d+)""#).unwrap(), &html)
        .ok_or("Не найден file-id вложенного архива")?;
    let file_name = capture(&Regex::new(r#"data-name="([^"]+)""#).unwrap(), &html)
        .ok_or("Не найдено имя архива")?;
    let post_id = capture(&Regex::new(r#"data-post-id="(\d+)""#).unwrap(), &html)
        .ok_or("Не найден post-id")?;
    let version = capture(
        &Regex::new(r"\[([0-9][0-9.]*[a-z]?)\s+STEAM\]").unwrap(),
        &html,
    )
    .or_else(|| {
        capture(
            &Regex::new(r#"data-text="[^"]*?([0-9][0-9.]*[a-z]?)"#).unwrap(),
            &html,
        )
    })
    .unwrap_or_else(|| "неизвестно".to_string());

    {
        let mut p = progress.lock().unwrap();
        p.version = version.clone();
        p.file_name = file_name.clone();
        p.push(format!("Актуальная версия: {version}"));
        p.push(format!("Файл: {file_name} ({file_id})"));
    }
    Ok(DlcMeta {
        file_id,
        post_id,
        file_name,
        version,
    })
}

fn api_link(
    client: &reqwest::blocking::Client,
    meta: &DlcMeta,
    lock_hash: Option<&str>,
    progress: &Arc<Mutex<DlcProgress>>,
) -> Result<String, String> {
    let mut params = vec![
        ("file_id", meta.file_id.as_str()),
        ("post_id", meta.post_id.as_str()),
        ("file_name", meta.file_name.as_str()),
    ];
    if let Some(hash) = lock_hash {
        params.push(("lock_hash", hash));
        params.push(("log", "0"));
    }
    let response: Value = client
        .get(API)
        .query(&params)
        .header("Referer", page_url("ets2"))
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    if let Some(wait) = response.get("wait_time").and_then(Value::as_u64) {
        if wait > 0 {
            progress
                .lock()
                .unwrap()
                .push(format!("Ожидание ссылки: {wait} сек"));
            std::thread::sleep(std::time::Duration::from_secs(wait.min(120)));
            let hash = response
                .get("lock_hash")
                .and_then(Value::as_str)
                .unwrap_or("");
            return api_link(client, meta, Some(hash), progress);
        }
    }
    let link = response
        .get("download_link")
        .and_then(Value::as_str)
        .ok_or_else(|| "Сайт не выдал ссылку на скачивание".to_string())?;
    Ok(if link.starts_with("//") {
        format!("https:{link}")
    } else {
        link.to_string()
    })
}

fn seven_zip() -> PathBuf {
    let bundled = PathBuf::from(r"C:\Program Files\7-Zip\7z.exe");
    if bundled.is_file() {
        bundled
    } else {
        PathBuf::from("7z.exe")
    }
}

/// Fallback for a game whose executable is not detected: the standard Steam
/// library folder both DLC pages target.
pub fn fallback_install_root(game: &str) -> Option<PathBuf> {
    let name = if game == "ats" {
        "American Truck Simulator"
    } else {
        "Euro Truck Simulator 2"
    };
    let root = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common").join(name);
    root.is_dir().then_some(root)
}

/// Resolve the installed game's root from its executable. Both games put the
/// binary in `<root>/bin/windows/win_x64` (or `bin/win_x64`).
pub fn install_root(exe: &Path) -> Option<PathBuf> {
    let parent = exe.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("win_x64") {
        parent
            .parent()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
    } else {
        Some(parent.to_path_buf())
    }
}

/// Full pipeline: page → version → API link → streamed download → 7z extract
/// straight into the installed game's root folder.
pub fn download_dlc(
    game: &str,
    install_root: &Path,
    progress: Arc<Mutex<DlcProgress>>,
) -> Result<(), String> {
    if !install_root.is_dir() {
        return Err(format!("Папка игры не найдена: {}", install_root.display()));
    }

    let meta = fetch_meta(game, &progress)?;
    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .build()
        .map_err(|e| e.to_string())?;
    let link = api_link(&client, &meta, None, &progress)?;
    progress
        .lock()
        .unwrap()
        .push("Ссылка получена, начинаю загрузку".to_string());

    let temp_dir = std::env::temp_dir().join(format!("ets2_dlc_{}", meta.file_id));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
    let archive = temp_dir.join(&meta.file_name);
    let partial = temp_dir.join(format!("{}.part", meta.file_name));
    progress
        .lock()
        .unwrap()
        .push(format!("Папка игры: {}", install_root.display()));
    let mut response = client
        .get(&link)
        .header("Referer", "https://www.playground.ru/")
        .send()
        .map_err(|e| e.to_string())?;
    let total = response.content_length().unwrap_or(0);
    {
        let mut p = progress.lock().unwrap();
        p.total = total;
        p.downloaded = 0;
        p.push(format!("Размер: {:.1} МБ", total as f64 / 1024.0 / 1024.0));
    }
    let mut file = fs::File::create(&partial).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = response.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
        let mut p = progress.lock().unwrap();
        p.downloaded += read as u64;
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        p.speed = p.downloaded as f64 / elapsed;
        p.eta_secs = if p.speed > 0.0 && total > 0 {
            (total.saturating_sub(p.downloaded)) as f64 / p.speed
        } else {
            0.0
        };
    }
    drop(file);
    fs::rename(&partial, &archive).map_err(|e| e.to_string())?;
    progress
        .lock()
        .unwrap()
        .push("Архив скачан, распаковываю".to_string());

    progress.lock().unwrap().push(format!(
        "Распаковываю прямо в корень с заменой файлов: {}",
        install_root.display()
    ));
    // `-aoa` = overwrite all existing files without asking; `-y` answers the
    // remaining prompts.  The archive must replace the old DLC files in place.
    let output = Command::new(seven_zip())
        .arg("x")
        .arg(&archive)
        .arg(format!("-o{}", install_root.display()))
        .arg("-aoa")
        .arg("-y")
        .output()
        .map_err(|e| format!("7-Zip не запустился: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "7-Zip завершился с ошибкой: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let _ = fs::remove_dir_all(&temp_dir);
    let mut p = progress.lock().unwrap();
    p.push("Готово: файлы извлечены в корень игры, существующие перезаписаны".to_string());
    p.push(format!("Версия DLC: {}", meta.version));
    Ok(())
}

fn path_size(path: &Path) -> u64 {
    if path.is_dir() {
        fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| path_size(&entry.path()))
                    .sum()
            })
            .unwrap_or(0)
    } else {
        fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
    }
}

/// Names produced by the two PlayGround pages.  Anything else in Downloads
/// (including other people's archives) must stay untouched.
pub fn is_download_artifact(name: &str) -> bool {
    let lower = name.to_lowercase();
    let ours = lower.starts_with("ets2_dlc_maps_") || lower.starts_with("ats_dlc_maps_");
    ours && (lower.ends_with(".rar")
        || lower.ends_with(".zip")
        || lower.ends_with(".part")
        || lower.ends_with(".rar.part")
        || lower.ends_with(".torrent"))
}

fn cleanup_dir(dir: &Path, temp_dirs: bool, docs_artifacts: bool) -> (usize, u64) {
    let mut removed = 0usize;
    let mut bytes = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (removed, bytes);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_lowercase();
        let is_temp = temp_dirs && lower.starts_with("ets2_dlc_");
        let is_doc = docs_artifacts && is_download_artifact(&name);
        if !is_temp && !is_doc {
            continue;
        }
        let path = entry.path();
        let size = path_size(&path);
        let result = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if result.is_ok() {
            removed += 1;
            bytes += size;
        }
    }
    (removed, bytes)
}

/// Remove everything left behind by previous DLC downloads: temporary
/// archives/partials, browser Downloads and legacy archives in `mod`.
pub fn cleanup_downloads(docs: &str) -> Result<(usize, u64), String> {
    let mut removed = 0usize;
    let mut bytes = 0u64;

    let (n, b) = cleanup_dir(&std::env::temp_dir(), true, false);
    removed += n;
    bytes += b;

    if let Some(downloads) = dirs::download_dir() {
        let (n, b) = cleanup_dir(&downloads, false, true);
        removed += n;
        bytes += b;
    }

    if !docs.is_empty() {
        let (n, b) = cleanup_dir(&PathBuf::from(docs).join("mod"), false, true);
        removed += n;
        bytes += b;
    }
    Ok((removed, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_artifact_names_are_recognized() {
        assert!(is_download_artifact("ETS2_dlc_maps_1.62.3.2s.rar"));
        assert!(is_download_artifact("ATS_dlc_maps_1.62.2.2s.rar.part"));
        assert!(is_download_artifact("ets2_dlc_maps_x.zip"));
        assert!(!is_download_artifact("my_mod.scs"));
        assert!(!is_download_artifact("random.rar"));
    }

    #[test]
    fn cleanup_removes_only_our_download_leftovers() {
        let tag = format!(
            "ets2_dlc_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(&tag);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("old.rar"), b"archive").unwrap();
        let keep = std::env::temp_dir().join(format!("keep_me_{tag}.txt"));
        fs::write(&keep, b"keep").unwrap();

        let (removed, bytes) = cleanup_downloads("").unwrap();
        assert!(removed >= 1);
        assert!(bytes >= 7);
        assert!(!dir.exists());
        assert!(keep.exists());
        fs::remove_file(keep).unwrap();
    }

    #[test]
    fn parses_page_metadata() {
        let html = r#"<title>ETS 2 DLC Unlocker [1.62.3.3s STEAM] {NicholasPooh}</title>
            data-post-id="1660372"
            <pg-file data-name="ETS2_dlc_maps_1.62.3.2s.rar" data-file-id="448839"></pg-file>"#;
        let file_id = capture(&Regex::new(r#"data-file-id="(\d+)""#).unwrap(), html).unwrap();
        let file_name = capture(&Regex::new(r#"data-name="([^"]+)""#).unwrap(), html).unwrap();
        let post_id = capture(&Regex::new(r#"data-post-id="(\d+)""#).unwrap(), html).unwrap();
        let version = capture(
            &Regex::new(r"\[([0-9][0-9.]*[a-z]?)\s+STEAM\]").unwrap(),
            html,
        )
        .unwrap();
        assert_eq!(file_id, "448839");
        assert_eq!(post_id, "1660372");
        assert_eq!(file_name, "ETS2_dlc_maps_1.62.3.2s.rar");
        assert_eq!(version, "1.62.3.3s");
        assert!(page_url("ats").contains("american_truck_simulator"));
        assert!(page_url("ets2").contains("euro_truck_simulator_2"));
    }
}
