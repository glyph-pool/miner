//! Canonical GPP/1 MessagePack.
//!
//! Canonical output uses shortest integer widths, string map keys sorted by
//! UTF-8 bytes, `bin` for bytes, and no ext, floats, or nil placeholders. The
//! structural scan enforces the same profile before rmpv sees the bytes, so no
//! decoder leniency can slip through.

use rmpv::Value;

use crate::error::{Error, decode_fail, encode_fail};

/// Frame profile limits from the transport spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessagePackLimits {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub max_map_entries: usize,
    pub max_array_entries: usize,
}

pub const DEFAULT_LIMITS: MessagePackLimits = MessagePackLimits {
    max_bytes: crate::message::MAX_FRAME_BYTES,
    max_depth: 8,
    max_map_entries: 64,
    max_array_entries: 4096,
};

/// Encode one value canonically.
pub fn encode_message_pack(value: &Value) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(256);
    write_value(value, &mut out)?;
    Ok(out)
}

fn write_value(value: &Value, out: &mut Vec<u8>) -> Result<(), Error> {
    match value {
        Value::Nil => out.push(0xc0),
        Value::Boolean(true) => out.push(0xc3),
        Value::Boolean(false) => out.push(0xc2),
        Value::Integer(integer) => {
            let value = integer.as_u64().ok_or_else(|| {
                encode_fail("negative integers are not allowed on the GPP/1 wire")
            })?;
            write_integer(value, out);
        }
        Value::F32(_) | Value::F64(_) => {
            return Err(encode_fail("floating-point values are not allowed"));
        }
        Value::String(string) => {
            let value = string
                .as_str()
                .ok_or_else(|| encode_fail("strings must be valid UTF-8"))?;
            write_string(value, out);
        }
        Value::Binary(bytes) => write_binary(bytes, out),
        Value::Array(items) => {
            write_array_header(items.len(), out)?;
            for item in items {
                write_value(item, out)?;
            }
        }
        Value::Map(entries) => {
            let mut present: Vec<(&str, &Value)> = Vec::with_capacity(entries.len());
            for (key, item) in entries {
                let key = key
                    .as_str()
                    .ok_or_else(|| encode_fail("map keys must be strings"))?;
                present.push((key, item));
            }
            present.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
            for pair in present.windows(2) {
                if pair[0].0 == pair[1].0 {
                    return Err(encode_fail(format!(
                        "duplicate MessagePack map key: {}",
                        pair[0].0
                    )));
                }
            }
            write_map_header(present.len(), out)?;
            for (key, item) in present {
                write_string(key, out);
                write_value(item, out)?;
            }
        }
        Value::Ext(_, _) => {
            return Err(encode_fail("MessagePack extension types are not allowed"));
        }
    }
    Ok(())
}

fn write_integer(value: u64, out: &mut Vec<u8>) {
    if value <= 0x7f {
        out.push(value as u8);
    } else if value <= 0xff {
        out.push(0xcc);
        out.push(value as u8);
    } else if value <= 0xffff {
        out.push(0xcd);
        out.extend_from_slice(&(value as u16).to_be_bytes());
    } else if value <= 0xffff_ffff {
        out.push(0xce);
        out.extend_from_slice(&(value as u32).to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

fn write_string(value: &str, out: &mut Vec<u8>) {
    let length = value.len();
    if length <= 31 {
        out.push(0xa0 | length as u8);
    } else if length <= 0xff {
        out.push(0xd9);
        out.push(length as u8);
    } else if length <= 0xffff {
        out.push(0xda);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        out.push(0xdb);
        out.extend_from_slice(&(length as u32).to_be_bytes());
    }
    out.extend_from_slice(value.as_bytes());
}

fn write_binary(value: &[u8], out: &mut Vec<u8>) {
    let length = value.len();
    if length <= 0xff {
        out.push(0xc4);
        out.push(length as u8);
    } else if length <= 0xffff {
        out.push(0xc5);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        out.push(0xc6);
        out.extend_from_slice(&(length as u32).to_be_bytes());
    }
    out.extend_from_slice(value);
}

fn write_array_header(length: usize, out: &mut Vec<u8>) -> Result<(), Error> {
    if length <= 15 {
        out.push(0x90 | length as u8);
    } else if length <= 0xffff {
        out.push(0xdc);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else if length <= 0xffff_ffff {
        out.push(0xdd);
        out.extend_from_slice(&(length as u32).to_be_bytes());
    } else {
        return Err(encode_fail("array is too large for MessagePack"));
    }
    Ok(())
}

fn write_map_header(length: usize, out: &mut Vec<u8>) -> Result<(), Error> {
    if length <= 15 {
        out.push(0x80 | length as u8);
    } else if length <= 0xffff {
        out.push(0xde);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else if length <= 0xffff_ffff {
        out.push(0xdf);
        out.extend_from_slice(&(length as u32).to_be_bytes());
    } else {
        return Err(encode_fail("map is too large for MessagePack"));
    }
    Ok(())
}

struct ScanState<'a> {
    bytes: &'a [u8],
    limits: MessagePackLimits,
    offset: usize,
}

/// Validates that `bytes` is exactly one GPP/1-profile MessagePack value.
pub fn scan_message_pack(bytes: &[u8], limits: MessagePackLimits) -> Result<(), Error> {
    if bytes.is_empty() {
        return Err(decode_fail("empty MessagePack frame"));
    }
    if bytes.len() > limits.max_bytes {
        return Err(Error::new(
            "transport.frame_too_large",
            "MessagePack frame exceeds the limit",
        )
        .with_category(crate::error::Category::Transport)
        .with_detail("maxBytes", limits.max_bytes as u64));
    }
    let mut state = ScanState {
        bytes,
        limits,
        offset: 0,
    };
    skip_value(&mut state, 0)?;
    if state.offset != bytes.len() {
        return Err(decode_fail("trailing bytes after MessagePack value"));
    }
    Ok(())
}

/// Strict decode of one MessagePack value: the structural scan runs first.
pub fn decode_message_pack(bytes: &[u8], limits: MessagePackLimits) -> Result<Value, Error> {
    scan_message_pack(bytes, limits)?;
    let mut cursor = bytes;
    rmpv::decode::read_value(&mut cursor)
        .map_err(|error| decode_fail(format!("cannot decode MessagePack frame: {error}")))
}

fn need(state: &ScanState<'_>, count: usize) -> Result<(), Error> {
    if state
        .offset
        .checked_add(count)
        .is_none_or(|end| end > state.bytes.len())
    {
        return Err(decode_fail("truncated MessagePack value"));
    }
    Ok(())
}

fn read_uint(state: &mut ScanState<'_>, size: usize) -> Result<u64, Error> {
    need(state, size)?;
    let mut value = 0u64;
    for index in 0..size {
        value = value * 256 + u64::from(state.bytes[state.offset + index]);
    }
    state.offset += size;
    Ok(value)
}

fn read_string(state: &mut ScanState<'_>, length: u64) -> Result<String, Error> {
    let length = usize::try_from(length).map_err(|_| decode_fail("truncated MessagePack value"))?;
    need(state, length)?;
    let slice = &state.bytes[state.offset..state.offset + length];
    state.offset += length;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| decode_fail("invalid UTF-8 string in MessagePack value"))
}

fn skip_bytes(state: &mut ScanState<'_>, length: u64) -> Result<(), Error> {
    let length = usize::try_from(length).map_err(|_| decode_fail("truncated MessagePack value"))?;
    need(state, length)?;
    state.offset += length;
    Ok(())
}

fn skip_value(state: &mut ScanState<'_>, depth: usize) -> Result<(), Error> {
    if depth > state.limits.max_depth {
        return Err(decode_fail("MessagePack nesting exceeds the allowed depth"));
    }
    need(state, 1)?;
    let prefix = state.bytes[state.offset];
    state.offset += 1;

    if prefix <= 0x7f {
        return Ok(());
    }
    if prefix >= 0xe0 {
        return Err(decode_fail("negative integers are not valid GPP/1 values"));
    }
    if (0x80..=0x8f).contains(&prefix) {
        return scan_map(state, depth, u64::from(prefix & 0x0f));
    }
    if (0x90..=0x9f).contains(&prefix) {
        return scan_array(state, depth, u64::from(prefix & 0x0f));
    }
    if (0xa0..=0xbf).contains(&prefix) {
        read_string(state, u64::from(prefix & 0x1f))?;
        return Ok(());
    }

    match prefix {
        0xc0 | 0xc2 | 0xc3 => Ok(()),
        0xc1 => Err(decode_fail("reserved MessagePack prefix 0xc1")),
        0xc4 => {
            let length = read_uint(state, 1)?;
            skip_bytes(state, length)
        }
        0xc5 => {
            let length = read_uint(state, 2)?;
            skip_bytes(state, length)
        }
        0xc6 => {
            let length = read_uint(state, 4)?;
            skip_bytes(state, length)
        }
        0xc7 | 0xc8 | 0xc9 | 0xd4 | 0xd5 | 0xd6 | 0xd7 | 0xd8 => {
            Err(decode_fail("MessagePack extension types are not allowed"))
        }
        0xca | 0xcb => Err(decode_fail("floating-point values are not allowed")),
        0xcc | 0xd0 => {
            read_uint(state, 1)?;
            Ok(())
        }
        0xcd | 0xd1 => {
            read_uint(state, 2)?;
            Ok(())
        }
        0xce | 0xd2 => {
            read_uint(state, 4)?;
            Ok(())
        }
        0xcf | 0xd3 => {
            read_uint(state, 8)?;
            Ok(())
        }
        0xd9 => {
            let length = read_uint(state, 1)?;
            read_string(state, length)?;
            Ok(())
        }
        0xda => {
            let length = read_uint(state, 2)?;
            read_string(state, length)?;
            Ok(())
        }
        0xdb => {
            let length = read_uint(state, 4)?;
            read_string(state, length)?;
            Ok(())
        }
        0xdc => {
            let count = read_uint(state, 2)?;
            scan_array(state, depth, count)
        }
        0xdd => {
            let count = read_uint(state, 4)?;
            scan_array(state, depth, count)
        }
        0xde => {
            let count = read_uint(state, 2)?;
            scan_map(state, depth, count)
        }
        0xdf => {
            let count = read_uint(state, 4)?;
            scan_map(state, depth, count)
        }
        _ => Err(decode_fail(format!(
            "unsupported MessagePack prefix 0x{prefix:02x}"
        ))),
    }
}

fn scan_array(state: &mut ScanState<'_>, depth: usize, count: u64) -> Result<(), Error> {
    if count > state.limits.max_array_entries as u64 {
        return Err(decode_fail("MessagePack array exceeds the allowed length"));
    }
    for _ in 0..count {
        skip_value(state, depth + 1)?;
    }
    Ok(())
}

fn scan_map(state: &mut ScanState<'_>, depth: usize, count: u64) -> Result<(), Error> {
    if count > state.limits.max_map_entries as u64 {
        return Err(decode_fail("MessagePack map exceeds the allowed length"));
    }
    let mut seen: Vec<String> = Vec::with_capacity(count as usize);
    for _ in 0..count {
        need(state, 1)?;
        let prefix = state.bytes[state.offset];
        let key_length = if (0xa0..=0xbf).contains(&prefix) {
            state.offset += 1;
            u64::from(prefix & 0x1f)
        } else if prefix == 0xd9 {
            state.offset += 1;
            read_uint(state, 1)?
        } else if prefix == 0xda {
            state.offset += 1;
            read_uint(state, 2)?
        } else if prefix == 0xdb {
            state.offset += 1;
            read_uint(state, 4)?
        } else {
            return Err(decode_fail("MessagePack map keys must be strings"));
        };
        let key = read_string(state, key_length)?;
        if seen.contains(&key) {
            return Err(decode_fail(format!("duplicate MessagePack map key: {key}")));
        }
        seen.push(key);
        skip_value(state, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmpv::Value;

    fn value(bytes: &[u8]) -> Value {
        rmpv::decode::read_value(&mut &bytes[..]).unwrap()
    }

    #[test]
    fn canonical_integer_widths() {
        for (number, bytes) in [
            (0u64, vec![0x00]),
            (127, vec![0x7f]),
            (128, vec![0xcc, 0x80]),
            (255, vec![0xcc, 0xff]),
            (256, vec![0xcd, 0x01, 0x00]),
            (65_535, vec![0xcd, 0xff, 0xff]),
            (65_536, vec![0xce, 0x00, 0x01, 0x00, 0x00]),
            (
                u64::MAX,
                vec![0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            ),
        ] {
            let encoded = encode_message_pack(&Value::from(number)).unwrap();
            assert_eq!(encoded, bytes, "integer {number}");
            assert_eq!(
                decode_message_pack(&bytes, DEFAULT_LIMITS).unwrap(),
                Value::from(number)
            );
        }
    }

    #[test]
    fn keys_sort_by_utf8_bytes() {
        let map = Value::Map(vec![
            (Value::from("type"), Value::from(1)),
            (Value::from("id"), Value::from(2)),
            (Value::from("payload"), Value::from(3)),
            (Value::from("v"), Value::from(4)),
            (Value::from("ts"), Value::from(5)),
        ]);
        let encoded = encode_message_pack(&map).unwrap();
        assert_eq!(
            encoded,
            vec![
                0x85, 0xa2, b'i', b'd', 0x02, 0xa7, b'p', b'a', b'y', b'l', b'o', b'a', b'd', 0x03,
                0xa2, b't', b's', 0x05, 0xa4, b't', b'y', b'p', b'e', 0x01, 0xa1, b'v', 0x04,
            ]
        );
        assert_eq!(encode_message_pack(&value(&encoded)).unwrap(), encoded);
    }

    #[test]
    fn rejects_profile_violations() {
        // negative fixint
        assert!(scan_message_pack(&[0xff], DEFAULT_LIMITS).is_err());
        // float32
        assert!(scan_message_pack(&[0xca, 0, 0, 0, 0], DEFAULT_LIMITS).is_err());
        // ext8
        assert!(scan_message_pack(&[0xc7, 1, 0, 0xff], DEFAULT_LIMITS).is_err());
        // reserved
        assert!(scan_message_pack(&[0xc1], DEFAULT_LIMITS).is_err());
        // trailing byte
        assert!(scan_message_pack(&[0x01, 0x02], DEFAULT_LIMITS).is_err());
        // duplicate map key
        assert!(
            scan_message_pack(&[0x82, 0xa1, b'a', 0x01, 0xa1, b'a', 0x02], DEFAULT_LIMITS).is_err()
        );
        // non-string map key
        assert!(scan_message_pack(&[0x81, 0x01, 0x02], DEFAULT_LIMITS).is_err());
        // truncated bin
        assert!(scan_message_pack(&[0xc4, 0x02, 0x00], DEFAULT_LIMITS).is_err());
        // empty
        assert!(scan_message_pack(&[], DEFAULT_LIMITS).is_err());
    }

    #[test]
    fn rejects_oversized_frame() {
        let limits = MessagePackLimits {
            max_bytes: 4,
            ..DEFAULT_LIMITS
        };
        let error = scan_message_pack(&[0xa5, b'a', b'b', b'c', b'd', b'e'], limits).unwrap_err();
        assert_eq!(error.code, "transport.frame_too_large");
    }

    #[test]
    fn rejects_encoding_violations() {
        assert!(encode_message_pack(&Value::F64(1.5)).is_err());
        assert!(encode_message_pack(&Value::Ext(1, vec![0])).is_err());
        assert_eq!(
            encode_message_pack(&Value::from(-1)).unwrap_err().code,
            "protocol.encode"
        );
        let duplicate = Value::Map(vec![
            (Value::from("a"), Value::from(1)),
            (Value::from("a"), Value::from(2)),
        ]);
        assert!(encode_message_pack(&duplicate).is_err());
    }
}
