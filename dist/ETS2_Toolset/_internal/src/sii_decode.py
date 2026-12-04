"""Decode SCS SII save files (SiiN / ScsC / BSII).

SCS games always wrap saves in an AES-256-CBC + zlib ``ScsC`` container,
even when ``g_save_format 2`` makes the payload plain text. The AES key is
the well-known key shipped inside every ETS2/ATS executable and used by
the public SII_Decrypt implementations.

AES is performed through Windows CNG (bcrypt.dll), so the packaged EXE
needs no third-party native dependency.
"""

from __future__ import annotations

import ctypes
import re
import threading
import zlib
from ctypes import wintypes
from pathlib import Path
from typing import Optional


SII_KEY = bytes([
    0x2a, 0x5f, 0xcb, 0x17, 0x91, 0xd2, 0x2f, 0xb6,
    0x02, 0x45, 0xb3, 0xd8, 0x36, 0x9e, 0xd0, 0xb2,
    0xc2, 0x73, 0x71, 0x56, 0x3f, 0xbf, 0x1f, 0x3c,
    0x9e, 0xdf, 0x6b, 0x11, 0x82, 0x5a, 0x5d, 0x0a,
])

HEADER_LEN = 56
IV_START = 36
IV_END = 52

STATUS_SUCCESS = 0

# Decoded files are cached by path + file signature.  A 10 MB save takes long
# enough to parse that re-reading profile.sii on every refresh is noticeable.
# Windows can give two writes in the same 100 ns tick the same mtime, so the
# signature also includes a CRC32 of the bytes.  Reading/hashing a cached file
# is still far cheaper than decrypting and parsing it.
_FILE_CACHE: dict[str, tuple[int, int, int, str, str]] = {}
_CACHE_LOCK = threading.Lock()
_CACHE_ENABLED = True


def set_sii_cache_enabled(enabled: bool):
    """Opt out of the in-memory decode cache without changing decode results."""
    global _CACHE_ENABLED
    _CACHE_ENABLED = bool(enabled)
    if not _CACHE_ENABLED:
        with _CACHE_LOCK:
            _FILE_CACHE.clear()


class SiiDecodeError(Exception):
    """Raised when an SII file cannot be decoded."""


def _decode_binary(raw: bytes) -> str:
    from bsii_decode import decode_bsii
    try:
        return decode_bsii(raw)
    except Exception as exc:
        raise SiiDecodeError(f"Не удалось прочитать бинарное сохранение: {exc}") from exc


def _normalize_newlines(text: str) -> str:
    """Collapse repeated carriage returns before LF.

    Older versions of the tool wrote ``\\r\\r\\n`` into plaintext saves.  That
    makes ``splitlines(keepends=True)`` emit a phantom blank line after every
    real line, so array edits duplicated blocks and broke validation.
    """
    return re.sub(r"\r+\n", "\r\n", text)


def decode_sii(raw: bytes) -> tuple[str, str]:
    """Return ``(text, format)`` for a raw SII file.

    ``format`` is ``"text"``, ``"encrypted-text"`` or ``"binary"``.
    """
    if raw.startswith(b"\xef\xbb\xbfSiiN") or raw.startswith(b"SiiN"):
        return _normalize_newlines(raw.decode("utf-8-sig", errors="ignore")), "text"

    if raw.startswith(b"ScsC"):
        inner = _decrypt_scs(raw)
        if inner.startswith(b"\xef\xbb\xbfSiiN") or inner.startswith(b"SiiN"):
            return (_normalize_newlines(inner.decode("utf-8-sig", errors="ignore")),
                    "encrypted-text")
        if inner.startswith(b"BSII"):
            return _normalize_newlines(_decode_binary(inner)), "encrypted-binary"
        raise SiiDecodeError("Неизвестный формат внутри зашифрованного сохранения")

    if raw.startswith(b"BSII") or raw.startswith(b"IISB"):
        return _normalize_newlines(_decode_binary(raw)), "binary"

    raise SiiDecodeError(f"Неизвестный формат SII: {raw[:8]!r}")


def _aes_256_cbc_decrypt(ciphertext: bytes, iv: bytes) -> bytes:
    """Decrypt one buffer with AES-256-CBC using Windows CNG."""
    if not hasattr(ctypes, "windll"):
        raise SiiDecodeError("Расшифровка доступна только в Windows")
    bcrypt = ctypes.windll.bcrypt

    alg = wintypes.HANDLE()
    status = bcrypt.BCryptOpenAlgorithmProvider(
        ctypes.byref(alg), "AES", None, 0)
    if status != STATUS_SUCCESS:
        raise SiiDecodeError(f"Не удалось открыть AES-провайдер: 0x{status:x}")

    key = wintypes.HANDLE()
    try:
        chaining = ctypes.c_wchar_p("ChainingModeCBC")
        bcrypt.BCryptSetProperty(
            alg, ctypes.c_wchar_p("ChainingMode"), chaining,
            (len("ChainingModeCBC") + 1) * 2, 0)

        key_bytes = (ctypes.c_ubyte * len(SII_KEY)).from_buffer_copy(SII_KEY)
        status = bcrypt.BCryptGenerateSymmetricKey(
            alg, ctypes.byref(key), None, 0, key_bytes, len(SII_KEY), 0)
        if status != STATUS_SUCCESS:
            raise SiiDecodeError(f"Не удалось создать AES-ключ: 0x{status:x}")

        iv_buf = ctypes.create_string_buffer(iv, len(iv))
        input_buf = ctypes.create_string_buffer(ciphertext, len(ciphertext))
        output_buf = ctypes.create_string_buffer(len(ciphertext))
        written = wintypes.ULONG()
        status = bcrypt.BCryptDecrypt(
            key, input_buf, len(ciphertext), None,
            iv_buf, len(iv), output_buf, len(ciphertext),
            ctypes.byref(written), 0)
        if status != STATUS_SUCCESS:
            raise SiiDecodeError(f"Ошибка расшифровки AES: 0x{status:x}")
        return output_buf.raw[:written.value]
    finally:
        if key.value:
            bcrypt.BCryptDestroyKey(key)
        if alg.value:
            bcrypt.BCryptCloseAlgorithmProvider(alg, 0)


def _decrypt_scs(raw: bytes) -> bytes:
    if len(raw) < HEADER_LEN:
        raise SiiDecodeError("Файл ScsC слишком короткий")
    iv = raw[IV_START:IV_END]
    ciphertext = raw[HEADER_LEN:]
    if not ciphertext or len(ciphertext) % 16:
        raise SiiDecodeError("Повреждён зашифрованный блок сохранения")

    padded = _aes_256_cbc_decrypt(ciphertext, iv)
    if not padded:
        raise SiiDecodeError("Пустой результат расшифровки")
    pad = padded[-1]
    if not 1 <= pad <= 16 or padded[-pad:] != bytes([pad]) * pad:
        raise SiiDecodeError("Неверное заполнение при расшифровке сохранения")
    try:
        return zlib.decompress(padded[:-pad])
    except zlib.error as exc:
        raise SiiDecodeError(f"Не удалось распаковать сохранение: {exc}") from exc


def decode_sii_optional(raw: bytes) -> tuple[Optional[str], str, str]:
    """Never raises: returns ``(text, format, error)``."""
    try:
        text, kind = decode_sii(raw)
        return text, kind, ""
    except Exception as exc:
        return None, "", str(exc)


def _file_key(path: Path) -> str:
    try:
        return str(path.resolve())
    except OSError:
        return str(path)


def _file_signature(path: Path) -> Optional[tuple[int, int, int]]:
    """Cheap signature: timestamp, size and a CRC32 of the actual bytes."""
    try:
        stat = path.stat()
        raw = path.read_bytes()
    except OSError:
        return None
    return stat.st_mtime_ns, stat.st_size, zlib.crc32(raw)


def decode_sii_file(path: Path | str) -> tuple[str, str]:
    """Decode a file, reusing the last result when its bytes are unchanged."""
    file = Path(path)
    try:
        stat = file.stat()
        raw = file.read_bytes()
    except OSError:
        return decode_sii(file.read_bytes())

    signature = (stat.st_mtime_ns, stat.st_size, zlib.crc32(raw))
    key = _file_key(file)
    if _CACHE_ENABLED:
        with _CACHE_LOCK:
            cached = _FILE_CACHE.get(key)
            if cached is not None and cached[:3] == signature:
                return cached[3], cached[4]

    text, kind = decode_sii(raw)
    if _CACHE_ENABLED:
        with _CACHE_LOCK:
            _FILE_CACHE[key] = (*signature, text, kind)
    return text, kind


def remember_sii_file(path: Path | str, text: str, kind: str = "text"):
    """Store freshly written SII text so the next read does not hit the disk."""
    file = Path(path)
    signature = _file_signature(file)
    if signature is None or not _CACHE_ENABLED:
        return
    with _CACHE_LOCK:
        _FILE_CACHE[_file_key(file)] = (*signature, text, kind)


def invalidate_sii_file(path: Path | str):
    """Drop the cached decode for a file that is about to be replaced."""
    with _CACHE_LOCK:
        _FILE_CACHE.pop(_file_key(Path(path)), None)
