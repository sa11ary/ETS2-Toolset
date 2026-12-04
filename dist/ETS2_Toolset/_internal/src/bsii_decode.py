"""Decode SCS binary SII (BSII) saves to plain SiiNunit text.

Ported from the MIT-licensed TypeScript implementation in
https://github.com/Trucky/sii-decrypt-ts (src/bsii-decoder.ts,
src/bsii-serializer.ts, src/decoder-utils.ts).

The game accepts plaintext SII saves, so this decoder is read-only: after an
edit the app writes text back, exactly as it already does for ScsC saves.
"""

from __future__ import annotations

import math
import re
import struct
from dataclasses import dataclass, field
from typing import Any, Callable

CHAR_TABLE = "0123456789abcdefghijklmnopqrstuvwxyz_"
LIMITED_ALPHABET = set(
    "0123456789abcdefghijklmnopqrstuvwxyz"
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ_"
)

UTF8_STRING = 0x01
ARRAY_UTF8_STRING = 0x02
ENCODED_STRING = 0x03
ARRAY_ENCODED_STRING = 0x04
SINGLE = 0x05
ARRAY_SINGLE = 0x06
VECTOR2 = 0x07
ARRAY_VECTOR2 = 0x08
VECTOR3 = 0x09
ARRAY_VECTOR3 = 0x0A
IVECTOR3 = 0x11
ARRAY_IVECTOR3 = 0x12
VECTOR4 = 0x17
ARRAY_VECTOR4 = 0x18
VECTOR8 = 0x19
ARRAY_VECTOR8 = 0x1A
INT32 = 0x25
ARRAY_INT32 = 0x26
UINT32 = 0x27
UINT32_TYPE2 = 0x2F
ARRAY_UINT32 = 0x28
INT16 = 0x29
ARRAY_INT16 = 0x2A
UINT16 = 0x2B
ARRAY_UINT16 = 0x2C
INT64 = 0x31
ARRAY_INT64 = 0x32
UINT64 = 0x33
ARRAY_UINT64 = 0x34
BOOL = 0x35
ARRAY_BOOL = 0x36
ORDINAL_STRING = 0x37
ID = 0x39
ARRAY_ID_A = 0x3A
ID_TYPE2 = 0x3B
ARRAY_ID_C = 0x3C
ID_TYPE3 = 0x3D
ARRAY_ID_E = 0x3E

VECTOR_OF_ARRAY = {
    ARRAY_VECTOR2: VECTOR2,
    ARRAY_VECTOR3: VECTOR3,
    ARRAY_VECTOR4: VECTOR4,
    ARRAY_VECTOR8: VECTOR8,
    ARRAY_IVECTOR3: IVECTOR3,
}

SUPPORTED_VERSIONS = (1, 2, 3)


@dataclass
class Segment:
    name: str = ""
    type: int = 0
    value: Any = None


@dataclass
class Block:
    type: int = 0
    structure_id: int = 0
    validity: bool = False
    name: str = ""
    segments: list[Segment] = field(default_factory=list)
    id: str = ""


class _Reader:
    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def _take(self, size: int) -> bytes:
        end = self.pos + size
        if end > len(self.data):
            raise ValueError("BSII file truncated")
        chunk = self.data[self.pos:end]
        self.pos = end
        return chunk

    def u8(self) -> int:
        return self._take(1)[0]

    def i16(self) -> int:
        return struct.unpack("<h", self._take(2))[0]

    def u16(self) -> int:
        return struct.unpack("<H", self._take(2))[0]

    def i32(self) -> int:
        return struct.unpack("<i", self._take(4))[0]

    def u32(self) -> int:
        return struct.unpack("<I", self._take(4))[0]

    def i64(self) -> int:
        return struct.unpack("<q", self._take(8))[0]

    def u64(self) -> int:
        return struct.unpack("<Q", self._take(8))[0]

    def single(self) -> float:
        return struct.unpack("<f", self._take(4))[0]

    def boolean(self) -> bool:
        return self.u8() != 0

    def string(self) -> str:
        return self._take(self.u32()).decode("utf-8", errors="replace")

    def encoded_string(self) -> str:
        value = self.u64()
        result = ""
        while value:
            char_idx = value % 38
            if char_idx < 0:
                char_idx *= -1
            char_idx -= 1
            value //= 38
            if 0 <= char_idx < len(CHAR_TABLE):
                result += CHAR_TABLE[char_idx]
        return result

    def id(self) -> str:
        count = self.u8()
        if count == 0xFF:
            address = self.u64()
            data = struct.pack("<Q", address)
            value = ""
            current = ""
            for i, byte in enumerate(data):
                if i % 2 == 0 and i > 0:
                    if i >= len(data) - 2:
                        current = current.lstrip("0")
                    if current:
                        value = current + "." + value
                    current = ""
                current = f"{byte:02x}" + current
                if i == len(data) - 1:
                    current = current.lstrip("0")
                    if current:
                        value = current + "." + value
            return "_nameless." + value[:-1]
        parts = [self.encoded_string() for _ in range(count)]
        return ".".join(parts) if parts else "null"

    def array(self, reader: Callable[[], Any]) -> list:
        return [reader() for _ in range(self.u32())]

    def ordinal_list(self) -> dict[int, str]:
        return {self.u32(): self.string() for _ in range(self.u32())}

    def vector2(self):
        return (self.single(), self.single())

    def vector3(self):
        return (self.single(), self.single(), self.single())

    def vector4(self):
        return (self.single(), self.single(), self.single(), self.single())

    def vector7(self):
        return tuple(self.single() for _ in range(7))

    def vector8(self):
        values = [self.single() for _ in range(8)]
        bias = math.floor(values[3])
        bits = (bias & 0xFFF) - 2048
        values[0] += bits << 9
        bits2 = ((bias >> 12) & 0xFFF) - 2048
        values[2] += bits2 << 9
        return tuple(values)

    def ivector3(self):
        return (self.i32(), self.i32(), self.i32())


def _read_segment(reader: _Reader) -> Segment:
    segment = Segment()
    segment.type = reader.u32()
    if segment.type:
        segment.name = reader.string()
    if segment.type == ORDINAL_STRING:
        segment.value = reader.ordinal_list()
    return segment


def _decode_block(reader: _Reader, template: Block, version: int,
                  ordinals: dict[int, str]) -> Block:
    block = Block(
        type=template.type,
        structure_id=template.structure_id,
        validity=template.validity,
        name=template.name,
        segments=[Segment(s.name, s.type, s.value) for s in template.segments],
    )
    block.id = reader.id()
    for segment in block.segments:
        t = segment.type
        if t == ARRAY_BOOL:
            segment.value = reader.array(reader.boolean)
        elif t == ARRAY_ENCODED_STRING:
            segment.value = reader.array(reader.encoded_string)
        elif t in (ARRAY_ID_A, ARRAY_ID_C, ARRAY_ID_E):
            segment.value = reader.array(reader.id)
        elif t == ARRAY_INT32:
            segment.value = reader.array(reader.i32)
        elif t == ARRAY_SINGLE:
            segment.value = reader.array(reader.single)
        elif t == ARRAY_UINT16:
            segment.value = reader.array(reader.u16)
        elif t == ARRAY_UINT32:
            segment.value = reader.array(reader.u32)
        elif t == ARRAY_UINT64:
            segment.value = reader.array(reader.u64)
        elif t == ARRAY_UTF8_STRING:
            segment.value = reader.array(reader.string)
        elif t == ARRAY_IVECTOR3:
            segment.value = reader.array(reader.ivector3)
        elif t == ARRAY_VECTOR3:
            segment.value = reader.array(reader.vector3)
        elif t == ARRAY_VECTOR4:
            segment.value = reader.array(reader.vector4)
        elif t == ARRAY_VECTOR8:
            fn = reader.vector7 if version == 1 else reader.vector8
            segment.value = reader.array(fn)
        elif t == BOOL:
            segment.value = reader.boolean()
        elif t == ENCODED_STRING:
            segment.value = reader.encoded_string()
        elif t in (ID, ID_TYPE2, ID_TYPE3):
            segment.value = reader.id()
        elif t == INT32:
            segment.value = reader.i32()
        elif t == INT64:
            segment.value = reader.i64()
        elif t in (UINT32, UINT32_TYPE2):
            segment.value = reader.u32()
        elif t == UINT64:
            segment.value = reader.u64()
        elif t == UINT16:
            segment.value = reader.u16()
        elif t == ORDINAL_STRING:
            segment.value = ordinals.get(reader.u32(), "")
        elif t == SINGLE:
            segment.value = reader.single()
        elif t == UTF8_STRING:
            segment.value = reader.string()
        elif t == VECTOR2:
            segment.value = reader.vector2()
        elif t == IVECTOR3:
            segment.value = reader.ivector3()
        elif t == VECTOR3:
            segment.value = reader.vector3()
        elif t == VECTOR4:
            segment.value = reader.vector4()
        elif t == VECTOR8:
            segment.value = reader.vector7() if version == 1 else reader.vector8()
        elif t == ARRAY_INT64:
            segment.value = reader.array(reader.i64)
        elif t == ARRAY_INT16:
            segment.value = reader.array(reader.i16)
        elif t == INT16:
            segment.value = reader.i16()
        elif t == ARRAY_VECTOR2:
            segment.value = reader.array(reader.vector2)
        elif t != 0:
            raise ValueError(f"Unknown BSII data type 0x{t:x} in {block.name}")
    return block


def _format_single(value: float) -> str:
    if value is None:
        return "nil"
    if value != int(value) or abs(value) >= 1e7:
        return "&" + struct.pack("<f", value)[::-1].hex()
    return str(int(value))


def _format_string(value: str) -> str:
    if not value:
        return '""'
    if re.fullmatch(r"-?\d+", value) or set(value) <= LIMITED_ALPHABET:
        return value
    return '"' + value.replace('"', '\\"') + '"'


def _serialize_segment(segment: Segment, version: int) -> str:
    name, value = segment.name, segment.value
    t = segment.type
    if t == 0:
        return ""
    if t in (BOOL,):
        return f" {name}: {str(value).lower()}\n"
    if t in (INT32, INT64, UINT16, UINT32, UINT32_TYPE2, UINT64, INT16):
        if value is None or (t == UINT32 and value == 0xFFFFFFFF) or (t == UINT16 and value == 65535) or (t == INT16 and value == 32767):
            return f" {name}: nil\n"
        return f" {name}: {value}\n"
    if t == SINGLE:
        return f" {name}: {_format_single(value)}\n"
    if t in (UTF8_STRING, ENCODED_STRING, ORDINAL_STRING):
        return f" {name}: {_format_string(value) if t == UTF8_STRING else (value if value else '\"\"')}\n"
    if t in (ID, ID_TYPE2, ID_TYPE3):
        return f" {name}: {value or 'null'}\n"
    if t == VECTOR2:
        return f" {name}: ({_format_single(value[0])}, {_format_single(value[1])})\n"
    if t == VECTOR3:
        return f" {name}: ({_format_single(value[0])}, {_format_single(value[1])}, {_format_single(value[2])})\n"
    if t == VECTOR4:
        return (f" {name}: ({_format_single(value[0])}; {_format_single(value[1])}, "
                f"{_format_single(value[2])}, {_format_single(value[3])})\n")
    if t == IVECTOR3:
        return f" {name}: ({value[0]}, {value[1]}, {value[2]})\n"
    if t == VECTOR8:
        if version == 1:
            return (f" {name}: ({_format_single(value[0])}, {_format_single(value[1])}, "
                    f"{_format_single(value[2])}) ({_format_single(value[3])}; "
                    f"{_format_single(value[4])}, {_format_single(value[5])}, "
                    f"{_format_single(value[6])})\n")
        return (f" {name}: ({_format_single(value[0])}, {_format_single(value[1])}, "
                f"{_format_single(value[2])}) ({_format_single(value[4])}; "
                f"{_format_single(value[5])}, {_format_single(value[6])}, "
                f"{_format_single(value[7])})\n")
    if t in (ARRAY_BOOL, ARRAY_ENCODED_STRING, ARRAY_ID_A, ARRAY_ID_C, ARRAY_ID_E,
             ARRAY_INT32, ARRAY_INT64, ARRAY_INT16, ARRAY_SINGLE, ARRAY_UINT16,
             ARRAY_UINT32, ARRAY_UINT64, ARRAY_UTF8_STRING, ARRAY_VECTOR2,
             ARRAY_VECTOR3, ARRAY_VECTOR4, ARRAY_VECTOR8, ARRAY_IVECTOR3):
        result = f" {name}: {len(value)}\n"
        for index, item in enumerate(value):
            if t == ARRAY_BOOL:
                text = str(item).lower()
            elif t in (ARRAY_ID_A, ARRAY_ID_C, ARRAY_ID_E):
                text = item if isinstance(item, str) else item.value
            elif t == ARRAY_UTF8_STRING:
                text = _format_string(item)
            elif t == ARRAY_SINGLE:
                text = _format_single(item)
            elif t in (ARRAY_VECTOR2, ARRAY_VECTOR3, ARRAY_VECTOR4,
                       ARRAY_VECTOR8, ARRAY_IVECTOR3):
                vec = _serialize_segment(
                    Segment(name, VECTOR_OF_ARRAY[t], item), version)
                text = vec.split(": ", 1)[1].rstrip("\n")
            else:
                text = str(item)
            result += f" {name}[{index}]: {text}\n"
        return result
    raise ValueError(f"Unknown BSII serialization type 0x{t:x} for {name}")


def decode_bsii(raw: bytes) -> str:
    """Return plaintext SII for one BSII save."""
    reader = _Reader(raw)
    signature = reader.u32()
    version = reader.u32()
    if version not in SUPPORTED_VERSIONS:
        raise ValueError(f"Unsupported BSII version {version} (signature {signature})")

    templates: dict[int, Block] = {}
    ordinals: dict[int, dict[int, str]] = {}
    decoded: list[Block] = []
    while reader.pos < len(raw):
        block_type = reader.u32()
        if block_type == 0:
            block = Block(type=0)
            block.validity = reader.boolean()
            if not block.validity:
                # The reference decoder still registers invalid templates; a
                # data block using that id must be consumed or the stream shifts.
                templates[block.structure_id] = block
                continue
            block.structure_id = reader.u32()
            block.name = reader.string()
            while True:
                segment = _read_segment(reader)
                if (segment.type == ORDINAL_STRING
                        and block.structure_id not in ordinals):
                    ordinals[block.structure_id] = segment.value
                block.segments.append(segment)
                if segment.type == 0:
                    break
            templates[block.structure_id] = block
            continue
        template = templates.get(block_type)
        if template is None:
            continue
        decoded.append(_decode_block(
            reader, template, version, ordinals.get(block_type, {})))

    output = ["SiiNunit", "{", ""]
    for block in decoded:
        if not block.name or not block.id or block.id == "null":
            continue
        output.append(f" {block.name} : {block.id} {{")
        for segment in block.segments:
            text = _serialize_segment(segment, version)
            if text:
                output.append(text.rstrip("\n"))
        output.extend(["}", ""])
    output.append("}")
    return "\n".join(output) + "\n"
