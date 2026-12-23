//! Length-prefixed frames: `u32 frame_len | u32 header_len | header JSON | body` (big-endian, as Java's
//! `DataOutputStream` writes them).

use std::collections::HashMap;
use std::io::{self, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const MAX_HEADER: usize = 1 << 20;
pub const MAX_BODY: usize = 64 << 20;
pub const MAX_LOGICAL_HEADER: usize = 512 << 20;
pub const MAX_MARKER_BATCH: usize = 256 << 20;

const FRAGMENT_CHUNK: usize = 1 << 20;
const FRAGMENT_TYPE: &str = "__BlueMapFragment";

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("ipc i/o: {0}")]
    Io(#[from] io::Error),
    #[error("stream ended inside a frame")]
    Truncated,
    #[error("frame too large: header {header} B, body {body} B")]
    TooLarge { header: usize, body: usize },
    #[error("malformed frame length {0}")]
    BadLength(u32),
    #[error("malformed header: {0}")]
    Header(#[from] serde_json::Error),
    #[error("header has no string field \"t\"")]
    NoType,
    #[error("malformed fragmented frame: {0}")]
    BadFragment(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub header: serde_json::Value,
    pub body: Vec<u8>,
}

impl Frame {
    /// The `t` field.
    pub fn kind(&self) -> &str {
        self.header.get("t").and_then(|t| t.as_str()).unwrap_or_default()
    }

    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, IpcError> {
        Ok(T::deserialize(&self.header)?)
    }
}

/// Reads one logical frame; `Ok(None)` on a clean EOF between frames.
pub fn read_frame(r: &mut impl Read) -> Result<Option<Frame>, IpcError> {
    let Some(frame) = read_physical(r)? else { return Ok(None) };
    if frame.kind() != FRAGMENT_TYPE {
        return Ok(Some(frame));
    }

    let first = FragmentInfo::parse(&frame.header)?;
    if first.index != 0 {
        return Err(IpcError::BadFragment("first fragment index is not zero".into()));
    }
    let expected_count = first.expected_count()?;
    if first.count != expected_count {
        return Err(IpcError::BadFragment("fragment count does not match declared lengths".into()));
    }

    let mut header = Vec::with_capacity(first.header_len);
    let mut body = Vec::with_capacity(first.body_len);
    let mut first_frame = Some(frame);
    for index in 0..first.count {
        let frame =
            if index == 0 { first_frame.take().unwrap() } else { read_physical(r)?.ok_or(IpcError::Truncated)? };
        let fragment = FragmentInfo::parse(&frame.header)?;
        if fragment.index != index || !first.same_message(&fragment) {
            return Err(IpcError::BadFragment("fragment sequence or metadata mismatch".into()));
        }
        let (target, expected_len) = if index < first.header_chunks() {
            let offset = index * FRAGMENT_CHUNK;
            (&mut header, (first.header_len - offset).min(FRAGMENT_CHUNK))
        } else {
            let body_index = index - first.header_chunks();
            let offset = body_index * FRAGMENT_CHUNK;
            (&mut body, (first.body_len - offset).min(FRAGMENT_CHUNK))
        };
        if frame.body.len() != expected_len {
            return Err(IpcError::BadFragment("fragment payload length mismatch".into()));
        }
        target.extend_from_slice(&frame.body);
    }

    let header: serde_json::Value = serde_json::from_slice(&header)?;
    if !header.get("t").is_some_and(serde_json::Value::is_string) {
        return Err(IpcError::NoType);
    }
    Ok(Some(Frame { header, body }))
}

fn read_physical(r: &mut impl Read) -> Result<Option<Frame>, IpcError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(IpcError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let frame_len = u32::from_be_bytes(len);
    if frame_len < 4 {
        return Err(IpcError::BadLength(frame_len));
    }
    let header_len = u32::from_be_bytes(read_array(r)?) as usize;
    let rest = frame_len as usize - 4;
    if header_len > rest {
        return Err(IpcError::BadLength(frame_len));
    }
    let body_len = rest - header_len;
    if header_len > MAX_HEADER || body_len > MAX_BODY {
        return Err(IpcError::TooLarge { header: header_len, body: body_len });
    }
    let header_bytes = read_vec(r, header_len)?;
    let body = read_vec(r, body_len)?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)?;
    if !header.get("t").is_some_and(serde_json::Value::is_string) {
        return Err(IpcError::NoType);
    }
    Ok(Some(Frame { header, body }))
}

#[derive(Debug)]
struct FragmentInfo {
    index: usize,
    count: usize,
    header_len: usize,
    body_len: usize,
}

impl FragmentInfo {
    fn parse(header: &serde_json::Value) -> Result<Self, IpcError> {
        fn field(header: &serde_json::Value, name: &str) -> Result<usize, IpcError> {
            header
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| IpcError::BadFragment(format!("invalid {name}")))
        }

        if header.get("t").and_then(serde_json::Value::as_str) != Some(FRAGMENT_TYPE) {
            return Err(IpcError::BadFragment("expected fragment frame".into()));
        }
        let info = Self {
            index: field(header, "index")?,
            count: field(header, "count")?,
            header_len: field(header, "headerLength")?,
            body_len: field(header, "bodyLength")?,
        };
        if info.header_len <= MAX_HEADER || info.header_len > MAX_LOGICAL_HEADER || info.body_len > MAX_BODY {
            return Err(IpcError::BadFragment("declared logical frame size is out of bounds".into()));
        }
        Ok(info)
    }

    fn header_chunks(&self) -> usize {
        self.header_len.div_ceil(FRAGMENT_CHUNK)
    }

    fn expected_count(&self) -> Result<usize, IpcError> {
        self.header_chunks()
            .checked_add(self.body_len.div_ceil(FRAGMENT_CHUNK))
            .filter(|&count| count > 0)
            .ok_or_else(|| IpcError::BadFragment("fragment count overflow".into()))
    }

    fn same_message(&self, other: &Self) -> bool {
        self.count == other.count && self.header_len == other.header_len && self.body_len == other.body_len
    }
}

fn read_array<const N: usize>(r: &mut impl Read) -> Result<[u8; N], IpcError> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).map_err(truncated)?;
    Ok(buf)
}

fn read_vec(r: &mut impl Read, len: usize) -> Result<Vec<u8>, IpcError> {
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).map_err(truncated)?;
    Ok(buf)
}

fn truncated(e: io::Error) -> IpcError {
    if e.kind() == io::ErrorKind::UnexpectedEof { IpcError::Truncated } else { IpcError::Io(e) }
}

/// Writes one frame with a single `write_all` and flushes.
pub fn write_frame(w: &mut impl Write, header: &impl Serialize, body: &[u8]) -> Result<(), IpcError> {
    let header = serde_json::to_vec(header)?;
    if header.len() > MAX_LOGICAL_HEADER || body.len() > MAX_BODY {
        return Err(IpcError::TooLarge { header: header.len(), body: body.len() });
    }
    if header.len() <= MAX_HEADER {
        write_physical(w, &header, body)?;
        w.flush()?;
        return Ok(());
    }

    let header_chunks = header.len().div_ceil(FRAGMENT_CHUNK);
    let count = header_chunks + body.len().div_ceil(FRAGMENT_CHUNK);
    for index in 0..count {
        let chunk = if index < header_chunks {
            let offset = index * FRAGMENT_CHUNK;
            &header[offset..(offset + FRAGMENT_CHUNK).min(header.len())]
        } else {
            let body_index = index - header_chunks;
            let offset = body_index * FRAGMENT_CHUNK;
            &body[offset..(offset + FRAGMENT_CHUNK).min(body.len())]
        };
        let fragment = serde_json::json!({
            "t": FRAGMENT_TYPE,
            "index": index,
            "count": count,
            "headerLength": header.len(),
            "bodyLength": body.len(),
        });
        let fragment_header = serde_json::to_vec(&fragment)?;
        write_physical(w, &fragment_header, chunk)?;
    }
    w.flush()?;
    Ok(())
}

fn write_physical(w: &mut impl Write, header: &[u8], body: &[u8]) -> Result<(), IpcError> {
    if header.len() > MAX_HEADER || body.len() > MAX_BODY {
        return Err(IpcError::TooLarge { header: header.len(), body: body.len() });
    }
    let mut buf = Vec::with_capacity(8 + header.len() + body.len());
    buf.extend_from_slice(&((4 + header.len() + body.len()) as u32).to_be_bytes());
    buf.extend_from_slice(&(header.len() as u32).to_be_bytes());
    buf.extend_from_slice(header);
    buf.extend_from_slice(body);
    w.write_all(&buf)?;
    Ok(())
}

/// Joins `Markers` continuation frames per map.
#[derive(Default)]
pub struct MarkerAssembler {
    partial: HashMap<String, Vec<u8>>,
    discard: std::collections::HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MarkerPart {
    Pending,
    Complete(Vec<u8>),
    TooLarge,
}

impl MarkerAssembler {
    /// Returns the complete JSON at the end of a batch, and discards over-limit batches through their final part.
    pub fn push(&mut self, map: &str, more: bool, body: Vec<u8>) -> MarkerPart {
        self.push_with_limit(map, more, body, MAX_MARKER_BATCH)
    }

    fn push_with_limit(&mut self, map: &str, more: bool, body: Vec<u8>, limit: usize) -> MarkerPart {
        if self.discard.contains(map) {
            if !more {
                self.discard.remove(map);
            }
            return MarkerPart::Pending;
        }
        let mut acc = self.partial.remove(map).unwrap_or_default();
        if acc.len().checked_add(body.len()).is_none_or(|len| len > limit) {
            if more {
                self.discard.insert(map.to_owned());
            }
            return MarkerPart::TooLarge;
        }
        acc.extend_from_slice(&body);
        if more {
            self.partial.insert(map.to_owned(), acc);
            return MarkerPart::Pending;
        }
        MarkerPart::Complete(acc)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::json;

    use super::*;

    fn encode(header: &serde_json::Value, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_frame(&mut out, header, body).unwrap();
        out
    }

    #[test]
    fn round_trip_with_and_without_body() {
        let mut stream = encode(&json!({"t": "Shutdown"}), b"");
        stream.extend(encode(&json!({"t": "Markers", "map": "w", "more": false}), b"{\"a\":1}"));
        let mut r = Cursor::new(stream);
        let a = read_frame(&mut r).unwrap().unwrap();
        assert_eq!((a.kind(), a.body.len()), ("Shutdown", 0));
        let b = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(b.kind(), "Markers");
        assert_eq!(b.body, b"{\"a\":1}");
        assert!(read_frame(&mut r).unwrap().is_none());
    }

    #[test]
    fn oversized_logical_header_round_trips_as_fragments() {
        let value = json!({"t": "Ready", "payload": "x".repeat(MAX_HEADER * 2)});
        let body = vec![b'b'; FRAGMENT_CHUNK + 123];
        let mut wire = Vec::new();
        write_frame(&mut wire, &value, &body).unwrap();
        write_frame(&mut wire, &json!({"t": "Shutdown"}), b"").unwrap();
        let mut reader = Cursor::new(wire);
        let frame = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(frame.header, value);
        assert_eq!(frame.body, body);
        assert_eq!(read_frame(&mut reader).unwrap().unwrap().kind(), "Shutdown");
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn truncated_and_malformed_fragments_are_rejected() {
        let value = json!({"t": "Ready", "payload": "x".repeat(MAX_HEADER * 2)});
        let mut wire = Vec::new();
        write_frame(&mut wire, &value, b"").unwrap();
        let frame_len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        let first_frame_len = 4 + frame_len;
        let truncated = &wire[..first_frame_len];
        assert!(matches!(read_frame(&mut Cursor::new(truncated)), Err(IpcError::Truncated)));

        let malformed = serde_json::json!({
            "t": FRAGMENT_TYPE,
            "index": 0,
            "count": 99,
            "headerLength": MAX_HEADER + 1,
            "bodyLength": 0,
        });
        let mut malformed_wire = Vec::new();
        write_physical(&mut malformed_wire, &serde_json::to_vec(&malformed).unwrap(), &vec![0; MAX_HEADER]).unwrap();
        assert!(matches!(read_frame(&mut Cursor::new(malformed_wire)), Err(IpcError::BadFragment(_))));
    }

    #[test]
    fn layout_is_big_endian_lengths() {
        let bytes = encode(&json!({"t": "X"}), b"ab");
        let header = br#"{"t":"X"}"#;
        assert_eq!(&bytes[..4], &((4 + header.len() + 2) as u32).to_be_bytes());
        assert_eq!(&bytes[4..8], &(header.len() as u32).to_be_bytes());
        assert_eq!(&bytes[8..8 + header.len()], header);
        assert_eq!(&bytes[8 + header.len()..], b"ab");
    }

    #[test]
    fn truncation_anywhere_is_an_error() {
        let full = encode(&json!({"t": "X"}), b"body");
        for cut in 1..full.len() {
            let err = read_frame(&mut Cursor::new(&full[..cut])).unwrap_err();
            assert!(matches!(err, IpcError::Truncated), "cut at {cut}: {err}");
        }
    }

    #[test]
    fn rejects_bad_lengths_and_headers() {
        let mut short = 3u32.to_be_bytes().to_vec();
        short.extend(0u32.to_be_bytes());
        assert!(matches!(read_frame(&mut Cursor::new(short)), Err(IpcError::BadLength(3))));

        let mut overlong_header = 8u32.to_be_bytes().to_vec();
        overlong_header.extend(9u32.to_be_bytes());
        assert!(matches!(read_frame(&mut Cursor::new(overlong_header)), Err(IpcError::BadLength(8))));

        let mut huge = u32::MAX.to_be_bytes().to_vec();
        huge.extend(2u32.to_be_bytes());
        assert!(matches!(read_frame(&mut Cursor::new(huge)), Err(IpcError::TooLarge { .. })));

        let no_type = encode(&json!({"id": 1}), b"");
        assert!(matches!(read_frame(&mut Cursor::new(no_type)), Err(IpcError::NoType)));

        let mut not_json = 7u32.to_be_bytes().to_vec();
        not_json.extend(3u32.to_be_bytes());
        not_json.extend(b"{x}");
        assert!(matches!(read_frame(&mut Cursor::new(not_json)), Err(IpcError::Header(_))));
    }

    #[test]
    fn oversized_body_is_refused_on_write() {
        let body = vec![0u8; MAX_BODY + 1];
        assert!(matches!(write_frame(&mut Vec::new(), &json!({"t": "X"}), &body), Err(IpcError::TooLarge { .. })));
    }

    /// A reader that hands out one byte per call, like a slow pipe.
    struct Trickle(Cursor<Vec<u8>>);

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn short_reads_are_reassembled() {
        let mut r = Trickle(Cursor::new(encode(&json!({"t": "Log", "msg": "hi"}), b"xyz")));
        let f = read_frame(&mut r).unwrap().unwrap();
        assert_eq!((f.kind(), f.body.as_slice()), ("Log", b"xyz".as_slice()));
    }

    #[test]
    fn marker_parts_join_per_map() {
        let mut a = MarkerAssembler::default();
        assert_eq!(a.push("w", true, b"{\"x\":".to_vec()), MarkerPart::Pending);
        assert_eq!(a.push("n", false, b"{}".to_vec()), MarkerPart::Complete(b"{}".to_vec()));
        assert_eq!(a.push("w", false, b"1}".to_vec()), MarkerPart::Complete(b"{\"x\":1}".to_vec()));
        assert_eq!(a.push("w", false, b"{}".to_vec()), MarkerPart::Complete(b"{}".to_vec()));
    }

    #[test]
    fn marker_batches_can_exceed_the_physical_frame_limit() {
        let mut assembler = MarkerAssembler::default();
        for index in 0..65 {
            let result = assembler.push("w", index < 64, vec![b'x'; 1 << 20]);
            if index < 64 {
                assert_eq!(result, MarkerPart::Pending);
            } else {
                assert!(matches!(result, MarkerPart::Complete(bytes) if bytes.len() == 65 * (1 << 20)));
            }
        }
    }

    #[test]
    fn oversized_marker_batch_is_discarded_until_its_end() {
        let mut assembler = MarkerAssembler::default();
        assert_eq!(assembler.push_with_limit("w", true, b"1234".to_vec(), 4), MarkerPart::Pending);
        assert_eq!(assembler.push_with_limit("w", true, b"5".to_vec(), 4), MarkerPart::TooLarge);
        assert_eq!(assembler.push_with_limit("w", true, b"suffix".to_vec(), 4), MarkerPart::Pending);
        assert_eq!(assembler.push_with_limit("w", false, b"end".to_vec(), 4), MarkerPart::Pending);
        assert_eq!(assembler.push_with_limit("w", false, b"{}".to_vec(), 4), MarkerPart::Complete(b"{}".to_vec()));
    }
}
