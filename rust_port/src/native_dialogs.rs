//! Native Windows dialog helpers used by the Rust port.
//!
//! Thin wrappers around the Win32 common-item dialogs, `IFileDialog`-less
//! folder picker, colour picker, message box, beep and `ShellExecuteW`.  Every
//! public function is fallible: cancelling a dialog or an API failure yields
//! `None`, an empty vector or `false` - none of them panic.
//!
//! The module is Windows-only.  On other targets the same API is present but
//! returns neutral values so the crate still builds.

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, RPC_E_CHANGED_MODE, S_OK};
    use windows_sys::Win32::System::Com::{CoInitialize, CoTaskMemFree, CoUninitialize};
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        ChooseColorW, GetOpenFileNameW, GetSaveFileNameW, CC_ANYCOLOR, CC_RGBINIT, CHOOSECOLORW,
        OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
        OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, ShellExecuteW, BFFM_INITIALIZED,
        BFFM_SETSELECTIONW, BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, SendMessageW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION,
        MB_ICONWARNING, MB_YESNO, SW_SHOWNORMAL,
    };

    // ---------------------------------------------------------------------
    // UTF-16 / parsing helpers (also unit-tested below).
    // ---------------------------------------------------------------------

    /// Encode `s` as a NUL-terminated UTF-16 string.  An embedded NUL in the
    /// input truncates the string, mirroring how Win32 reads C strings.
    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16()
            .take_while(|&unit| unit != 0)
            .chain(std::iter::once(0))
            .collect()
    }

    /// Read the first NUL-terminated string out of a Win32 output buffer.
    fn read_wide(buf: &[u16]) -> Option<String> {
        let end = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
        if end == 0 {
            None
        } else {
            Some(String::from_utf16_lossy(&buf[..end]))
        }
    }

    /// Split a double-NUL-terminated Win32 string buffer into its parts.
    fn nul_strings(buf: &[u16]) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = Vec::new();
        for &unit in buf {
            if unit == 0 {
                if current.is_empty() {
                    break;
                }
                parts.push(String::from_utf16_lossy(&current));
                current.clear();
            } else {
                current.push(unit);
            }
        }
        parts
    }

    /// Join a file name returned by a multi-select dialog to its directory.
    /// Already-absolute names (drive-qualified or rooted) are left untouched.
    fn join_path(dir: &str, name: &str) -> String {
        if name.is_empty() {
            return String::new();
        }
        if name.starts_with('\\')
            || name.starts_with('/')
            || (name.len() > 1 && name.as_bytes()[1] == b':')
        {
            return name.to_string();
        }
        if dir.is_empty() {
            return name.to_string();
        }
        if dir.ends_with('\\') || dir.ends_with('/') {
            format!("{dir}{name}")
        } else {
            format!("{dir}\\{name}")
        }
    }

    /// Parse the `OFN_ALLOWMULTISELECT` buffer: either a single full path, or
    /// a directory followed by file names that need to be joined to it.
    fn parse_multi_select(buf: &[u16]) -> Vec<String> {
        let parts = nul_strings(buf);
        match parts.len() {
            0 => Vec::new(),
            1 => vec![parts[0].clone()],
            _ => {
                let dir = &parts[0];
                parts[1..]
                    .iter()
                    .map(|name| join_path(dir, name))
                    .filter(|path| !path.is_empty())
                    .collect()
            }
        }
    }

    /// Split an optional initial path into `(initial_dir, prefilled_name)`.
    /// A bare value without separators is treated as an initial directory.
    fn split_initial(initial: Option<&str>) -> (Option<String>, Option<String>) {
        let text = initial.unwrap_or("").trim();
        if text.is_empty() {
            return (None, None);
        }
        match text.rfind(['\\', '/']) {
            Some(index) => {
                let dir = &text[..index];
                let name = &text[index + 1..];
                (
                    if dir.is_empty() {
                        None
                    } else {
                        Some(dir.to_string())
                    },
                    if name.is_empty() {
                        None
                    } else {
                        Some(name.to_string())
                    },
                )
            }
            None => (Some(text.to_string()), None),
        }
    }

    /// Convert a WinForms/tk-style filter into `(display, pattern)` pairs.
    ///
    /// Accepts `*.json`, `Скриншоты *.png;*.jpg`, `Images (*.png;*.jpg)` and
    /// `|`-separated combinations of those forms.
    fn filter_pairs(filter: &str) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        for raw in filter.split('|') {
            let segment = raw.trim();
            if segment.is_empty() {
                continue;
            }
            let pair = if let Some(open) = segment.find('(') {
                if let Some(close) = segment[open + 1..].find(')') {
                    let pattern = segment[open + 1..open + 1 + close].trim();
                    let label = segment[..open].trim();
                    if pattern.is_empty() {
                        (label.to_string(), "*.*".to_string())
                    } else if label.is_empty() {
                        (pattern.to_string(), pattern.to_string())
                    } else {
                        (label.to_string(), pattern.to_string())
                    }
                } else {
                    (segment.to_string(), segment.to_string())
                }
            } else if let Some(index) = segment.find(char::is_whitespace) {
                let (label, tail) = segment.split_at(index);
                let pattern = tail.trim();
                if pattern.is_empty() {
                    (segment.to_string(), "*.*".to_string())
                } else {
                    (label.to_string(), pattern.to_string())
                }
            } else {
                (segment.to_string(), segment.to_string())
            };
            pairs.push(pair);
        }
        if pairs.is_empty() {
            pairs.push(("All files".to_string(), "*.*".to_string()));
        }
        pairs
    }

    /// Build the double-NUL-terminated filter buffer expected by
    /// `OPENFILENAMEW.lpstrFilter`.
    fn filter_to_wide(filter: &str) -> Vec<u16> {
        let mut out = Vec::new();
        for (label, pattern) in filter_pairs(filter) {
            out.extend(label.encode_utf16());
            out.push(0);
            out.extend(pattern.encode_utf16());
            out.push(0);
        }
        out.push(0);
        out
    }

    /// Parse `#RRGGBB`, `#RRGGBBAA` (egui's `Color32::to_hex`), `RRGGBB`,
    /// `#RGB` or `0xRRGGBB` into RGB bytes.  Alpha is ignored because the
    /// Windows colour dialog only selects RGB.
    fn parse_hex_color(input: &str) -> Option<(u8, u8, u8)> {
        let text = input
            .trim()
            .trim_start_matches('#')
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        // Byte slicing below is only safe for ASCII input.
        if !text.is_ascii() {
            return None;
        }
        match text.len() {
            6 | 8 => Some((
                u8::from_str_radix(&text[0..2], 16).ok()?,
                u8::from_str_radix(&text[2..4], 16).ok()?,
                u8::from_str_radix(&text[4..6], 16).ok()?,
            )),
            3 => {
                let r = u8::from_str_radix(&text[0..1], 16).ok()?;
                let g = u8::from_str_radix(&text[1..2], 16).ok()?;
                let b = u8::from_str_radix(&text[2..3], 16).ok()?;
                Some((r * 17, g * 17, b * 17))
            }
            _ => None,
        }
    }

    /// Format a COLORREF (`0x00BBGGRR`) as `#RRGGBB`.
    fn format_colorref(color: u32) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            color & 0xFF,
            (color >> 8) & 0xFF,
            (color >> 16) & 0xFF
        )
    }

    // ---------------------------------------------------------------------
    // COM lifetime for the shell folder picker.
    // ---------------------------------------------------------------------

    struct ComGuard {
        /// Only true when *we* initialized this thread's STA; a second
        /// CoInitialize (S_FALSE) or an MTA thread (RPC_E_CHANGED_MODE) must
        /// not be uninitialized by us.
        owned: bool,
    }

    impl ComGuard {
        fn new() -> Self {
            let hr = unsafe { CoInitialize(ptr::null()) };
            Self {
                owned: hr == S_OK && hr != RPC_E_CHANGED_MODE,
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.owned {
                unsafe { CoUninitialize() };
            }
        }
    }

    // ---------------------------------------------------------------------
    // Common file dialogs.
    // ---------------------------------------------------------------------

    /// Run `GetOpenFileNameW` / `GetSaveFileNameW` and return the raw buffer.
    fn run_file_dialog(
        title: &str,
        filter: &str,
        initial: Option<&str>,
        default_name: &str,
        save: bool,
        multi: bool,
        capacity: usize,
    ) -> Option<Vec<u16>> {
        let _com = ComGuard::new();
        let title_wide = to_wide(title);
        let filter_wide = filter_to_wide(filter);
        let (initial_dir, initial_name) = split_initial(initial);
        let initial_wide = initial_dir.map(|dir| to_wide(&dir));

        let mut file_wide = vec![0u16; capacity.max(256)];
        let prefill = if default_name.is_empty() {
            initial_name.unwrap_or_default()
        } else {
            default_name.to_string()
        };
        if !prefill.is_empty() {
            let name_wide = to_wide(&prefill);
            let count = name_wide.len().min(file_wide.len());
            file_wide[..count].copy_from_slice(&name_wide[..count]);
        }

        let mut options = OPENFILENAMEW::default();
        options.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        options.hwndOwner = ptr::null_mut();
        options.lpstrFilter = filter_wide.as_ptr();
        options.nFilterIndex = 1;
        options.lpstrFile = file_wide.as_mut_ptr();
        options.nMaxFile = file_wide.len() as u32;
        options.lpstrInitialDir = initial_wide
            .as_ref()
            .map_or(ptr::null(), |wide| wide.as_ptr());
        options.lpstrTitle = title_wide.as_ptr();

        let mut flags = OFN_EXPLORER | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
        if save {
            flags |= OFN_OVERWRITEPROMPT;
        } else {
            flags |= OFN_FILEMUSTEXIST;
        }
        if multi {
            flags |= OFN_ALLOWMULTISELECT;
        }
        options.Flags = flags;

        let ok = unsafe {
            if save {
                GetSaveFileNameW(&mut options)
            } else {
                GetOpenFileNameW(&mut options)
            }
        };
        if ok == 0 {
            None
        } else {
            Some(file_wide)
        }
    }

    /// Show a folder picker.  `initial` is used as the initial selection.
    pub fn pick_folder(title: &str, initial: Option<&str>) -> Option<String> {
        let _com = ComGuard::new();
        let title_wide = to_wide(title);
        let initial_wide = initial.map(to_wide);
        let mut display = vec![0u16; 512];

        let mut info = BROWSEINFOW::default();
        info.hwndOwner = ptr::null_mut();
        info.pszDisplayName = display.as_mut_ptr();
        info.lpszTitle = title_wide.as_ptr();
        info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX;
        if let Some(ref wide) = initial_wide {
            info.lpfn = Some(browse_callback);
            info.lParam = wide.as_ptr() as LPARAM;
        }

        let pidl = unsafe { SHBrowseForFolderW(&info) };
        if pidl.is_null() {
            return None;
        }
        let mut path = vec![0u16; 32_768];
        let converted = unsafe { SHGetPathFromIDListW(pidl, path.as_mut_ptr()) };
        let result = if converted == 0 {
            None
        } else {
            read_wide(&path)
        };
        unsafe { CoTaskMemFree(pidl as *const c_void) };
        result
    }

    /// Apply the initial selection once the folder browse dialog is ready.
    unsafe extern "system" fn browse_callback(
        hwnd: HWND,
        umsg: u32,
        _lparam: LPARAM,
        lpdata: LPARAM,
    ) -> i32 {
        if umsg == BFFM_INITIALIZED && lpdata != 0 {
            unsafe { SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, lpdata) };
        }
        0
    }

    /// Show a single-file open dialog.
    pub fn pick_open_file(title: &str, filter: &str, initial: Option<&str>) -> Option<String> {
        let buffer = run_file_dialog(title, filter, initial, "", false, false, 4_096)?;
        read_wide(&buffer)
    }

    /// Show a multi-select open dialog.  Returns an empty vector on cancel.
    pub fn pick_open_files(title: &str, filter: &str, initial: Option<&str>) -> Vec<String> {
        // 64 KiB of UTF-16 covers very large selections without a retry loop.
        run_file_dialog(title, filter, initial, "", false, true, 65_536)
            .map(|buffer| parse_multi_select(&buffer))
            .unwrap_or_default()
    }

    /// Show a save dialog pre-filled with `default_name`.
    pub fn pick_save_file(
        title: &str,
        default_name: &str,
        filter: &str,
        initial: Option<&str>,
    ) -> Option<String> {
        let buffer = run_file_dialog(title, filter, initial, default_name, true, false, 4_096)?;
        read_wide(&buffer)
    }

    // ---------------------------------------------------------------------
    // Colour picker, beeps, message box, shell association.
    // ---------------------------------------------------------------------

    /// Show the Choose Color dialog, returning `#RRGGBB`.
    pub fn pick_color(initial_hex: &str) -> Option<String> {
        let _com = ComGuard::new();
        let (r, g, b) = parse_hex_color(initial_hex)?;
        let mut custom_colors = [0u32; 16];
        let mut color = CHOOSECOLORW::default();
        color.lStructSize = size_of::<CHOOSECOLORW>() as u32;
        // COLORREF stores 0x00BBGGRR.
        color.rgbResult = r as COLORREF | ((g as COLORREF) << 8) | ((b as COLORREF) << 16);
        color.lpCustColors = custom_colors.as_mut_ptr();
        color.Flags = CC_RGBINIT | CC_ANYCOLOR;
        if unsafe { ChooseColorW(&mut color) } == 0 {
            None
        } else {
            Some(format_colorref(color.rgbResult))
        }
    }

    /// Atomically replace `to` with `from` (`os.replace` equivalent).
    pub fn atomic_replace(from: &Path, to: &Path) -> bool {
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};
        let from_wide: Vec<u16> = from
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let to_wide: Vec<u16> = to
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MoveFileExW(
                from_wide.as_ptr(),
                to_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING,
            ) != 0
        }
    }

    /// Play a standard system sound: 0 = information, 1 = warning, 2 = error.
    pub fn message_beep(kind: u8) {
        let style = match kind {
            1 => MB_ICONWARNING,
            2 => MB_ICONERROR,
            _ => MB_ICONINFORMATION,
        };
        unsafe { MessageBeep(style) };
    }

    /// Show a Yes/No message box; returns `true` only for IDYES.
    pub fn confirm(title: &str, message: &str) -> bool {
        let title_wide = to_wide(title);
        let message_wide = to_wide(message);
        let answer = unsafe {
            MessageBoxW(
                ptr::null_mut(),
                message_wide.as_ptr(),
                title_wide.as_ptr(),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        answer == IDYES
    }

    /// Poll a virtual key globally (`GetAsyncKeyState` high bit).
    pub fn async_key_down(vk: u16) -> bool {
        let state = unsafe { GetAsyncKeyState(vk as i32) };
        (state as u16 & 0x8000) != 0
    }

    /// Open a file/folder/URL through its shell association.
    pub fn open_url(path: &str) -> bool {
        open_url_result(path).is_ok()
    }

    /// Open a file/folder/URL, returning Python-like `OSError` text on failure.
    pub fn open_url_result(path: &str) -> Result<(), String> {
        let _com = ComGuard::new();
        let verb = to_wide("open");
        let target = to_wide(path);
        let instance = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = instance as i32;
        if code > 32 {
            return Ok(());
        }
        let message = std::io::Error::from_raw_os_error(code).to_string();
        Err(format!("[WinError {code}] {message}: '{path}'"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn wide(parts: &[&str]) -> Vec<u16> {
            let mut out = Vec::new();
            for part in parts {
                out.extend(part.encode_utf16());
                out.push(0);
            }
            out.push(0);
            out
        }

        #[test]
        fn converts_plain_pattern_filter() {
            assert_eq!(
                filter_pairs("*.json"),
                vec![("*.json".into(), "*.json".into())]
            );
            let expected = wide(&["*.json", "*.json"]);
            assert_eq!(filter_to_wide("*.json"), expected);
        }

        #[test]
        fn converts_labeled_cyrillic_filter() {
            assert_eq!(
                filter_pairs("Скриншоты *.png;*.jpg"),
                vec![("Скриншоты".into(), "*.png;*.jpg".into())]
            );
            assert_eq!(
                filter_to_wide("Скриншоты *.png;*.jpg"),
                wide(&["Скриншоты", "*.png;*.jpg"])
            );
        }

        #[test]
        fn converts_parenthesized_and_multiple_filters() {
            assert_eq!(
                filter_pairs("Images (*.png;*.jpg)|Text *.txt|*.md"),
                vec![
                    ("Images".into(), "*.png;*.jpg".into()),
                    ("Text".into(), "*.txt".into()),
                    ("*.md".into(), "*.md".into()),
                ]
            );
            assert_eq!(filter_pairs(""), vec![("All files".into(), "*.*".into())]);
        }

        #[test]
        fn parses_single_and_multiple_selections() {
            assert_eq!(
                parse_multi_select(&wide(&[r"C:\Pics\one.png"])),
                vec![r"C:\Pics\one.png".to_string()]
            );
            assert_eq!(
                parse_multi_select(&wide(&[r"C:\Pics", "one.png", "фото.jpg"])),
                vec![
                    r"C:\Pics\one.png".to_string(),
                    r"C:\Pics\фото.jpg".to_string(),
                ]
            );
            assert!(parse_multi_select(&[0, 0]).is_empty());
        }

        #[test]
        fn splits_initial_path() {
            assert_eq!(
                split_initial(Some(r"C:\Pics\one.png")),
                (Some(r"C:\Pics".into()), Some("one.png".into()))
            );
            assert_eq!(
                split_initial(Some("C:\\Pics\\")),
                (Some("C:\\Pics".into()), None)
            );
            assert_eq!(
                split_initial(Some("Pictures")),
                (Some("Pictures".into()), None)
            );
            assert_eq!(split_initial(None), (None, None));
        }

        #[test]
        fn parses_and_formats_colors() {
            assert_eq!(parse_hex_color("#A1B2C3"), Some((0xA1, 0xB2, 0xC3)));
            assert_eq!(parse_hex_color("A1B2C3"), Some((0xA1, 0xB2, 0xC3)));
            assert_eq!(parse_hex_color("#F0A"), Some((0xFF, 0x00, 0xAA)));
            assert_eq!(parse_hex_color("0xA1B2C3"), Some((0xA1, 0xB2, 0xC3)));
            assert_eq!(parse_hex_color("#A1B2C3D4"), Some((0xA1, 0xB2, 0xC3)));
            assert_eq!(parse_hex_color("#67d58aff"), Some((0x67, 0xD5, 0x8A)));
            assert_eq!(parse_hex_color("nope"), None);
            assert_eq!(format_colorref(0x00C3_B2_A1), "#A1B2C3");
        }
    }
}

#[cfg(not(windows))]
mod fallback {
    use std::path::Path;

    /// Folder picker (unavailable off Windows).
    pub fn pick_folder(_title: &str, _initial: Option<&str>) -> Option<String> {
        None
    }

    /// Single-file open dialog (unavailable off Windows).
    pub fn pick_open_file(_title: &str, _filter: &str, _initial: Option<&str>) -> Option<String> {
        None
    }

    /// Multi-file open dialog (unavailable off Windows).
    pub fn pick_open_files(_title: &str, _filter: &str, _initial: Option<&str>) -> Vec<String> {
        Vec::new()
    }

    /// Save dialog (unavailable off Windows).
    pub fn pick_save_file(
        _title: &str,
        _default_name: &str,
        _filter: &str,
        _initial: Option<&str>,
    ) -> Option<String> {
        None
    }

    /// Colour picker (unavailable off Windows).
    pub fn pick_color(_initial_hex: &str) -> Option<String> {
        None
    }

    /// Best-effort atomic replace off Windows.
    pub fn atomic_replace(from: &Path, to: &Path) -> bool {
        std::fs::rename(from, to).is_ok()
    }

    /// System beep (unavailable off Windows).
    pub fn message_beep(_kind: u8) {}

    /// Yes/No message box (unavailable off Windows).
    pub fn confirm(_title: &str, _message: &str) -> bool {
        false
    }

    /// Global key poll (unavailable off Windows).
    pub fn async_key_down(_vk: u16) -> bool {
        false
    }

    /// Shell execute (unavailable off Windows).
    pub fn open_url(_path: &str) -> bool {
        false
    }

    /// Shell execute result (unavailable off Windows).
    pub fn open_url_result(_path: &str) -> Result<(), String> {
        Err("[WinError 50] The request is not supported".to_string())
    }
}

#[cfg(windows)]
pub use win32::{
    async_key_down, atomic_replace, confirm, message_beep, open_url, open_url_result, pick_color,
    pick_folder, pick_open_file, pick_open_files, pick_save_file,
};

#[cfg(not(windows))]
pub use fallback::{
    async_key_down, atomic_replace, confirm, message_beep, open_url, open_url_result, pick_color,
    pick_folder, pick_open_file, pick_open_files, pick_save_file,
};
