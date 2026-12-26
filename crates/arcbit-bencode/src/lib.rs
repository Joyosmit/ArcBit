//! Strict, zero-dependency (besides `thiserror`) Bencode encoder/decoder tailored for BitTorrent.
//!
//! Key capabilities:
//! - Preserves exact raw byte spans (`Range<usize>`) for any decoded value so `info_hash`
//!   calculation (`SHA-1(raw_info)`) is 100% byte-exact even for non-canonically ordered torrents.
//! - Supports `decode_prefix` for protocols like BEP-0009 (`ut_metadata`) where binary data
//!   immediately follows a bencoded dictionary.
//! - Canonical encoder outputs lexicographically sorted dictionary keys per BEP-0003.

use std::collections::BTreeMap;
use std::ops::Range;
use thiserror::Error;

/// Errors returned while decoding Bencode data.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BencodeError {
    #[error("unexpected end of input at byte {0}")]
    UnexpectedEof(usize),
    #[error("unexpected byte 0x{byte:02x} at position {pos}")]
    UnexpectedByte { byte: u8, pos: usize },
    #[error("invalid integer encoding at position {0}")]
    InvalidInteger(usize),
    #[error("invalid byte string length at position {0}")]
    InvalidStringLength(usize),
    #[error("dictionary key must be a byte string at position {0}")]
    NonStringDictKey(usize),
    #[error("trailing data starting at byte {0}")]
    TrailingData(usize),
    #[error("maximum nesting depth exceeded at position {0}")]
    MaxDepthExceeded(usize),
}

const MAX_DEPTH: usize = 64;

/// A decoded Bencode value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BencodeValue {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BencodeValue>),
    Dict(BTreeMap<Vec<u8>, BencodeValue>),
}

impl BencodeValue {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            BencodeValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            BencodeValue::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    pub fn as_list(&self) -> Option<&[BencodeValue]> {
        match self {
            BencodeValue::List(l) => Some(l.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, BencodeValue>> {
        match self {
            BencodeValue::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn dict_get(&self, key: &[u8]) -> Option<&BencodeValue> {
        self.as_dict().and_then(|d| d.get(key))
    }

    pub fn bytes(b: impl Into<Vec<u8>>) -> Self {
        BencodeValue::Bytes(b.into())
    }

    pub fn str_bytes(s: &str) -> Self {
        BencodeValue::Bytes(s.as_bytes().to_vec())
    }
}

/// Decoded value together with the exact byte span of a top-level dictionary field (e.g. `info`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedWithSpan {
    pub value: BencodeValue,
    pub target_span: Option<Range<usize>>,
}

/// Decode a complete Bencode buffer. Rejects any trailing bytes.
pub fn decode(input: &[u8]) -> Result<BencodeValue, BencodeError> {
    let (val, consumed) = decode_prefix(input)?;
    if consumed != input.len() {
        return Err(BencodeError::TrailingData(consumed));
    }
    Ok(val)
}

/// Decode a single Bencode value from the start of `input`, returning `(value, bytes_consumed)`.
/// Essential for BEP-0009 `ut_metadata` messages where raw metadata bytes follow a header dict.
pub fn decode_prefix(input: &[u8]) -> Result<(BencodeValue, usize), BencodeError> {
    let mut parser = Parser {
        input,
        pos: 0,
        target_key: None,
        target_span: None,
    };
    let val = parser.parse_value(0)?;
    Ok((val, parser.pos))
}

/// Decode a complete Bencode buffer and capture the exact byte range of a top-level dictionary
/// key's value (for example `b"info"` in a `.torrent` file).
pub fn decode_capturing_key(
    input: &[u8],
    top_level_key: &[u8],
) -> Result<DecodedWithSpan, BencodeError> {
    let mut parser = Parser {
        input,
        pos: 0,
        target_key: Some(top_level_key),
        target_span: None,
    };
    let value = parser.parse_value(0)?;
    if parser.pos != input.len() {
        return Err(BencodeError::TrailingData(parser.pos));
    }
    Ok(DecodedWithSpan {
        value,
        target_span: parser.target_span,
    })
}

/// Encode a `BencodeValue` into canonical Bencode bytes (dictionary keys sorted lexicographically).
pub fn encode(value: &BencodeValue) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(value, &mut out);
    out
}

/// Append canonical Bencode encoding of `value` to `out`.
pub fn encode_into(value: &BencodeValue, out: &mut Vec<u8>) {
    match value {
        BencodeValue::Int(i) => {
            out.push(b'i');
            out.extend_from_slice(i.to_string().as_bytes());
            out.push(b'e');
        }
        BencodeValue::Bytes(b) => {
            out.extend_from_slice(b.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(b);
        }
        BencodeValue::List(items) => {
            out.push(b'l');
            for item in items {
                encode_into(item, out);
            }
            out.push(b'e');
        }
        BencodeValue::Dict(map) => {
            out.push(b'd');
            // BTreeMap<Vec<u8>, _> iterates in raw byte lexicographical order per BEP-0003.
            for (k, v) in map {
                out.extend_from_slice(k.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(k);
                encode_into(v, out);
            }
            out.push(b'e');
        }
    }
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    target_key: Option<&'a [u8]>,
    target_span: Option<Range<usize>>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Result<u8, BencodeError> {
        self.input
            .get(self.pos)
            .copied()
            .ok_or(BencodeError::UnexpectedEof(self.pos))
    }

    fn parse_value(&mut self, depth: usize) -> Result<BencodeValue, BencodeError> {
        if depth > MAX_DEPTH {
            return Err(BencodeError::MaxDepthExceeded(self.pos));
        }
        match self.peek()? {
            b'i' => self.parse_int().map(BencodeValue::Int),
            b'l' => self.parse_list(depth),
            b'd' => self.parse_dict(depth),
            b'0'..=b'9' => self.parse_bytes().map(BencodeValue::Bytes),
            byte => Err(BencodeError::UnexpectedByte {
                byte,
                pos: self.pos,
            }),
        }
    }

    fn parse_int(&mut self) -> Result<i64, BencodeError> {
        let start_pos = self.pos;
        self.pos += 1; // consume 'i'
        let digits_start = self.pos;
        while self.pos < self.input.len() && self.input[self.pos] != b'e' {
            self.pos += 1;
        }
        if self.pos >= self.input.len() {
            return Err(BencodeError::UnexpectedEof(self.pos));
        }
        let slice = &self.input[digits_start..self.pos];
        self.pos += 1; // consume 'e'

        if slice.is_empty() {
            return Err(BencodeError::InvalidInteger(start_pos));
        }
        // Reject negative zero ("-0") and leading zeroes ("01", "-01")
        if slice == b"-0" {
            return Err(BencodeError::InvalidInteger(start_pos));
        }
        if slice.len() > 1 && slice[0] == b'0' {
            return Err(BencodeError::InvalidInteger(start_pos));
        }
        if slice.len() > 2 && slice[0] == b'-' && slice[1] == b'0' {
            return Err(BencodeError::InvalidInteger(start_pos));
        }
        let s = std::str::from_utf8(slice).map_err(|_| BencodeError::InvalidInteger(start_pos))?;
        s.parse::<i64>()
            .map_err(|_| BencodeError::InvalidInteger(start_pos))
    }

    fn parse_bytes(&mut self) -> Result<Vec<u8>, BencodeError> {
        let len_start = self.pos;
        while self.pos < self.input.len() && self.input[self.pos] != b':' {
            if !self.input[self.pos].is_ascii_digit() {
                return Err(BencodeError::InvalidStringLength(len_start));
            }
            self.pos += 1;
        }
        if self.pos >= self.input.len() {
            return Err(BencodeError::UnexpectedEof(self.pos));
        }
        let len_slice = &self.input[len_start..self.pos];
        if len_slice.is_empty() || (len_slice.len() > 1 && len_slice[0] == b'0') {
            return Err(BencodeError::InvalidStringLength(len_start));
        }
        let len_str = std::str::from_utf8(len_slice)
            .map_err(|_| BencodeError::InvalidStringLength(len_start))?;
        let len: usize = len_str
            .parse()
            .map_err(|_| BencodeError::InvalidStringLength(len_start))?;
        self.pos += 1; // consume ':'

        let end = self
            .pos
            .checked_add(len)
            .ok_or(BencodeError::InvalidStringLength(len_start))?;
        if end > self.input.len() {
            return Err(BencodeError::UnexpectedEof(self.input.len()));
        }
        let out = self.input[self.pos..end].to_vec();
        self.pos = end;
        Ok(out)
    }

    fn parse_list(&mut self, depth: usize) -> Result<BencodeValue, BencodeError> {
        self.pos += 1; // consume 'l'
        let mut items = Vec::new();
        while self.peek()? != b'e' {
            items.push(self.parse_value(depth + 1)?);
        }
        self.pos += 1; // consume 'e'
        Ok(BencodeValue::List(items))
    }

    fn parse_dict(&mut self, depth: usize) -> Result<BencodeValue, BencodeError> {
        self.pos += 1; // consume 'd'
        let mut map = BTreeMap::new();
        while self.peek()? != b'e' {
            if !self.peek()?.is_ascii_digit() {
                return Err(BencodeError::NonStringDictKey(self.pos));
            }
            let key = self.parse_bytes()?;
            let val_start = self.pos;
            let val = self.parse_value(depth + 1)?;
            let val_end = self.pos;

            if depth == 0 {
                if let Some(target) = self.target_key {
                    if key.as_slice() == target {
                        self.target_span = Some(val_start..val_end);
                    }
                }
            }
            map.insert(key, val);
        }
        self.pos += 1; // consume 'e'
        Ok(BencodeValue::Dict(map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_primitives() {
        let mut dict = BTreeMap::new();
        dict.insert(b"int".to_vec(), BencodeValue::Int(-42));
        dict.insert(b"zero".to_vec(), BencodeValue::Int(0));
        dict.insert(b"bin".to_vec(), BencodeValue::Bytes(vec![0, 1, 255]));
        dict.insert(
            b"list".to_vec(),
            BencodeValue::List(vec![
                BencodeValue::str_bytes("arcbit"),
                BencodeValue::Int(6881),
            ]),
        );
        let root = BencodeValue::Dict(dict);
        let encoded = encode(&root);
        let decoded = decode(&encoded).unwrap();
        assert_eq!(root, decoded);
    }

    #[test]
    fn rejects_invalid_integers() {
        assert!(decode(b"i-0e").is_err());
        assert!(decode(b"i01e").is_err());
        assert!(decode(b"i-01e").is_err());
        assert!(decode(b"ie").is_err());
    }

    #[test]
    fn decode_prefix_leaves_binary_tail() {
        let mut payload = b"d8:msg_typei1e5:piecei0ee".to_vec();
        let raw_tail = vec![0xDE, 0xAD, 0xBE, 0xEF];
        payload.extend_from_slice(&raw_tail);

        let (val, consumed) = decode_prefix(&payload).unwrap();
        assert_eq!(val.dict_get(b"msg_type").and_then(|v| v.as_int()), Some(1));
        assert_eq!(&payload[consumed..], raw_tail.as_slice());
    }

    #[test]
    fn captures_exact_noncanonical_info_span() {
        // Deliberately unsorted keys inside `info` ("z" before "a")
        let raw = b"d8:announce15:http://test/ann4:infod1:zi1e1:a4:teste1:x1:ye";
        let res = decode_capturing_key(raw, b"info").unwrap();
        let span = res.target_span.expect("info span must be captured");
        assert_eq!(&raw[span], b"d1:zi1e1:a4:teste");
    }
}
