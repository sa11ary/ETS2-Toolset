//! Lightweight mod/game version helpers ported from `src/version_check.py`.
//!
//! Pure parsing is shared by the UI; the Windows executable version lookup is
//! intentionally isolated so it can fail closed without touching game files.

use regex::Regex;

const VERSION_RE: &str = r"(\d{1,2})[._-](\d{1,3})(?:[._-](\d{1,3}))?";
const GAME_VERSION_RE: &str = r"1\.(\d{1,3})(?:\.(\d{1,3}))?";

/// First `a.b[.c]` version in arbitrary text (same shape as Python).
pub fn parse_version(text: &str) -> Vec<u32> {
    if text.is_empty() {
        return Vec::new();
    }
    let Ok(regex) = Regex::new(VERSION_RE) else {
        return Vec::new();
    };
    for capture in regex.captures_iter(text) {
        let Some(whole) = capture.get(0) else {
            continue;
        };
        if whole.start() > 0
            && text[..whole.start()]
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_digit())
        {
            continue;
        }
        let mut result = Vec::new();
        for part in capture.iter().skip(1).flatten() {
            result.push(part.as_str().parse::<u32>().unwrap_or(0));
        }
        return result;
    }
    Vec::new()
}

/// Explicit SCS build (`1.x[.y]`), ignoring mod-specific version numbers.
pub fn game_target_version(text: &str) -> Vec<u32> {
    if text.is_empty() {
        return Vec::new();
    }
    let Ok(regex) = Regex::new(GAME_VERSION_RE) else {
        return Vec::new();
    };
    for capture in regex.captures_iter(text) {
        let Some(whole) = capture.get(0) else {
            continue;
        };
        let before_digit = whole.start() > 0
            && text[..whole.start()]
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_digit());
        let after_digit = text[whole.end()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
        if before_digit || after_digit {
            continue;
        }
        return vec![
            1,
            capture
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(0),
            capture
                .get(2)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(0),
        ];
    }
    Vec::new()
}

pub fn format_version(value: &[u32]) -> String {
    value
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

/// `(badge, tooltip)` exactly as Python's `version_status`.
pub fn version_status(
    mod_version: &str,
    mod_name: &str,
    game_ver: &str,
    description: &str,
) -> (String, String) {
    let own = {
        let value = parse_version(mod_version);
        if value.is_empty() {
            parse_version(mod_name)
        } else {
            value
        }
    };
    let target = game_target_version(&format!("{mod_name} {mod_version} {description}"));
    let game = parse_version(game_ver);

    if !target.is_empty() {
        let label = if target.get(2).copied().unwrap_or(0) == 0 {
            format_version(&target[..target.len().min(2)])
        } else {
            format_version(&target)
        };
        if game.len() < 2 {
            return (
                label.clone(),
                format!("Мод заявлен под {label}; версия игры не определена"),
            );
        }
        if target[..2] == game[..2] {
            return (
                label.clone(),
                format!(
                    "Мод под игру {label} — совпадает с текущей {}",
                    format_version(&game[..2])
                ),
            );
        }
        let direction = if target[..2] < game[..2] {
            "старый"
        } else {
            "новее"
        };
        return (
            label.clone(),
            format!(
                "Мод под {label} — {direction} текущей игры {}",
                format_version(&game[..2])
            ),
        );
    }

    if !own.is_empty() {
        let body = if own.get(2).copied().unwrap_or(0) == 0 {
            format_version(&own[..own.len().min(2)])
        } else {
            format_version(&own)
        };
        return (
            format!("v{body}"),
            format!(
                "Версия мода {body}. Под какую игру — не указано; номер мода не равен номеру игры"
            ),
        );
    }
    (
        "версия?".to_string(),
        "Версия не указана в имени файла или манифесте".to_string(),
    )
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(filename: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(filename: *const u16, handle: u32, len: u32, data: *mut u8) -> i32;
        fn VerQueryValueW(
            block: *const u8,
            sub_block: *const u16,
            buffer: *mut *mut u8,
            len: *mut u32,
        ) -> i32;
    }

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Product/EXECUTABLE version from the Win32 version resource.
    pub fn exe_version(path: &std::path::Path) -> String {
        let name = wide(path.as_os_str());
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), &mut handle) };
        if size == 0 {
            return String::new();
        }
        let mut buffer = vec![0u8; size as usize];
        if unsafe { GetFileVersionInfoW(name.as_ptr(), handle, size, buffer.as_mut_ptr()) } == 0 {
            return String::new();
        }
        let root: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        if unsafe { VerQueryValueW(buffer.as_ptr(), root.as_ptr(), &mut pointer, &mut length) } == 0
            || pointer.is_null()
            || (length as usize) < std::mem::size_of::<[u32; 13]>()
        {
            return String::new();
        }
        let info = unsafe { std::slice::from_raw_parts(pointer as *const u32, 13) };
        format!(
            "{}.{}.{}.{}",
            info[2] >> 16,
            info[2] & 0xffff,
            info[3] >> 16,
            info[3] & 0xffff
        )
    }
}

#[cfg(not(windows))]
mod windows_impl {
    pub fn exe_version(_path: &std::path::Path) -> String {
        String::new()
    }
}

pub use windows_impl::exe_version;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mod_and_game_versions() {
        assert_eq!(parse_version("ProMods 2.84"), vec![2, 84]);
        assert_eq!(parse_version("v1.62.2"), vec![1, 62, 2]);
        assert!(parse_version("no version here").is_empty());
        assert_eq!(game_target_version("map for 1.62.2"), vec![1, 62, 2]);
        assert!(game_target_version("version 12.62").is_empty());
    }

    #[test]
    fn version_status_reports_match_and_direction() {
        let (badge, tip) = version_status("2.84", "ProMods 2.84", "1.62.2.2", "for 1.62");
        assert_eq!(badge, "1.62");
        assert!(tip.contains("совпадает"));

        let (badge, tip) = version_status("", "Old Map 1.60", "1.62.2.2", "");
        assert_eq!(badge, "1.60");
        assert!(tip.contains("старый"));

        let (badge, tip) = version_status("2.84", "ProMods", "", "");
        assert_eq!(badge, "v2.84");
        assert!(tip.contains("не равен номеру игры"));
    }
}
