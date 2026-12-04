//! Port of Python `src/order_import.py`.
//!
//! Covers importing an order from another profile's `profile.sii` and from
//! screenshots (Windows OCR through the bundled `ocr_lines.ps1`), plus the
//! fuzzy matching used by the import preview.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;

use crate::mod_order::ScannedMod;

/// Exact contents of the PowerShell helper shipped with the Python app.
const OCR_SCRIPT: &str = include_str!("../../src/ocr_lines.ps1");
const OCR_TIMEOUT: Duration = Duration::from_secs(120);

/// `(recognized name, matched installed mod, similarity score)`.
pub type OrderMatch = (String, Option<ScannedMod>, f64);

static SCRIPTS: AtomicU64 = AtomicU64::new(0);

fn cached_regex(pattern: &'static str) -> &'static Regex {
    match pattern {
        PROFILE_RE_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(PROFILE_RE).unwrap())
        }
        DOTTED_VERSION_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(DOTTED_VERSION_RE).unwrap())
        }
        V_VERSION_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(V_VERSION_RE).unwrap())
        }
        NON_WORD_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(NON_WORD_RE).unwrap())
        }
        WHITESPACE_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(WHITESPACE_RE).unwrap())
        }
        LIST_PREFIX_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(LIST_PREFIX_RE).unwrap())
        }
        DIGITS_KEY => {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(DIGITS_RE).unwrap())
        }
        _ => unreachable!("unknown cached regex"),
    }
}

const PROFILE_RE: &str = r#"active_mods\[(\d+)\]\s*:\s*"([^"]+)""#;
const PROFILE_RE_KEY: &str = "profile";
const DOTTED_VERSION_RE: &str = r"\bv?\d+\.\d+(?:\.\d+)*\b";
const DOTTED_VERSION_KEY: &str = "dotted_version";
const V_VERSION_RE: &str = r"\b(?:v|ver|version)\s*\d+\b";
const V_VERSION_KEY: &str = "v_version";
const NON_WORD_RE: &str = r"[\W_]+";
const NON_WORD_KEY: &str = "non_word";
const WHITESPACE_RE: &str = r"\s+";
const WHITESPACE_KEY: &str = "whitespace";
const LIST_PREFIX_RE: &str = r"^\s*[\d#•\-–. )]+";
const LIST_PREFIX_KEY: &str = "list_prefix";
const DIGITS_RE: &str = r"(\d+)";
const DIGITS_KEY: &str = "digits";

/// Python `read_profile_order`: keys in numeric index order.
pub fn read_profile_keys(path: &str) -> Result<Vec<String>, String> {
    // Windows accepts both `/` and `\` in paths, so `PathBuf` is enough here.
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err("Файл profile.sii не найден".to_string());
    }
    let raw = fs::read(&path).map_err(|err| err.to_string())?;
    if raw.starts_with(b"BSII") {
        return Err("Этот profile.sii зашифрован. Нужен текстовый формат".to_string());
    }
    let content = String::from_utf8_lossy(&raw);
    let mut pairs: Vec<(String, String)> = cached_regex(PROFILE_RE_KEY)
        .captures_iter(&content)
        .map(|cap| (cap[1].to_string(), cap[2].to_string()))
        .collect();
    pairs.sort_by(|a, b| cmp_numeric_strings(&a.0, &b.0));
    Ok(pairs.into_iter().map(|(_, value)| value).collect())
}

/// Python-style arbitrary precision ordering for digit-only strings.
fn cmp_numeric_strings(left: &str, right: &str) -> Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

/// Python `read_photo_order(paths, reverse=False)`.
pub fn read_photo_order(paths: &[String]) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut sorted: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    sorted.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));

    let mut lines: Vec<String> = Vec::new();
    for path in sorted {
        for line in read_one_photo(&path)? {
            if let Some(previous) = lines.last() {
                if similarity(&core_name(&line), &core_name(previous)) > 0.9 {
                    continue;
                }
            }
            lines.push(line);
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut unique = Vec::new();
    for line in lines {
        let key = core_name(&line);
        if !key.is_empty() && seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        unique.push(line);
    }
    Ok(unique)
}

fn read_one_photo(path: &Path) -> Result<Vec<String>, String> {
    if !path.exists() {
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(format!("Файл изображения не найден: {name}"));
    }
    // English OCR handles almost all mod names; a Russian pass is used as a
    // fallback and the more readable line wins, exactly as in Python.
    let en = run_ocr(path, None)?;
    let ru = run_ocr(path, Some("ru-RU")).unwrap_or_default();
    let mut result = Vec::new();
    for index in 0..en.len().max(ru.len()) {
        let a = en.get(index).map(String::as_str).unwrap_or("");
        let b = ru.get(index).map(String::as_str).unwrap_or("");
        let chosen = if readability(a) >= readability(b) {
            a
        } else {
            b
        };
        let chosen = cached_regex(LIST_PREFIX_KEY)
            .replace(chosen, "")
            .trim()
            .to_string();
        if !chosen.is_empty() {
            result.push(chosen);
        }
    }
    Ok(result)
}

fn run_ocr(image: &Path, language: Option<&str>) -> Result<Vec<String>, String> {
    let script = write_ocr_script()?;
    let mut command = Command::new("powershell.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script)
        .arg("-Image")
        .arg(image);
    if let Some(language) = language {
        command.arg("-Language").arg(language);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = fs::remove_file(&script);
            return Err(format!("OCR завершился с ошибкой: {err}"));
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = fs::remove_file(&script);
            return Err("OCR завершился с ошибкой".to_string());
        }
    };
    let stderr = match child.stderr.take() {
        Some(stderr) => stderr,
        None => {
            let _ = child.kill();
            let _ = fs::remove_file(&script);
            return Err("OCR завершился с ошибкой".to_string());
        }
    };
    let stdout_thread = thread::spawn(move || {
        let mut stdout = stdout;
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let stderr_thread = thread::spawn(move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                let _ = fs::remove_file(&script);
                return Err(format!("OCR завершился с ошибкой: {err}"));
            }
        }
        if started.elapsed() >= OCR_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            let _ = fs::remove_file(&script);
            return Err("OCR завершился с ошибкой".to_string());
        }
        thread::sleep(Duration::from_millis(50));
    };

    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    let _ = fs::remove_file(&script);

    if !status.success() {
        let detail: String = String::from_utf8_lossy(&stderr_bytes)
            .trim()
            .chars()
            .take(300)
            .collect();
        return Err(if detail.is_empty() {
            "OCR завершился с ошибкой".to_string()
        } else {
            detail
        });
    }
    parse_ocr_output(&String::from_utf8_lossy(&stdout_bytes))
}

/// Decode either the bundled script's JSON array of strings, JSON objects with
/// a `text` field (one object per line if needed), or plain JSON string lines.
fn parse_ocr_output(stdout: &str) -> Result<Vec<String>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("OCR вернул некорректный ответ".to_string());
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        match value {
            Value::Array(_) | Value::Object(_) => {
                let mut lines = Vec::new();
                collect_ocr_text(&value, &mut lines);
                return Ok(lines);
            }
            // Python returns [] for any JSON that is not a list.
            _ => return Ok(Vec::new()),
        }
    }

    let mut lines = Vec::new();
    let mut parsed_any = false;
    for raw_line in trimmed.lines() {
        let raw_line = raw_line.trim();
        if raw_line.is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(raw_line)
            .map_err(|_| "OCR вернул некорректный ответ".to_string())?;
        parsed_any = true;
        collect_ocr_text(&value, &mut lines);
    }
    if parsed_any {
        Ok(lines)
    } else {
        Err("OCR вернул некорректный ответ".to_string())
    }
}

fn collect_ocr_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let text = text.trim();
            if !text.is_empty() {
                out.push(text.to_string());
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_ocr_text(value, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                let text = text.trim();
                if !text.is_empty() {
                    out.push(text.to_string());
                }
            }
        }
        _ => {}
    }
}

fn write_ocr_script() -> Result<PathBuf, String> {
    let preferred = PathBuf::from(r"C:\Users\Administrator\AppData\Local\Temp\opencode");
    let dir = if preferred.is_dir() {
        preferred
    } else {
        std::env::temp_dir()
    };
    fs::create_dir_all(&dir).map_err(|_| "ocr_lines.ps1 не найден".to_string())?;
    let nonce = SCRIPTS.fetch_add(1, AtomicOrdering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "ocr_lines_{}_{}_{}.ps1",
        std::process::id(),
        timestamp,
        nonce
    ));
    fs::write(&path, OCR_SCRIPT).map_err(|_| "ocr_lines.ps1 не найден".to_string())?;
    Ok(path)
}

/// Python `_readability`.
fn readability(text: &str) -> i32 {
    if text.is_empty() {
        return -1;
    }
    let mut score = 0i32;
    for ch in text.chars() {
        let letter = ch.is_ascii_alphabetic() || matches!(ch, 'А'..='Я' | 'а'..='я' | 'Ё' | 'ё');
        if letter {
            score += 1;
        }
        if ch == '?' {
            score -= 20;
        }
        if ch == '_' {
            score -= 5;
        }
    }
    score
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NaturalPart {
    Number(String),
    Text(String),
}

impl Ord for NaturalPart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (NaturalPart::Number(a), NaturalPart::Number(b)) => cmp_numeric_strings(a, b),
            (NaturalPart::Text(a), NaturalPart::Text(b)) => a.cmp(b),
            // `re.split` would raise TypeError for mixed parts; keep a stable
            // order instead of panicking on unusual file names.
            (NaturalPart::Number(_), NaturalPart::Text(_)) => Ordering::Less,
            (NaturalPart::Text(_), NaturalPart::Number(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for NaturalPart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn natural_parts(path: &str) -> Vec<NaturalPart> {
    let mut parts = Vec::new();
    let mut last = 0;
    for found in cached_regex(DIGITS_KEY).find_iter(path) {
        if found.start() > last {
            parts.push(NaturalPart::Text(path[last..found.start()].to_lowercase()));
        }
        parts.push(NaturalPart::Number(
            path[found.start()..found.end()].to_string(),
        ));
        last = found.end();
    }
    if last < path.len() {
        parts.push(NaturalPart::Text(path[last..].to_lowercase()));
    }
    parts
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left = natural_parts(left);
    let right = natural_parts(right);
    for (a, b) in left.iter().zip(right.iter()) {
        let ordering = a.cmp(b);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

/// Python `core_name`.
pub fn core_name(text: &str) -> String {
    let lowered = text.to_lowercase();
    let without_dotted = cached_regex(DOTTED_VERSION_KEY).replace_all(&lowered, " ");
    let without_v = cached_regex(V_VERSION_KEY).replace_all(&without_dotted, " ");
    let separated = cached_regex(NON_WORD_KEY).replace_all(&without_v, " ");
    let collapsed = cached_regex(WHITESPACE_KEY).replace_all(&separated, " ");
    collapsed
        .trim()
        .split_whitespace()
        .filter(|word| !matches!(*word, "scs" | "mod" | "pack" | "v"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Python `_similarity` (SequenceMatcher ratio plus containment/token boosts).
pub fn similarity(left: &str, right: &str) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let mut ratio = sequence_ratio(left, right);
    if left.contains(right) || right.contains(left) {
        ratio = ratio.max(0.86);
    }
    let left_tokens: HashSet<&str> = left.split_whitespace().collect();
    let right_tokens: HashSet<&str> = right.split_whitespace().collect();
    if !left_tokens.is_empty() && !right_tokens.is_empty() {
        let common = left_tokens.intersection(&right_tokens).count();
        let denominator = left_tokens.len().min(right_tokens.len()).max(1);
        ratio = ratio.max((common as f64 / denominator as f64) * 0.95);
    }
    ratio
}

/// `difflib.SequenceMatcher(None, a, b).ratio()` for character sequences.
fn sequence_ratio(left: &str, right: &str) -> f64 {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let matches = matching_block_total(&a, &b);
    (2.0 * matches as f64) / total as f64
}

fn matching_block_total(a: &[char], b: &[char]) -> usize {
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (index, ch) in b.iter().enumerate() {
        b2j.entry(*ch).or_default().push(index);
    }
    let mut bjunk: HashSet<char> = HashSet::new();
    if b.len() >= 200 {
        let threshold = b.len() / 100 + 1;
        let popular: Vec<char> = b2j
            .iter()
            .filter(|(_, indexes)| indexes.len() > threshold)
            .map(|(ch, _)| *ch)
            .collect();
        for ch in popular {
            b2j.remove(&ch);
            bjunk.insert(ch);
        }
    }

    let mut total = 0;
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, size) = find_longest_match(a, b, &b2j, &bjunk, alo, ahi, blo, bhi);
        if size == 0 {
            continue;
        }
        total += size;
        if alo < i && blo < j {
            queue.push((alo, i, blo, j));
        }
        if i + size < ahi && j + size < bhi {
            queue.push((i + size, ahi, j + size, bhi));
        }
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn find_longest_match(
    a: &[char],
    b: &[char],
    b2j: &HashMap<char, Vec<usize>>,
    bjunk: &HashSet<char>,
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let (mut best_i, mut best_j, mut best_size) = (alo, blo, 0usize);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in alo..ahi {
        let mut new_j2len = HashMap::new();
        if let Some(indexes) = b2j.get(&a[i]) {
            for &j in indexes {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j
                    .checked_sub(1)
                    .and_then(|previous| j2len.get(&previous))
                    .copied()
                    .unwrap_or(0)
                    + 1;
                new_j2len.insert(j, k);
                if k > best_size {
                    best_i = i + 1 - k;
                    best_j = j + 1 - k;
                    best_size = k;
                }
            }
        }
        j2len = new_j2len;
    }

    while best_i > alo
        && best_j > blo
        && !bjunk.contains(&b[best_j - 1])
        && a[best_i - 1] == b[best_j - 1]
    {
        best_i -= 1;
        best_j -= 1;
        best_size += 1;
    }
    while best_i + best_size < ahi
        && best_j + best_size < bhi
        && !bjunk.contains(&b[best_j + best_size])
        && a[best_i + best_size] == b[best_j + best_size]
    {
        best_size += 1;
    }
    while best_i > alo
        && best_j > blo
        && bjunk.contains(&b[best_j - 1])
        && a[best_i - 1] == b[best_j - 1]
    {
        best_i -= 1;
        best_j -= 1;
        best_size += 1;
    }
    while best_i + best_size < ahi
        && best_j + best_size < bhi
        && bjunk.contains(&b[best_j + best_size])
        && a[best_i + best_size] == b[best_j + best_size]
    {
        best_size += 1;
    }
    (best_i, best_j, best_size)
}

/// Python `match_order`: matches, then the mods left over.
pub fn match_order(
    names: &[String],
    mods: &[ScannedMod],
) -> (Vec<(String, Option<ScannedMod>, f64)>, Vec<ScannedMod>) {
    let mut used: HashSet<usize> = HashSet::new();
    let mut matches: Vec<OrderMatch> = Vec::new();
    for name in names {
        let key = core_name(name);
        let direct = Path::new(name)
            .file_name()
            .map(|value| value.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let mut best: Option<usize> = None;
        let mut best_score = 0.0f64;
        for (index, mod_entry) in mods.iter().enumerate() {
            if used.contains(&index) {
                continue;
            }
            let score = if !direct.is_empty()
                && (mod_entry.filename.to_lowercase().contains(&direct)
                    || mod_entry.name.to_lowercase().contains(&direct))
            {
                1.0
            } else {
                let stem = Path::new(&mod_entry.filename)
                    .file_stem()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                similarity(&key, &core_name(&mod_entry.name))
                    .max(similarity(&key, &core_name(&stem)))
            };
            if score > best_score {
                best = Some(index);
                best_score = score;
            }
        }
        if let Some(index) = best.filter(|_| best_score >= 0.55) {
            used.insert(index);
            matches.push((name.clone(), Some(mods[index].clone()), best_score));
        } else {
            matches.push((name.clone(), None, best_score));
        }
    }
    let unmatched = mods
        .iter()
        .enumerate()
        .filter(|(index, _)| !used.contains(index))
        .map(|(_, mod_entry)| mod_entry.clone())
        .collect();
    (matches, unmatched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64 as TestAtomicU64;

    static TEST_DIRS: TestAtomicU64 = TestAtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ets2_order_import_{}_{}_{}",
            tag,
            std::process::id(),
            TEST_DIRS.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_mod(name: &str, filename: &str) -> ScannedMod {
        ScannedMod {
            name: name.to_string(),
            filename: filename.to_string(),
            ..ScannedMod::default()
        }
    }

    #[test]
    fn profile_keys_are_sorted_numerically() {
        let dir = temp_dir("profile");
        let file = dir.join("profile.sii");
        fs::write(
            &file,
            "SiiNunit\n{\n active_mods[10]: \"mod/z.scs\"\n active_mods[2]: \"mod/a.scs\"\n active_mods[0003]: \"mod/b.scs\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            read_profile_keys(&file.to_string_lossy()).unwrap(),
            vec!["mod/a.scs", "mod/b.scs", "mod/z.scs"]
        );

        fs::write(&file, b"BSII\x00encrypted").unwrap();
        assert_eq!(
            read_profile_keys(&file.to_string_lossy()).unwrap_err(),
            "Этот profile.sii зашифрован. Нужен текстовый формат"
        );

        let missing = dir.join("missing.sii");
        assert_eq!(
            read_profile_keys(&missing.to_string_lossy()).unwrap_err(),
            "Файл profile.sii не найден"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn core_name_removes_versions_and_stop_words() {
        assert_eq!(core_name("ProMods v2.84 Map Pack"), "promods map");
        assert_eq!(core_name("My_Mod! v1.60"), "my");
        assert_eq!(core_name("SCS Mod Pack"), "");
    }

    #[test]
    fn similarity_matches_python_boosts() {
        assert!((similarity("promods map", "promods map") - 1.0).abs() < f64::EPSILON);
        assert!(similarity("promods map", "promods map def") >= 0.95 - f64::EPSILON);
        assert!(similarity("alpha beta", "beta alpha") >= 0.95 - f64::EPSILON);
        assert_eq!(similarity("", "anything"), 0.0);
    }

    #[test]
    fn natural_sort_puts_two_before_ten() {
        let mut paths = vec!["10.png", "2.png", "1.png", "a.png"];
        paths.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(paths, vec!["1.png", "2.png", "10.png", "a.png"]);
    }

    #[test]
    fn readability_penalizes_question_marks_and_underscores() {
        assert_eq!(readability(""), -1);
        assert!(readability("ProMods_?") < readability("ProMods Map"));
    }

    #[test]
    fn ocr_output_accepts_strings_and_text_objects() {
        let lines = parse_ocr_output(r#"[" 1. ProMods Map ", "", "2. RusMap"]"#).unwrap();
        assert_eq!(lines, vec!["1. ProMods Map", "2. RusMap"]);

        let lines = parse_ocr_output(
            "{\"text\":\"ProMods Map\",\"confidence\":0.9}\n{\"text\":\"RusMap\",\"confidence\":0.8}",
        )
        .unwrap();
        assert_eq!(lines, vec!["ProMods Map", "RusMap"]);

        assert_eq!(
            parse_ocr_output("not json").unwrap_err(),
            "OCR вернул некорректный ответ"
        );
    }

    #[test]
    fn photo_order_handles_empty_and_missing_images() {
        assert_eq!(read_photo_order(&[]).unwrap(), Vec::<String>::new());
        let dir = temp_dir("photos");
        let missing = dir.join("none.png");
        let error = read_photo_order(&[missing.to_string_lossy().into_owned()]).unwrap_err();
        assert_eq!(error, "Файл изображения не найден: none.png");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn match_order_uses_each_mod_only_once() {
        let mods = vec![
            make_mod("ProMods Map", "promods-map.scs"),
            make_mod("ProMods DEF", "promods-def.scs"),
        ];
        let names = vec![
            "mod/promods-map.scs".to_string(),
            "ProMods DEF v2.84".to_string(),
            "Totally Unknown Mod".to_string(),
        ];
        let (matches, unmatched) = match_order(&names, &mods);
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[0].1.as_ref().unwrap().name, "ProMods Map");
        assert!((matches[0].2 - 1.0).abs() < f64::EPSILON);
        assert_eq!(matches[1].1.as_ref().unwrap().name, "ProMods DEF");
        assert!(matches[2].1.is_none());
        assert!(unmatched.is_empty());

        let repeated = vec!["ProMods Map".to_string(); 3];
        let (matches, _) = match_order(&repeated, &mods);
        assert!(matches[0].1.is_some());
        assert!(matches[1].1.is_some());
        assert!(matches[2].1.is_none());
    }
}
