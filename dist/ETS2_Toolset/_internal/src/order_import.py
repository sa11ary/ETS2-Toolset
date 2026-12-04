"""
Import a mod load order from a screenshot (Windows OCR) or another profile.sii.
No internet, no extra Python packages — Windows 10/11 has OCR built in.
"""

import json
import re
import subprocess
import sys
from difflib import SequenceMatcher
from pathlib import Path
from typing import Optional


def helper_path() -> Path:
    candidates = [
        Path(__file__).with_name("ocr_lines.ps1"),
        Path(__file__).parent / "src" / "ocr_lines.ps1",
    ]
    return next((p for p in candidates if p.exists()), candidates[0])


def _run_ocr(image: Path, language: str = "") -> list[str]:
    script = helper_path()
    if not script.exists():
        raise RuntimeError("ocr_lines.ps1 не найден")
    cmd = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
           "-File", str(script), "-Image", str(image)]
    if language:
        cmd += ["-Language", language]
    proc = subprocess.run(cmd, capture_output=True, text=True,
                          encoding="utf-8", errors="replace", timeout=120)
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.strip()[:300] or "OCR завершился с ошибкой")
    try:
        lines = json.loads(proc.stdout.strip() or "[]")
    except json.JSONDecodeError:
        raise RuntimeError("OCR вернул некорректный ответ")
    if not isinstance(lines, list):
        return []
    return [str(x).strip() for x in lines if str(x).strip()]


def natural_key(path: Path) -> list:
    """Sort 2.png before 10.png by the numbers in the file name."""
    return [int(part) if part.isdigit() else part.lower()
            for part in re.split(r"(\d+)", str(path))]


def _read_one_photo(path: Path) -> list[str]:
    """OCR a single screenshot, preferring the more readable line per row."""
    if not path.exists():
        raise RuntimeError(f"Файл изображения не найден: {path.name}")
    # English OCR handles almost all mod names. A second pass with Russian
    # helps on Cyrillic names; pick the more readable line per row.
    en = _run_ocr(path)
    try:
        ru = _run_ocr(path, "ru-RU")
    except Exception:
        ru = []
    result = []
    for i in range(max(len(en), len(ru))):
        a = en[i] if i < len(en) else ""
        b = ru[i] if i < len(ru) else ""
        chosen = a if _readability(a) >= _readability(b) else b
        chosen = re.sub(r"^\s*[\d#•\-–. )]+", "", chosen).strip()
        if chosen:
            result.append(chosen)
    return result


def read_photo_order(image_paths, reverse: bool = False) -> list[str]:
    """Read mod names from one or several screenshots in natural file order.

    Overlapping lines between screenshots are removed, so several photos of
    one long list become one continuous order. By default the result is
    returned bottom-to-top, matching how ETS2 builds the load order.
    """
    if isinstance(image_paths, (str, Path)):
        paths = [Path(image_paths)]
    else:
        paths = [Path(p) for p in image_paths]
    if not paths:
        return []
    paths.sort(key=natural_key)

    lines: list[str] = []
    for path in paths:
        for line in _read_one_photo(path):
            # Screenshots often overlap by one or two rows
            if lines and _similarity(core_name(line), core_name(lines[-1])) > 0.9:
                continue
            lines.append(line)

    seen: set[str] = set()
    unique: list[str] = []
    for line in lines:
        key = core_name(line)
        if key and key in seen:
            continue
        seen.add(key)
        unique.append(line)

    if reverse:
        unique.reverse()
    return unique


def _readability(text: str) -> int:
    """Prefer lines without '?' and with recognizable letters."""
    if not text:
        return -1
    score = len(re.findall(r"[A-Za-zА-Яа-яЁё]", text))
    score -= text.count("?") * 20
    score -= text.count("_") * 5
    return score


def read_profile_order(file_path: str) -> list[str]:
    """Read active_mods[] from any ETS2 profile.sii."""
    path = Path(file_path)
    if not path.exists():
        raise RuntimeError("Файл profile.sii не найден")
    raw = path.read_bytes()
    if raw[:4] == b"BSII":
        raise RuntimeError("Этот profile.sii зашифрован. Нужен текстовый формат")
    content = raw.decode("utf-8", errors="ignore")
    pairs = re.findall(r'active_mods\[(\d+)\]\s*:\s*"([^"]+)"', content)
    pairs.sort(key=lambda p: int(p[0]))
    return [value for _idx, value in pairs]


def core_name(text: str) -> str:
    """Normalized name used for fuzzy matching."""
    text = text.lower()
    text = re.sub(r"\bv?\d+\.\d+(?:\.\d+)*\b", " ", text)   # 2.84, v1.60
    text = re.sub(r"\b(?:v|ver|version)\s*\d+\b", " ", text)
    text = re.sub(r"[\W_]+", " ", text, flags=re.UNICODE)
    text = re.sub(r"\s+", " ", text).strip()
    stop = {"scs", "mod", "pack", "v"}
    return " ".join(w for w in text.split() if w not in stop)


def _similarity(a: str, b: str) -> float:
    if not a or not b:
        return 0.0
    ratio = SequenceMatcher(None, a, b).ratio()
    if a in b or b in a:
        ratio = max(ratio, 0.86)
    ta, tb = set(a.split()), set(b.split())
    if ta and tb:
        overlap = len(ta & tb) / max(1, min(len(ta), len(tb)))
        ratio = max(ratio, overlap * 0.95)
    return ratio


def match_order(names: list[str], mods: list) -> tuple[list[tuple[str, object, float]], list]:
    """Match recognized names to installed mods. Returns (matches, unmatched mods)."""
    used: set[int] = set()
    matches: list[tuple[str, object, float]] = []
    for name in names:
        key = core_name(name)
        direct = Path(name).name.lower()
        best, best_score = None, 0.0
        for i, mod in enumerate(mods):
            if i in used:
                continue
            if direct and direct in (mod.filename.lower(), mod.name.lower()):
                score = 1.0
            else:
                score = max(
                    _similarity(key, core_name(mod.name)),
                    _similarity(key, core_name(Path(mod.filename).stem)),
                )
            if score > best_score:
                best, best_score = mod, score
        if best is not None and best_score >= 0.55:
            used.add(mods.index(best))
            matches.append((name, best, best_score))
        else:
            matches.append((name, None, best_score))
    unmatched = [m for i, m in enumerate(mods) if i not in used]
    return matches, unmatched
