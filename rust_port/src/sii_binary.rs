//! Decode/encode ETS2/ATS SII saves.
//!
//! Direct port of `src/sii_decode.py` and `src/bsii_decode.py`:
//! plain `SiiN` text, the AES-256-CBC + zlib `ScsC` container, and the
//! binary `BSII`/`IISB` format.  Errors are fail-closed and never panic on
//! malformed input.

use std::collections::HashMap;
use std::io::Read;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use aes::Aes256;
use cbc::Decryptor;

type Aes256CbcDec = Decryptor<Aes256>;

const SII_KEY: [u8; 32] = [
    0x2a, 0x5f, 0xcb, 0x17, 0x91, 0xd2, 0x2f, 0xb6, 0x02, 0x45, 0xb3, 0xd8, 0x36, 0x9e, 0xd0, 0xb2,
    0xc2, 0x73, 0x71, 0x56, 0x3f, 0xbf, 0x1f, 0x3c, 0x9e, 0xdf, 0x6b, 0x11, 0x82, 0x5a, 0x5d, 0x0a,
];
const HEADER_LEN: usize = 56;
const IV_START: usize = 36;
const IV_END: usize = 52;
const UTF8_BOM: [u8; 3] = [0xef, 0xbb, 0xbf];

// BSII data types (mirrors bsii_decode.py).
const UTF8_STRING: u32 = 0x01;
const ARRAY_UTF8_STRING: u32 = 0x02;
const ENCODED_STRING: u32 = 0x03;
const ARRAY_ENCODED_STRING: u32 = 0x04;
const SINGLE: u32 = 0x05;
const ARRAY_SINGLE: u32 = 0x06;
const VECTOR2: u32 = 0x07;
const ARRAY_VECTOR2: u32 = 0x08;
const VECTOR3: u32 = 0x09;
const ARRAY_VECTOR3: u32 = 0x0a;
const IVECTOR3: u32 = 0x11;
const ARRAY_IVECTOR3: u32 = 0x12;
const VECTOR4: u32 = 0x17;
const ARRAY_VECTOR4: u32 = 0x18;
const VECTOR8: u32 = 0x19;
const ARRAY_VECTOR8: u32 = 0x1a;
const INT32: u32 = 0x25;
const ARRAY_INT32: u32 = 0x26;
const UINT32: u32 = 0x27;
const ARRAY_UINT32: u32 = 0x28;
const UINT32_TYPE2: u32 = 0x2f;
const INT16: u32 = 0x29;
const ARRAY_INT16: u32 = 0x2a;
const UINT16: u32 = 0x2b;
const ARRAY_UINT16: u32 = 0x2c;
const INT64: u32 = 0x31;
const ARRAY_INT64: u32 = 0x32;
const UINT64: u32 = 0x33;
const ARRAY_UINT64: u32 = 0x34;
const BOOL: u32 = 0x35;
const ARRAY_BOOL: u32 = 0x36;
const ORDINAL_STRING: u32 = 0x37;
const ID: u32 = 0x39;
const ARRAY_ID_A: u32 = 0x3a;
const ID_TYPE2: u32 = 0x3b;
const ARRAY_ID_C: u32 = 0x3c;
const ID_TYPE3: u32 = 0x3d;
const ARRAY_ID_E: u32 = 0x3e;

const CHAR_TABLE: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz_";
const LIMITED_ALPHABET: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_";

/// Return `(text, format)` for a raw SII file (fail-closed).
pub fn decode_sii(raw: &[u8]) -> Result<(String, String), String> {
    if is_sii_text(raw) {
        return Ok((decode_text(raw), "text".to_string()));
    }

    if raw.starts_with(b"ScsC") {
        let inner = decrypt_scs(raw)?;
        if is_sii_text(&inner) {
            return Ok((decode_text(&inner), "encrypted-text".to_string()));
        }
        if inner.starts_with(b"BSII") {
            let text = decode_binary(&inner)?;
            return Ok((text, "encrypted-binary".to_string()));
        }
        return Err("Неизвестный формат внутри зашифрованного сохранения".to_string());
    }

    if raw.starts_with(b"BSII") || raw.starts_with(b"IISB") {
        let text = decode_binary(raw)?;
        return Ok((text, "binary".to_string()));
    }

    let head = &raw[..raw.len().min(8)];
    Err(format!(
        "Неизвестный формат SII: {}",
        python_bytes_repr(head)
    ))
}

/// Non-throwing variant, mirroring `decode_sii_optional`.
pub fn decode_sii_optional(raw: &[u8]) -> (Option<String>, String, String) {
    match decode_sii(raw) {
        Ok((text, kind)) => (Some(text), kind, String::new()),
        Err(error) => (None, String::new(), error),
    }
}

/// Encode decoded text as UTF-8 SiiN bytes (no newline translation, no BOM
/// added).  Backup/validation are the caller's responsibility, just as in
/// `save_tools.write_text_raw`.
pub fn encode_sii_text(text: &str) -> Result<Vec<u8>, String> {
    Ok(text.as_bytes().to_vec())
}

/// Collapse one or more carriage returns immediately before an LF into a
/// single `\r\n`, matching `re.sub(r"\r+\n", "\r\n", text)`.
pub fn normalize_newlines(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\r' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] == '\r' {
            i += 1;
        }
        if i < chars.len() && chars[i] == '\n' {
            out.push('\r');
            out.push('\n');
            i += 1;
        } else {
            for _ in start..i {
                out.push('\r');
            }
        }
    }
    out
}

fn is_sii_text(raw: &[u8]) -> bool {
    raw.starts_with(b"SiiN") || raw.starts_with(b"\xef\xbb\xbfSiiN")
}

fn decode_text(raw: &[u8]) -> String {
    let body = if raw.starts_with(&UTF8_BOM) {
        &raw[UTF8_BOM.len()..]
    } else {
        raw
    };
    normalize_newlines(&decode_utf8_ignore(body))
}

/// UTF-8 with Python's `errors="ignore"` behaviour: malformed bytes are
/// dropped instead of becoming U+FFFD (which `from_utf8_lossy` would emit).
fn decode_utf8_ignore(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let lead = bytes[i];
        let len = if lead < 0x80 {
            1
        } else if (0xc2..=0xdf).contains(&lead) {
            2
        } else if (0xe0..=0xef).contains(&lead) {
            3
        } else if (0xf0..=0xf4).contains(&lead) {
            4
        } else {
            i += 1;
            continue;
        };
        if i + len > bytes.len() {
            i += 1;
            continue;
        }
        match std::str::from_utf8(&bytes[i..i + len]) {
            Ok(text) => {
                out.push_str(text);
                i += len;
            }
            Err(_) => i += 1,
        }
    }
    out
}

fn decode_binary(raw: &[u8]) -> Result<String, String> {
    decode_bsii(raw)
        .map(|text| normalize_newlines(&text))
        .map_err(|error| format!("Не удалось прочитать бинарное сохранение: {}", error))
}

fn decrypt_scs(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() < HEADER_LEN {
        return Err("Файл ScsC слишком короткий".to_string());
    }
    let iv = &raw[IV_START..IV_END];
    let ciphertext = &raw[HEADER_LEN..];
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err("Повреждён зашифрованный блок сохранения".to_string());
    }

    let key = GenericArray::from_slice(&SII_KEY);
    let iv_array = GenericArray::from_slice(iv);
    let mut decrypted = vec![0u8; ciphertext.len()];
    let padded = Aes256CbcDec::new(key, iv_array)
        .decrypt_padded_b2b_mut::<Pkcs7>(ciphertext, &mut decrypted)
        .map_err(|_| "Неверное заполнение при расшифровке сохранения".to_string())?;
    if padded.is_empty() {
        return Err("Пустой результат расшифровки".to_string());
    }

    let mut decoder = flate2::read::ZlibDecoder::new(&*padded);
    let mut inner = Vec::new();
    decoder
        .read_to_end(&mut inner)
        .map_err(|error| format!("Не удалось распаковать сохранение: {}", error))?;
    Ok(inner)
}

/// Python's `bytes.__repr__` for the error message (first 8 bytes only).
fn python_bytes_repr(bytes: &[u8]) -> String {
    let use_double = bytes.contains(&b'\'') && !bytes.contains(&b'"');
    let quote = if use_double { '"' } else { '\'' };
    let mut out = String::from("b");
    out.push(quote);
    for &byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\'' if quote == '\'' => out.push_str("\\'"),
            b'"' if quote == '"' => out.push_str("\\\""),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{:02x}", byte)),
        }
    }
    out.push(quote);
    out
}

// ---------------------------------------------------------------------------
// BSII (binary SII) reader
// ---------------------------------------------------------------------------

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, size: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(size)
            .ok_or_else(|| "BSII file truncated".to_string())?;
        if end > self.data.len() {
            return Err("BSII file truncated".to_string());
        }
        let chunk = &self.data[self.pos..end];
        self.pos = end;
        Ok(chunk)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, String> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i64(&mut self) -> Result<i64, String> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn single(&mut self) -> Result<f32, String> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn boolean(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }

    fn string(&mut self) -> Result<String, String> {
        let len = usize::try_from(self.u32()?).unwrap_or(usize::MAX);
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Base-38 encoded string.  Digit 0 is skipped; digits 1..37 map to
    /// `CHAR_TABLE[digit - 1]`, exactly like `bsii_decode._Reader`.
    fn encoded_string(&mut self) -> Result<String, String> {
        let mut value = self.u64()?;
        let mut out = String::new();
        while value != 0 {
            let digit = value % 38;
            value /= 38;
            if digit > 0 {
                out.push(CHAR_TABLE[(digit - 1) as usize] as char);
            }
        }
        Ok(out)
    }

    fn id(&mut self) -> Result<String, String> {
        let count = self.u8()?;
        if count == 0xff {
            let address = self.u64()?;
            let data = address.to_le_bytes();
            let mut parts: Vec<String> = Vec::new();
            let mut current = String::new();
            for (index, byte) in data.iter().enumerate() {
                if index % 2 == 0 && index > 0 {
                    if index >= data.len() - 2 {
                        current = current.trim_start_matches('0').to_string();
                    }
                    if !current.is_empty() {
                        parts.insert(0, std::mem::take(&mut current));
                    }
                }
                current = format!("{:02x}", byte) + &current;
                if index == data.len() - 1 {
                    current = current.trim_start_matches('0').to_string();
                    if !current.is_empty() {
                        parts.insert(0, current.clone());
                    }
                }
            }
            let mut out = String::from("_nameless.");
            out.push_str(&parts.join("."));
            return Ok(out);
        }
        let mut parts = Vec::new();
        for _ in 0..count {
            parts.push(self.encoded_string()?);
        }
        if parts.is_empty() {
            Ok("null".to_string())
        } else {
            Ok(parts.join("."))
        }
    }

    fn ordinal_list(&mut self) -> Result<HashMap<u32, String>, String> {
        let count = self.u32()?;
        let mut out = HashMap::new();
        for _ in 0..count {
            let key = self.u32()?;
            let value = self.string()?;
            out.insert(key, value);
        }
        Ok(out)
    }

    fn vector2(&mut self) -> Result<[f64; 2], String> {
        Ok([self.single()? as f64, self.single()? as f64])
    }

    fn vector3(&mut self) -> Result<[f64; 3], String> {
        Ok([
            self.single()? as f64,
            self.single()? as f64,
            self.single()? as f64,
        ])
    }

    fn vector4(&mut self) -> Result<[f64; 4], String> {
        Ok([
            self.single()? as f64,
            self.single()? as f64,
            self.single()? as f64,
            self.single()? as f64,
        ])
    }

    fn vector7(&mut self) -> Result<[f64; 7], String> {
        let mut out = [0.0; 7];
        for slot in &mut out {
            *slot = self.single()? as f64;
        }
        Ok(out)
    }

    fn vector8(&mut self) -> Result<[f64; 8], String> {
        let mut out = [0.0; 8];
        for slot in &mut out {
            *slot = self.single()? as f64;
        }
        let bias = out[3].floor();
        if !bias.is_finite() {
            return Err("Некорректное число в бинарном сохранении".to_string());
        }
        let bias = bias as i64;
        let low = (bias & 0xfff) - 2048;
        out[0] += (low << 9) as f64;
        let high = ((bias >> 12) & 0xfff) - 2048;
        out[2] += (high << 9) as f64;
        Ok(out)
    }

    fn ivector3(&mut self) -> Result<[i32; 3], String> {
        Ok([self.i32()?, self.i32()?, self.i32()?])
    }

    fn array(&mut self, element_type: u32, version: u32) -> Result<Value, String> {
        let count = self.u32()?;
        let mut items = Vec::new();
        for _ in 0..count {
            let item = match element_type {
                ARRAY_BOOL => Value::Bool(self.boolean()?),
                ARRAY_ENCODED_STRING => Value::Text(self.encoded_string()?),
                ARRAY_ID_A | ARRAY_ID_C | ARRAY_ID_E => Value::Text(self.id()?),
                ARRAY_INT32 => Value::I32(self.i32()?),
                ARRAY_SINGLE => Value::Single(self.single()? as f64),
                ARRAY_UINT16 => Value::U16(self.u16()?),
                ARRAY_UINT32 => Value::U32(self.u32()?),
                ARRAY_UINT64 => Value::U64(self.u64()?),
                ARRAY_UTF8_STRING => Value::Text(self.string()?),
                ARRAY_IVECTOR3 => Value::IVector3(self.ivector3()?),
                ARRAY_VECTOR2 => Value::Vector2(self.vector2()?),
                ARRAY_VECTOR3 => Value::Vector3(self.vector3()?),
                ARRAY_VECTOR4 => Value::Vector4(self.vector4()?),
                ARRAY_VECTOR8 => {
                    if version == 1 {
                        Value::Vector7(self.vector7()?)
                    } else {
                        Value::Vector8(self.vector8()?)
                    }
                }
                ARRAY_INT64 => Value::I64(self.i64()?),
                ARRAY_INT16 => Value::I16(self.i16()?),
                _ => {
                    return Err(format!(
                        "Unknown BSII data type 0x{:x} in array",
                        element_type
                    ))
                }
            };
            items.push(item);
        }
        Ok(Value::Array(items))
    }
}

#[derive(Clone)]
enum Value {
    None,
    Bool(bool),
    I16(i16),
    I32(i32),
    I64(i64),
    U16(u16),
    U32(u32),
    U64(u64),
    Single(f64),
    Text(String),
    Ordinals(HashMap<u32, String>),
    IVector3([i32; 3]),
    Vector2([f64; 2]),
    Vector3([f64; 3]),
    Vector4([f64; 4]),
    Vector7([f64; 7]),
    Vector8([f64; 8]),
    Array(Vec<Value>),
}

#[derive(Clone, Default)]
struct Segment {
    name: String,
    ty: u32,
    value: Value,
}

impl Default for Value {
    fn default() -> Self {
        Value::None
    }
}

#[derive(Clone, Default)]
struct Block {
    ty: u32,
    structure_id: u32,
    validity: bool,
    name: String,
    segments: Vec<Segment>,
    id: String,
}

fn is_array_type(t: u32) -> bool {
    matches!(
        t,
        ARRAY_BOOL
            | ARRAY_ENCODED_STRING
            | ARRAY_ID_A
            | ARRAY_ID_C
            | ARRAY_ID_E
            | ARRAY_INT32
            | ARRAY_INT64
            | ARRAY_INT16
            | ARRAY_SINGLE
            | ARRAY_UINT16
            | ARRAY_UINT32
            | ARRAY_UINT64
            | ARRAY_UTF8_STRING
            | ARRAY_VECTOR2
            | ARRAY_VECTOR3
            | ARRAY_VECTOR4
            | ARRAY_VECTOR8
            | ARRAY_IVECTOR3
    )
}

fn vector_of_array(t: u32) -> Option<u32> {
    match t {
        ARRAY_VECTOR2 => Some(VECTOR2),
        ARRAY_VECTOR3 => Some(VECTOR3),
        ARRAY_VECTOR4 => Some(VECTOR4),
        ARRAY_VECTOR8 => Some(VECTOR8),
        ARRAY_IVECTOR3 => Some(IVECTOR3),
        _ => None,
    }
}

fn read_segment(reader: &mut Reader<'_>) -> Result<Segment, String> {
    let ty = reader.u32()?;
    let mut segment = Segment {
        ty,
        ..Default::default()
    };
    if ty != 0 {
        segment.name = reader.string()?;
    }
    if ty == ORDINAL_STRING {
        segment.value = Value::Ordinals(reader.ordinal_list()?);
    }
    Ok(segment)
}

fn read_value(
    reader: &mut Reader<'_>,
    ty: u32,
    version: u32,
    ordinals: &HashMap<u32, String>,
    block_name: &str,
) -> Result<Value, String> {
    if is_array_type(ty) {
        return reader.array(ty, version);
    }
    let value = match ty {
        0 => Value::None,
        BOOL => Value::Bool(reader.boolean()?),
        ENCODED_STRING => Value::Text(reader.encoded_string()?),
        ID | ID_TYPE2 | ID_TYPE3 => Value::Text(reader.id()?),
        INT32 => Value::I32(reader.i32()?),
        INT64 => Value::I64(reader.i64()?),
        UINT32 | UINT32_TYPE2 => Value::U32(reader.u32()?),
        UINT64 => Value::U64(reader.u64()?),
        UINT16 => Value::U16(reader.u16()?),
        INT16 => Value::I16(reader.i16()?),
        ORDINAL_STRING => {
            let index = reader.u32()?;
            Value::Text(ordinals.get(&index).cloned().unwrap_or_default())
        }
        SINGLE => Value::Single(reader.single()? as f64),
        UTF8_STRING => Value::Text(reader.string()?),
        VECTOR2 => Value::Vector2(reader.vector2()?),
        IVECTOR3 => Value::IVector3(reader.ivector3()?),
        VECTOR3 => Value::Vector3(reader.vector3()?),
        VECTOR4 => Value::Vector4(reader.vector4()?),
        VECTOR8 => {
            if version == 1 {
                Value::Vector7(reader.vector7()?)
            } else {
                Value::Vector8(reader.vector8()?)
            }
        }
        other => {
            return Err(format!(
                "Unknown BSII data type 0x{:x} in {}",
                other, block_name
            ))
        }
    };
    Ok(value)
}

fn decode_block(
    reader: &mut Reader<'_>,
    template: &Block,
    version: u32,
    ordinals: &HashMap<u32, String>,
) -> Result<Block, String> {
    let mut block = Block {
        ty: template.ty,
        structure_id: template.structure_id,
        validity: template.validity,
        name: template.name.clone(),
        segments: template.segments.clone(),
        id: String::new(),
    };
    block.id = reader.id()?;
    for segment in &mut block.segments {
        segment.value = read_value(reader, segment.ty, version, ordinals, &block.name)?;
    }
    Ok(block)
}

fn decode_bsii(raw: &[u8]) -> Result<String, String> {
    let mut reader = Reader::new(raw);
    let signature = reader.u32()?;
    let version = reader.u32()?;
    if version != 1 && version != 2 && version != 3 {
        return Err(format!(
            "Unsupported BSII version {} (signature {})",
            version, signature
        ));
    }

    let mut templates: HashMap<u32, Block> = HashMap::new();
    let mut ordinals: HashMap<u32, HashMap<u32, String>> = HashMap::new();
    let mut decoded: Vec<Block> = Vec::new();

    while reader.pos < reader.data.len() {
        let block_type = reader.u32()?;
        if block_type == 0 {
            let validity = reader.boolean()?;
            if !validity {
                // The reference decoder registers invalid templates too: a
                // data block using that id must still be consumed.
                templates.insert(0, Block::default());
                continue;
            }
            let structure_id = reader.u32()?;
            let name = reader.string()?;
            let mut block = Block {
                structure_id,
                name,
                validity: true,
                ..Default::default()
            };
            loop {
                let segment = read_segment(&mut reader)?;
                if segment.ty == ORDINAL_STRING && !ordinals.contains_key(&structure_id) {
                    if let Value::Ordinals(map) = &segment.value {
                        ordinals.insert(structure_id, map.clone());
                    }
                }
                let last = segment.ty == 0;
                block.segments.push(segment);
                if last {
                    break;
                }
            }
            templates.insert(structure_id, block);
            continue;
        }
        let template = match templates.get(&block_type) {
            Some(template) => template,
            None => continue,
        };
        let block_ordinals = ordinals.get(&block_type).cloned().unwrap_or_default();
        decoded.push(decode_block(
            &mut reader,
            template,
            version,
            &block_ordinals,
        )?);
    }

    let mut lines = vec!["SiiNunit".to_string(), "{".to_string(), String::new()];
    for block in decoded {
        if block.name.is_empty() || block.id.is_empty() || block.id == "null" {
            continue;
        }
        lines.push(format!(" {} : {} {{", block.name, block.id));
        for segment in &block.segments {
            let text = serialize_segment(segment, version)?;
            if !text.is_empty() {
                lines.push(text.trim_end_matches('\n').to_string());
            }
        }
        lines.push("}".to_string());
        lines.push(String::new());
    }
    lines.push("}".to_string());
    Ok(lines.join("\n") + "\n")
}

// ---------------------------------------------------------------------------
// BSII serialization
// ---------------------------------------------------------------------------

fn format_single(value: f64) -> String {
    if value.is_finite() && value == value.trunc() && value.abs() < 1e7 {
        format!("{}", value as i64)
    } else {
        // struct.pack("<f", value)[::-1].hex() == big-endian f32 bits.
        format!("&{:08x}", (value as f32).to_bits())
    }
}

fn is_decimal_text(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    !digits.is_empty() && digits.chars().all(|c| c.to_digit(10).is_some())
}

fn format_string(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".to_string();
    }
    if is_decimal_text(value) || value.chars().all(|c| LIMITED_ALPHABET.contains(c)) {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('"', "\\\""))
}

fn invalid_value(segment: &str) -> String {
    format!("Неверное значение BSII для {}", segment)
}

fn number_string(value: &Value) -> Option<String> {
    match value {
        Value::I16(v) => Some(v.to_string()),
        Value::I32(v) => Some(v.to_string()),
        Value::I64(v) => Some(v.to_string()),
        Value::U16(v) => Some(v.to_string()),
        Value::U32(v) => Some(v.to_string()),
        Value::U64(v) => Some(v.to_string()),
        _ => None,
    }
}

fn is_nil(value: &Value, ty: u32) -> bool {
    match value {
        Value::None => true,
        Value::U32(v) => ty == UINT32 && *v == u32::MAX,
        Value::U16(v) => ty == UINT16 && *v == u16::MAX,
        Value::I16(v) => ty == INT16 && *v == i16::MAX,
        _ => false,
    }
}

fn as_text<'a>(value: &'a Value, segment: &str) -> Result<&'a str, String> {
    match value {
        Value::Text(text) => Ok(text),
        _ => Err(invalid_value(segment)),
    }
}

fn as_single(value: &Value, segment: &str) -> Result<f64, String> {
    match value {
        Value::Single(number) => Ok(*number),
        _ => Err(invalid_value(segment)),
    }
}

fn as_floats<'a>(value: &'a Value, segment: &str) -> Result<&'a [f64], String> {
    match value {
        Value::Vector2(v) => Ok(v),
        Value::Vector3(v) => Ok(v),
        Value::Vector4(v) => Ok(v),
        Value::Vector7(v) => Ok(v),
        Value::Vector8(v) => Ok(v),
        _ => Err(invalid_value(segment)),
    }
}

fn as_integers<'a>(value: &'a Value, segment: &str) -> Result<&'a [i32], String> {
    match value {
        Value::IVector3(v) => Ok(v),
        _ => Err(invalid_value(segment)),
    }
}

fn serialize_vector(name: &str, ty: u32, value: &Value, version: u32) -> Result<String, String> {
    if ty == IVECTOR3 {
        let v = as_integers(value, name)?;
        return Ok(format!(" {}: ({}, {}, {})\n", name, v[0], v[1], v[2]));
    }
    let v = as_floats(value, name)?;
    let line = match ty {
        VECTOR2 => format!(
            " {}: ({}, {})\n",
            name,
            format_single(v[0]),
            format_single(v[1])
        ),
        VECTOR3 => format!(
            " {}: ({}, {}, {})\n",
            name,
            format_single(v[0]),
            format_single(v[1]),
            format_single(v[2])
        ),
        VECTOR4 => format!(
            " {}: ({}; {}, {}, {})\n",
            name,
            format_single(v[0]),
            format_single(v[1]),
            format_single(v[2]),
            format_single(v[3])
        ),
        VECTOR8 if version == 1 => format!(
            " {}: ({}, {}, {}) ({}; {}, {}, {})\n",
            name,
            format_single(v[0]),
            format_single(v[1]),
            format_single(v[2]),
            format_single(v[3]),
            format_single(v[4]),
            format_single(v[5]),
            format_single(v[6])
        ),
        VECTOR8 => format!(
            " {}: ({}, {}, {}) ({}; {}, {}, {})\n",
            name,
            format_single(v[0]),
            format_single(v[1]),
            format_single(v[2]),
            format_single(v[4]),
            format_single(v[5]),
            format_single(v[6]),
            format_single(v[7])
        ),
        _ => {
            return Err(format!(
                "Unknown BSII serialization type 0x{:x} for {}",
                ty, name
            ))
        }
    };
    Ok(line)
}

fn serialize_array(segment: &Segment, version: u32) -> Result<String, String> {
    let name = &segment.name;
    let ty = segment.ty;
    let items = match &segment.value {
        Value::Array(items) => items,
        _ => return Err(invalid_value(name)),
    };
    let mut out = format!(" {}: {}\n", name, items.len());
    for (index, item) in items.iter().enumerate() {
        let text = if ty == ARRAY_BOOL {
            match item {
                Value::Bool(value) => {
                    if *value {
                        "true".to_string()
                    } else {
                        "false".to_string()
                    }
                }
                _ => return Err(invalid_value(name)),
            }
        } else if matches!(ty, ARRAY_ID_A | ARRAY_ID_C | ARRAY_ID_E) {
            as_text(item, name)?.to_string()
        } else if ty == ARRAY_UTF8_STRING {
            format_string(as_text(item, name)?)
        } else if ty == ARRAY_SINGLE {
            format_single(as_single(item, name)?)
        } else if let Some(element_type) = vector_of_array(ty) {
            let nested = Segment {
                name: name.clone(),
                ty: element_type,
                value: item.clone(),
            };
            let line = serialize_segment(&nested, version)?;
            match line.split_once(": ") {
                Some((_, body)) => body.trim_end_matches('\n').to_string(),
                None => return Err(invalid_value(name)),
            }
        } else {
            match item {
                Value::Text(text) => text.clone(),
                other => number_string(other).ok_or_else(|| invalid_value(name))?,
            }
        };
        out.push_str(&format!(" {}[{}]: {}\n", name, index, text));
    }
    Ok(out)
}

fn serialize_segment(segment: &Segment, version: u32) -> Result<String, String> {
    let name = &segment.name;
    let ty = segment.ty;
    if ty == 0 {
        return Ok(String::new());
    }
    if ty == BOOL {
        let value = match &segment.value {
            Value::Bool(value) => *value,
            _ => return Err(invalid_value(name)),
        };
        return Ok(format!(
            " {}: {}\n",
            name,
            if value { "true" } else { "false" }
        ));
    }
    if matches!(
        ty,
        INT32 | INT64 | UINT16 | UINT32 | UINT32_TYPE2 | UINT64 | INT16
    ) {
        let value = if is_nil(&segment.value, ty) {
            "nil".to_string()
        } else {
            number_string(&segment.value).ok_or_else(|| invalid_value(name))?
        };
        return Ok(format!(" {}: {}\n", name, value));
    }
    if ty == SINGLE {
        return Ok(format!(
            " {}: {}\n",
            name,
            format_single(as_single(&segment.value, name)?)
        ));
    }
    if ty == UTF8_STRING {
        return Ok(format!(
            " {}: {}\n",
            name,
            format_string(as_text(&segment.value, name)?)
        ));
    }
    if matches!(ty, ENCODED_STRING | ORDINAL_STRING) {
        let text = as_text(&segment.value, name)?;
        return Ok(format!(
            " {}: {}\n",
            name,
            if text.is_empty() { "\"\"" } else { text }
        ));
    }
    if matches!(ty, ID | ID_TYPE2 | ID_TYPE3) {
        let text = as_text(&segment.value, name)?;
        return Ok(format!(
            " {}: {}\n",
            name,
            if text.is_empty() { "null" } else { text }
        ));
    }
    if matches!(ty, VECTOR2 | VECTOR3 | VECTOR4 | IVECTOR3 | VECTOR8) {
        return serialize_vector(name, ty, &segment.value, version);
    }
    if is_array_type(ty) {
        return serialize_array(segment, version);
    }
    Err(format!(
        "Unknown BSII serialization type 0x{:x} for {}",
        ty, name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;
    use std::io::Write;
    use std::path::Path;

    #[test]
    fn plain_sii_text_roundtrip() {
        let text = "SiiNunit\r\n{\r\n}\r\n";
        let (decoded, kind) = decode_sii(text.as_bytes()).expect("plain SiiN must decode");
        assert_eq!(kind, "text");
        assert_eq!(decoded, text);

        let (decoded_bom, kind_bom) =
            decode_sii(&encode_sii_text(&format!("\u{feff}{}", text)).unwrap())
                .expect("BOM SiiN must decode");
        assert_eq!(kind_bom, "text");
        assert_eq!(decoded_bom, text);
    }

    #[test]
    fn plain_sii_ignores_invalid_utf8() {
        let (text, kind) = decode_sii(b"SiiN\xff\xfeok").expect("invalid bytes must be ignored");
        assert_eq!(kind, "text");
        assert_eq!(text, "SiiNok");
    }

    #[test]
    fn normalize_repeated_carriage_returns() {
        assert_eq!(normalize_newlines("a\r\r\nb"), "a\r\nb");
        assert_eq!(normalize_newlines("a\r\r\r\nb\n"), "a\r\nb\n");
        assert_eq!(normalize_newlines("a\rb"), "a\rb");
        assert_eq!(normalize_newlines("a\nb"), "a\nb");
        assert_eq!(
            decode_sii(b"SiiN\r\r\n{\r\r\r\n}\r\n").unwrap().0,
            "SiiN\r\n{\r\n}\r\n"
        );
    }

    #[test]
    fn encode_sii_text_roundtrip() {
        let text = "SiiNunit\n{\n vehicle : player.truck {\n  brand: \"Volvo\"\n }\n}\n";
        let encoded = encode_sii_text(text).expect("encode must succeed");
        assert_eq!(encoded, text.as_bytes());
        let (decoded, kind) = decode_sii(&encoded).expect("encoded text must decode");
        assert_eq!(kind, "text");
        assert_eq!(decoded, text);
        assert_eq!(encode_sii_text(""), Ok(Vec::new()));
    }

    fn zlib_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).expect("zlib compression");
        encoder.finish().expect("zlib finish")
    }

    fn scsc_container(plain: &[u8], iv: [u8; 16]) -> Vec<u8> {
        type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
        let compressed = zlib_bytes(plain);
        let mut buffer = vec![0u8; compressed.len() + 16];
        let cipher = Aes256CbcEnc::new(
            GenericArray::from_slice(&SII_KEY),
            GenericArray::from_slice(&iv),
        )
        .encrypt_padded_b2b_mut::<Pkcs7>(&compressed, &mut buffer)
        .expect("test encryption");
        let mut raw = vec![b'S', b'c', b's', b'C'];
        raw.resize(HEADER_LEN, 0);
        raw[IV_START..IV_END].copy_from_slice(&iv);
        raw.extend_from_slice(cipher);
        raw
    }

    #[test]
    fn scsc_encrypted_text_roundtrip() {
        let raw = scsc_container(b"SiiNunit\r\r\n{\r\n}\r\n", [0x11; 16]);
        let (text, kind) = decode_sii(&raw).expect("ScsC text must decode");
        assert_eq!(kind, "encrypted-text");
        assert_eq!(text, "SiiNunit\r\n{\r\n}\r\n");

        let (text, kind, error) = decode_sii_optional(&raw);
        assert_eq!(error, "");
        assert_eq!(kind, "encrypted-text");
        assert_eq!(text.as_deref(), Some("SiiNunit\r\n{\r\n}\r\n"));
    }

    #[test]
    fn scsc_header_too_short() {
        let error = decode_sii(b"ScsC12345678901234567890123456789012345678901234567890")
            .expect_err("short header must fail");
        assert!(error.contains("Файл ScsC слишком короткий"), "{}", error);
        let (text, kind, message) = decode_sii_optional(b"ScsC");
        assert_eq!(text, None);
        assert_eq!(kind, "");
        assert_eq!(message, "Файл ScsC слишком короткий");
    }

    #[test]
    fn scsc_bad_ciphertext_length() {
        for extra in [0usize, 1, 15, 17] {
            let mut raw = vec![b'S', b'c', b's', b'C'];
            raw.resize(HEADER_LEN, 0);
            raw.resize(HEADER_LEN + extra, 0x55);
            let error = decode_sii(&raw).expect_err("bad ciphertext length must fail");
            assert!(
                error.contains("Повреждён зашифрованный блок сохранения"),
                "{}",
                error
            );
        }
    }

    #[test]
    fn scsc_bad_padding() {
        use aes::cipher::block_padding::NoPadding;
        type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;

        let mut plaintext = [0u8; 16];
        plaintext[15] = 0; // PKCS#7 padding byte must be 1..=16.
        let mut ciphertext = [0u8; 16];
        Aes256CbcEnc::new(
            GenericArray::from_slice(&SII_KEY),
            GenericArray::from_slice(&[0u8; 16]),
        )
        .encrypt_padded_b2b_mut::<NoPadding>(&plaintext, &mut ciphertext)
        .expect("test encryption");
        let mut raw = vec![b'S', b'c', b's', b'C'];
        raw.resize(HEADER_LEN, 0);
        raw.extend_from_slice(&ciphertext);
        let error = decode_sii(&raw).expect_err("invalid padding must fail");
        assert!(
            error.contains("Неверное заполнение при расшифровке сохранения"),
            "{}",
            error
        );
    }

    #[test]
    fn scsc_bad_zlib() {
        type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
        let garbage = b"this is definitely not a zlib stream";
        let mut buffer = vec![0u8; garbage.len() + 16];
        let cipher = Aes256CbcEnc::new(
            GenericArray::from_slice(&SII_KEY),
            GenericArray::from_slice(&[0x42; 16]),
        )
        .encrypt_padded_b2b_mut::<Pkcs7>(garbage, &mut buffer)
        .expect("test encryption");
        let mut raw = vec![b'S', b'c', b's', b'C'];
        raw.resize(HEADER_LEN, 0);
        raw[IV_START..IV_END].copy_from_slice(&[0x42; 16]);
        raw.extend_from_slice(cipher);
        let error = decode_sii(&raw).expect_err("invalid zlib must fail");
        assert!(
            error.contains("Не удалось распаковать сохранение"),
            "{}",
            error
        );
    }

    #[test]
    fn scsc_unknown_inner_format() {
        let raw = scsc_container(b"not a save", [0x33; 16]);
        let error = decode_sii(&raw).expect_err("unknown inner format must fail");
        assert_eq!(error, "Неизвестный формат внутри зашифрованного сохранения");
    }

    /// Build a small binary SII fixture: one `vehicle` template with a string,
    /// a boolean and a float, plus one data block named `truck`.
    fn bsii_fixture(signature: &[u8; 4]) -> Vec<u8> {
        let mut raw = Vec::new();
        raw.extend_from_slice(signature);
        raw.extend_from_slice(&2u32.to_le_bytes()); // supported version

        // Template block.
        raw.extend_from_slice(&0u32.to_le_bytes()); // block_type == 0
        raw.push(1); // validity
        raw.extend_from_slice(&1u32.to_le_bytes()); // structure_id
        raw.extend_from_slice(&7u32.to_le_bytes());
        raw.extend_from_slice(b"vehicle"); // template name
        for segment in [
            (UTF8_STRING, "brand"),
            (BOOL, "is_valid"),
            (SINGLE, "mass"),
            (0, ""),
        ] {
            raw.extend_from_slice(&segment.0.to_le_bytes());
            if segment.0 != 0 {
                raw.extend_from_slice(&(segment.1.len() as u32).to_le_bytes());
                raw.extend_from_slice(segment.1.as_bytes());
            }
        }

        // Data block: structure id 1, encoded id "truck".
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.push(1); // id part count
        let mut encoded_id = 0u64;
        for (power, ch) in "truck".chars().enumerate() {
            let digit = CHAR_TABLE.iter().position(|c| *c as char == ch).unwrap() as u64 + 1;
            encoded_id = encoded_id.wrapping_add(digit * 38u64.pow(power as u32));
        }
        raw.extend_from_slice(&encoded_id.to_le_bytes());
        raw.extend_from_slice(&5u32.to_le_bytes());
        raw.extend_from_slice(b"volvo");
        raw.push(1); // bool true
        raw.extend_from_slice(&2.0f32.to_le_bytes());
        raw
    }

    #[test]
    fn binary_bsii_and_iisb_fixtures() {
        let expected =
            "SiiNunit\n{\n\n vehicle : truck {\n brand: volvo\n is_valid: true\n mass: 2\n}\n\n}\n";
        for signature in [b"BSII", b"IISB"] {
            let raw = bsii_fixture(signature);
            let (text, kind) = decode_sii(&raw).expect("BSII fixture must decode");
            assert_eq!(kind, "binary");
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn binary_bsii_truncated_fails_closed() {
        let raw = bsii_fixture(b"BSII");
        for length in 0..=raw.len() {
            let result = decode_sii_optional(&raw[..length]);
            match result.1.as_str() {
                "binary" => assert!(result.0.unwrap().starts_with("SiiNunit")),
                _ => assert!(
                    result.2.contains("Неизвестный формат SII")
                        || result
                            .2
                            .contains("Не удалось прочитать бинарное сохранение")
                ),
            }
        }
        let error = decode_sii(&raw[..raw.len() - 1]).expect_err("cut float must fail");
        assert!(error.contains("Не удалось прочитать бинарное сохранение"));
    }

    #[test]
    fn scsc_encrypted_binary_roundtrip() {
        let inner = bsii_fixture(b"BSII");
        let raw = scsc_container(&inner, [0x77; 16]);
        let (text, kind) = decode_sii(&raw).expect("ScsC BSII must decode");
        assert_eq!(kind, "encrypted-binary");
        assert_eq!(text, decode_sii(&inner).unwrap().0);
    }

    #[test]
    fn binary_bsii_bad_version() {
        let mut raw = bsii_fixture(b"BSII");
        raw[4..8].copy_from_slice(&9u32.to_le_bytes());
        let error = decode_sii(&raw).expect_err("bad version must fail");
        assert!(error.contains("Unsupported BSII version 9"), "{}", error);
    }

    #[test]
    fn unknown_format_error() {
        let error = decode_sii(b"\x00\x01\xff\xfeabcdefghijkl").expect_err("must fail");
        assert_eq!(error, "Неизвестный формат SII: b'\\x00\\x01\\xff\\xfeabcd'");
    }

    #[test]
    fn optional_decoder_never_panics_on_arbitrary_bytes() {
        for len in 0..64 {
            let raw: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let (text, kind, error) = decode_sii_optional(&raw);
            if text.is_some() {
                assert!(!kind.is_empty());
                assert!(error.is_empty());
            } else {
                assert!(kind.is_empty());
                assert!(!error.is_empty());
            }
        }
    }

    fn hex_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
            .collect()
    }

    /// Byte-for-byte parity with `bsii_decode.decode_bsii` for a fixture
    /// covering strings, arrays, ids, ordinals, vectors and integer types.
    #[test]
    fn binary_bsii_matches_python_reference() {
        let raw = hex_bytes(concat!(
            "42534949020000000000000001010000000700000076656869636c6501000000050000007469746c65",
            "0200000004000000746167730300000004000000636f64650500000005000000726174696f09000000",
            "03000000706f731700000005000000636f6c6f721900000003000000726f741100000004000000697665",
            "632500000005000000636f756e742700000005000000666c6167732f00000006000000666c61677332",
            "2900000005000000736d616c6c2b000000060000007573686f72743100000003000000626967330000",
            "0004000000756269673500000007000000656e61626c6564370000000400000063697479",
            "020000000700000006000000707261677565090000000400000062726e6f",
            "39000000060000007461726765743a000000050000006c696e6b7326000000040000006e756d7336000000050000",
            "00626f6f6c73060000000700000073696e676c65730800000006000000706f696e7473120000000700",
            "000069706f696e7473000000000100000002e2b9378600000000eabba702000000000b0000006865",
            "6c6c6f20776f726c640200000005000000616c7068610900000074776f20776f726473274b000000",
            "0000000000c03f0000803f000000c0000060400000803f0000004000004040000080400000803f00",
            "00004000004040000020450000a0400000c0400000e04000000041ffffffff02000000fdfffffffb",
            "ffffffffffffff07000000ff7fffff00e68ee7fdffffff0034e230040000000009000000011b35fe",
            "480000000002000000010b00000000000000010c0000000000000002000000ffffffff0200000002",
            "0000000100020000000000c03f000010c0020000000000803f000000400000404000008040010000",
            "00010000000200000003000000"
        ));
        let expected = "SiiNunit
{

 vehicle : player.truck {
 title: \"hello world\"
 tags: 2
 tags[0]: alpha
 tags[1]: \"two words\"
 code: abc
 ratio: &3fc00000
 pos: (1, -2, &40600000)
 color: (1; 2, 3, 4)
 rot: (262145, 2, -1048573) (5; 6, 7, 8)
 ivec: (-1, 2, -3)
 count: -5
 flags: nil
 flags2: 7
 small: nil
 ushort: nil
 big: -9000000000
 ubig: 18000000000
 enabled: false
 city: brno
 target: garage
 links: 2
 links[0]: a
 links[1]: b
 nums: 2
 nums[0]: -1
 nums[1]: 2
 bools: 2
 bools[0]: true
 bools[1]: false
 singles: 2
 singles[0]: &3fc00000
 singles[1]: &c0100000
 points: 2
 points[0]: (1, 2)
 points[1]: (3, 4)
 ipoints: 1
 ipoints[0]: (1, 2, 3)
}

}
";
        let (text, kind) = decode_sii(&raw).expect("rich BSII fixture must decode");
        assert_eq!(kind, "binary");
        assert_eq!(text, expected);
    }

    /// Skipped at runtime unless ETS2_TEST_SAVE points at an existing save.
    #[test]
    fn real_save_roundtrip_when_env_var_set() {
        let Ok(path) = std::env::var("ETS2_TEST_SAVE") else {
            eprintln!("SKIP: ETS2_TEST_SAVE is not set");
            return;
        };
        let path = Path::new(&path);
        if !path.is_file() {
            eprintln!("SKIP: ETS2_TEST_SAVE does not point to a file");
            return;
        }
        let raw = std::fs::read(path).expect("read ETS2_TEST_SAVE");
        let (text, kind) = decode_sii(&raw).expect("real save must decode");
        assert!(!text.is_empty());
        assert!(
            text.contains("SiiN") || text.lines().any(|line| line.trim_end().ends_with('{')),
            "decoded save has no recognizable units ({})",
            kind
        );
        assert!(matches!(
            kind.as_str(),
            "text" | "encrypted-text" | "binary" | "encrypted-binary"
        ));
        let rewritten = encode_sii_text(&text).expect("re-encode decoded save");
        assert_eq!(decode_sii(&rewritten).unwrap().0, text);
    }
}
