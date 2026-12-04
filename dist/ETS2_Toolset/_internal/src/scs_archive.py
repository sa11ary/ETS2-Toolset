"""Minimal read-only SCS HashFS v2 archive reader.

The game stores truck definitions inside ``.scs`` archives.  They are not ZIP
files: from game 1.50 they use HashFS v2, with a CityHash64 index and zlib
payloads.  This module implements only what the truck shop needs -- resolving
paths and reading small SII definition files.  It never writes to an archive.
"""

from __future__ import annotations

import os
import struct
import zlib
from pathlib import Path

_MASK64 = (1 << 64) - 1
_K0 = 0xC3A5C85C97CB3127
_K1 = 0xB492B66FBE98F273
_K2 = 0x9AE16A3B2F90404F
_K3 = 0xC949D7C7509E6557
_K_MUL = 0x9DDFEA08EB382D69

_DEFAULT_ROOTS = (
    "", "asset", "automat", "contentbrowser", "custom", "def", "dlc",
    "effect", "font", "locale", "map", "material", "matrix", "model",
    "model2", "offline_radio", "prefab", "prefab2", "preview_config",
    "replay", "road_template", "sound", "system", "truck", "ui",
    "umatlib", "unit", "vehicle", "video", "world", "sky",
    "autoexec.cfg", "autoexec_ds.cfg", "manifest.sii", "version.txt",
    "mod_workshop_package.sii", "mod_description.txt", "mod_icon.jpg",
    "locale.sii",
)
_KNOWN_FILES = (
    "def/online_data.sii", "def/mod_manager_data.sii",
    "def/online_economy_data.sii",
)


def _u64(value: int) -> int:
    return value & _MASK64


def _fetch64(data: bytes, pos: int) -> int:
    return int.from_bytes(data[pos:pos + 8], "little")


def _fetch32(data: bytes, pos: int) -> int:
    return int.from_bytes(data[pos:pos + 4], "little")


def _rotate(value: int, shift: int) -> int:
    if shift == 0:
        return value & _MASK64
    return _u64((value >> shift) | (value << (64 - shift)))


def _shift_mix(value: int) -> int:
    return _u64(value ^ (value >> 47))


def _hash128to64(low: int, high: int) -> int:
    a = _u64((low ^ high) * _K_MUL)
    a ^= a >> 47
    b = _u64((high ^ a) * _K_MUL)
    b ^= b >> 47
    return _u64(b * _K_MUL)


def _hash_len0to16(data: bytes) -> int:
    length = len(data)
    if length > 8:
        a = _fetch64(data, 0)
        b = _fetch64(data, length - 8)
        return _u64(_hash128to64(a, _rotate(_u64(b + length), length)) ^ b)
    if length >= 4:
        a = _fetch32(data, 0)
        return _hash128to64(_u64(length + (a << 3)), _fetch32(data, length - 4))
    if length > 0:
        a = data[0]
        b = data[length >> 1]
        c = data[length - 1]
        y = _u64(a + (b << 8))
        z = _u64(length + (c << 2))
        return _u64(_shift_mix(_u64((y * _K2) ^ (z * _K3))) * _K2)
    return _K2


def _hash_len17to32(data: bytes) -> int:
    length = len(data)
    a = _u64(_fetch64(data, 0) * _K1)
    b = _fetch64(data, 8)
    c = _u64(_fetch64(data, length - 8) * _K2)
    d = _u64(_fetch64(data, length - 16) * _K0)
    return _hash128to64(
        _u64(_rotate(_u64(a - b), 43) + _rotate(c, 30) + d),
        _u64(a + _rotate(_u64(b ^ _K3), 20) - c + length),
    )


def _weak_hash_raw(w: int, x: int, y: int, z: int, a: int, b: int) -> tuple[int, int]:
    a = _u64(a + w)
    b = _rotate(_u64(b + a + z), 21)
    c = a
    a = _u64(a + x + y)
    b = _u64(b + _rotate(a, 44))
    return _u64(a + z), _u64(b + c)


def _weak_hash(data: bytes, off: int, a: int, b: int) -> tuple[int, int]:
    return _weak_hash_raw(
        _fetch64(data, off), _fetch64(data, off + 8),
        _fetch64(data, off + 16), _fetch64(data, off + 24), a, b)


def _hash_len33to64(data: bytes) -> int:
    length = len(data)
    z = _fetch64(data, 24)
    a = _u64(_fetch64(data, 0) + _u64(_u64(length + _fetch64(data, length - 16)) * _K0))
    b = _rotate(_u64(a + z), 52)
    c = _rotate(a, 37)
    a = _u64(a + _fetch64(data, 8))
    c = _u64(c + _rotate(a, 7))
    a = _u64(a + _fetch64(data, 16))
    vf = _u64(a + z)
    vs = _u64(b + _rotate(a, 31) + c)

    a = _u64(_fetch64(data, 16) + _fetch64(data, length - 32))
    z = _fetch64(data, length - 8)
    b = _rotate(_u64(a + z), 52)
    c = _rotate(a, 37)
    a = _u64(a + _fetch64(data, length - 24))
    c = _u64(c + _rotate(a, 7))
    a = _u64(a + _fetch64(data, length - 16))
    wf = _u64(a + z)
    ws = _u64(b + _rotate(a, 31) + c)

    r = _shift_mix(_u64(_u64((vf + ws) * _K2) + _u64((wf + vs) * _K0)))
    return _u64(_u64(_shift_mix(_u64(r * _K0 + vs))) * _K2)


def cityhash64(data: bytes) -> int:
    """The CityHash64 variant used by SCS HashFS archives (2011 city.cc)."""
    length = len(data)
    if length <= 32:
        return _hash_len0to16(data) if length <= 16 else _hash_len17to32(data)
    if length <= 64:
        return _hash_len33to64(data)

    off = 0
    x = _fetch64(data, length - 40)
    y = _u64(_fetch64(data, length - 16) + _fetch64(data, length - 56))
    z = _hash128to64(
        _u64(_fetch64(data, length - 48) + length),
        _fetch64(data, length - 24))
    v = _weak_hash(data, length - 64, length, z)
    w = _weak_hash(data, length - 32, _u64(y + _K1), x)
    x = _u64(_u64(x * _K1) + _fetch64(data, 0))

    remaining = (length - 1) & ~63
    while True:
        x = _u64(_rotate(_u64(x + y + v[0] + _fetch64(data, off + 8)), 37) * _K1)
        y = _u64(_rotate(_u64(y + v[1] + _fetch64(data, off + 48)), 42) * _K1)
        x ^= w[1]
        y = _u64(y + v[0] + _fetch64(data, off + 40))
        z = _u64(_rotate(_u64(z + w[0]), 33) * _K1)
        v = _weak_hash(data, off, _u64(v[1] * _K1), _u64(x + w[0]))
        w = _weak_hash(data, off + 32, _u64(z + w[1]),
                       _u64(y + _fetch64(data, off + 16)))
        z, x = x, z
        off += 64
        remaining -= 64
        if remaining == 0:
            break

    return _hash128to64(
        _u64(_hash128to64(v[0], w[0]) + _u64(_shift_mix(y) * _K1) + z),
        _u64(_hash128to64(v[1], w[1]) + x))


class ScsArchiveError(Exception):
    pass


class ScsArchive:
    """Read-only view of one HashFS v2 ``.scs`` file."""

    def __init__(self, path: os.PathLike[str] | str):
        self.path = Path(path)
        self._file = self.path.open("rb")
        try:
            self._read_header()
            self.entries: dict[int, dict] = {}
            self._paths: dict[int, str] = {}
            self._all_paths: list[str] | None = None
            self._read_entries()
            self._build_tree()
        except Exception:
            self._file.close()
            raise

    def close(self):
        try:
            self._file.close()
        except Exception:
            pass

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.close()

    def _read_at(self, offset: int, size: int) -> bytes:
        self._file.seek(offset)
        data = self._file.read(size)
        if len(data) != size:
            raise ScsArchiveError(f"short read at {offset:#x}")
        return data

    @staticmethod
    def _inflate(raw: bytes, expected: int | None = None) -> bytes:
        try:
            data = zlib.decompress(raw)
        except zlib.error as exc:
            raise ScsArchiveError(f"cannot inflate archive index: {exc}") from exc
        if expected is not None and len(data) != expected:
            raise ScsArchiveError("archive index has an unexpected size")
        return data

    def _read_header(self):
        head = self._read_at(0, 0x34)
        if head[:4] != b"SCS#":
            raise ScsArchiveError("not an SCS archive")
        if struct.unpack_from("<H", head, 4)[0] != 2:
            raise ScsArchiveError("unsupported SCS archive version")
        if struct.unpack_from("<H", head, 6)[0] != 0:
            raise ScsArchiveError("unsupported SCS hash salt")
        if head[8:12] != b"CITY":
            raise ScsArchiveError("unsupported SCS hash method")
        self.entry_count = struct.unpack_from("<I", head, 0x0C)[0]
        entry_size = struct.unpack_from("<I", head, 0x10)[0]
        self.meta_words = struct.unpack_from("<I", head, 0x14)[0]
        meta_size = struct.unpack_from("<I", head, 0x18)[0]
        self.entry_offset = struct.unpack_from("<Q", head, 0x1C)[0]
        self.meta_offset = struct.unpack_from("<Q", head, 0x24)[0]
        self._index1 = self._inflate(
            self._read_at(self.entry_offset, entry_size), self.entry_count * 0x10)
        self._index2 = self._inflate(
            self._read_at(self.meta_offset, meta_size), self.meta_words * 4)

    def _read_entries(self):
        for i in range(self.entry_count):
            at = i * 0x10
            hash_value = struct.unpack_from("<Q", self._index1, at)[0]
            meta_index = struct.unpack_from("<I", self._index1, at + 8)[0]
            part_count = struct.unpack_from("<H", self._index1, at + 12)[0]
            flags1 = struct.unpack_from("<H", self._index1, at + 14)[0]
            data_header = None
            for part in range(part_count):
                pos = (meta_index + part) * 4
                if pos + 4 > len(self._index2):
                    break
                off_low = struct.unpack_from("<H", self._index2, pos)[0]
                off_high = self._index2[pos + 2]
                kind = self._index2[pos + 3]
                header_size = 16 if kind & 0x80 else 8 if kind == 1 else 4 if kind == 2 else 0
                word = off_low | (off_high << 16)
                start = word * 4
                if kind & 0x80 and header_size and start + 16 <= len(self._index2):
                    data_header = self._index2[start:start + 16]
            offset = zsize = size = compression = 0
            if data_header is not None:
                zsize = struct.unpack_from("<H", data_header, 0)[0] | (data_header[2] << 16)
                compression = data_header[3] & 0xF0
                size = struct.unpack_from("<H", data_header, 4)[0] | (data_header[6] << 16)
                block = struct.unpack_from("<I", data_header, 12)[0]
                offset = block * 0x10
            self.entries[hash_value] = {
                "hash": hash_value, "is_dir": bool(flags1 & 1),
                "offset": offset, "zsize": zsize, "size": size,
                "compression": compression,
            }

    @staticmethod
    def _parse_listing(data: bytes) -> tuple[list[str], list[str]]:
        if len(data) < 4:
            raise ScsArchiveError("bad directory listing")
        count = struct.unpack_from("<I", data, 0)[0]
        if 4 + count > len(data):
            raise ScsArchiveError("bad directory listing")
        sizes = data[4:4 + count]
        pos = 4 + count
        dirs, files = [], []
        for size in sizes:
            if pos + size > len(data):
                raise ScsArchiveError("bad directory listing")
            name = data[pos:pos + size].decode("utf-8", "replace")
            pos += size
            if name.startswith("/"):
                dirs.append(name[1:])
            else:
                files.append(name)
        return dirs, files

    def _enqueue(self, roots: list[str], queue: list[str]):
        seen: set[int] = set()
        for path in roots:
            hash_value = cityhash64(path.encode("utf-8"))
            entry = self.entries.get(hash_value)
            if entry and entry["is_dir"] and hash_value not in seen:
                seen.add(hash_value)
                self._paths[hash_value] = path
                queue.append(path)

    def _build_tree(self):
        roots = list(_DEFAULT_ROOTS)
        stem = self.path.stem
        for candidate in (stem, stem.rsplit("_", 1)[-1]):
            if candidate and candidate not in roots:
                roots.append(candidate)
        queue: list[str] = []
        self._enqueue(roots, queue)
        found: list[str] = []
        i = 0
        while i < len(queue):
            path = queue[i]
            i += 1
            hash_value = cityhash64(path.encode("utf-8"))
            try:
                data = self.read_hash(hash_value)
                dirs, files = self._parse_listing(data)
            except (ScsArchiveError, KeyError):
                continue
            prefix = f"{path}/" if path else ""
            for name in dirs:
                child = f"{prefix}{name}"
                child_hash = cityhash64(child.encode("utf-8"))
                entry = self.entries.get(child_hash)
                if entry and entry["is_dir"]:
                    self._paths[child_hash] = child
                    queue.append(child)
            for name in files:
                found.append(f"{prefix}{name}")
        for path in _KNOWN_FILES:
            hash_value = cityhash64(path.encode("utf-8"))
            if hash_value in self.entries:
                self._paths.setdefault(hash_value, path)
                found.append(path)
        self._all_paths = found

    @property
    def paths(self) -> list[str]:
        return list(self._all_paths or [])

    def read_hash(self, hash_value: int) -> bytes:
        entry = self.entries.get(hash_value)
        if entry is None:
            raise KeyError(f"archive entry {hash_value:#x} not found")
        if not entry["zsize"]:
            return b""
        raw = self._read_at(entry["offset"], entry["zsize"])
        if entry["compression"] == 0x00:
            data = raw
        elif entry["compression"] == 0x10:
            data = self._inflate(raw, entry["size"])
        else:
            raise ScsArchiveError(
                f"unsupported compression {entry['compression']:#x} in {self.path.name}")
        if entry["size"] and len(data) != entry["size"]:
            raise ScsArchiveError("archive entry size mismatch")
        return data

    def read(self, path: str) -> bytes:
        key = cityhash64(path.lstrip("/").encode("utf-8"))
        if key not in self.entries:
            raise KeyError(path)
        return self.read_hash(key)

    def read_text(self, path: str) -> str:
        return self.read(path).decode("utf-8", "replace")

    def has(self, path: str) -> bool:
        return cityhash64(path.lstrip("/").encode("utf-8")) in self.entries
