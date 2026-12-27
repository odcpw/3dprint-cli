//! Bounded equivalent of canonical_hash's serde Value -> normalize -> sorted
//! Value -> UTF-8 String -> ASCII String pipeline. Arrays/scalars stream to SHA;
//! only unordered object fields are buffered, already canonically encoded.
//!
//! Allocation proof for pinned Rust Global/Vec: before reserve_exact, charge
//! the entire new power-of-two capacity (not merely its increment). Thus every
//! old+new moving-reallocation peak is covered, including frame-table moves.
//! Historical growth charges remain until the outer temporary scope ends; no
//! live buffer is refunded. Frames are reused by object nesting depth. Each
//! frame owns only byte and Entry vectors, all governed by reserve below.
//! Across EACH vector's geometric growth, reserved layouts sum to less than
//! twice its final capacity. This is NOT a flat 2x bound on serialized input:
//! each object frame buffers its whole encoded subtree, then copies it into its
//! parent. Frames persist for reuse, so total scratch is the sum of per-depth
//! high-water capacities (plus frame table and growth history), even after a
//! child becomes inactive. A large leaf of size S at d object levels can require
//! roughly 2*d*S reservation. Every such allocation remains charged.
//! Input storage and allocations inside an arbitrary caller Serialize/Display
//! implementation are caller-owned; this bounds encoder-owned buffers only.
//! The 128 Serialize-call nesting ceiling, INCLUDING Option/newtype wrappers,
//! is a new resource refusal versus the unbounded legacy hash. It never returns
//! different identity bytes. Native schedule depth is covered by real replay
//! data below; this is not a claim of an identical accepted domain at all depths.
//! Sorting is an in-place heapsort with no allocator or hidden sort scratch.
//! Keys sort by original UTF-8 bytes, as String::cmp in jobs::canonical_json;
//! duplicate map keys retain the LAST value, as serde_json::to_value does.
//! No geometry, caller input, source-read allowance or old hash API is changed.
use crate::planar::{self as p, WorkBudget};
use serde::{Serialize, ser};
use sha2::{Digest, Sha256};
use std::{fmt, ops::Range};

type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
struct Error(p::PlanarError);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for Error {}
impl ser::Error for Error {
    fn custom<T: fmt::Display>(_: T) -> Self {
        invalid("Input serializer rejected canonical encoding")
    }
}
impl From<p::PlanarError> for Error {
    fn from(e: p::PlanarError) -> Self {
        Self(e)
    }
}
fn invalid(message: &str) -> Error {
    Error(p::error("invalid_request", message))
}
fn overflow() -> Error {
    Error(p::error(
        "resource_budget",
        "Canonical scratch capacity overflow",
    ))
}

fn reserve<T>(v: &mut Vec<T>, additional: usize, b: &mut WorkBudget) -> Result<()> {
    let needed = v.len().checked_add(additional).ok_or_else(overflow)?;
    if needed <= v.capacity() {
        return Ok(());
    }
    let capacity = needed
        .max(8)
        .checked_next_power_of_two()
        .ok_or_else(overflow)?;
    let bytes = capacity
        .checked_mul(std::mem::size_of::<T>())
        .ok_or_else(overflow)?;
    b.charge(bytes as u64, 1)?;
    v.try_reserve_exact(capacity - v.len())
        .map_err(|_| overflow())?;
    // Global's requested Layout size determines RawVec capacity on the pinned
    // compiler/allocator. Fail closed if that audited assumption ever changes.
    if v.capacity() != capacity {
        return Err(overflow());
    }
    Ok(())
}
#[derive(Clone, Copy)]
enum Sink {
    Hash,
    Frame(usize),
}
#[derive(Clone, Copy)]
struct Entry {
    key_start: usize,
    key_end: usize,
    value_start: usize,
    value_end: usize,
}
impl Entry {
    fn key(self) -> Range<usize> {
        self.key_start..self.key_end
    }
    fn value(self) -> Range<usize> {
        self.value_start..self.value_end
    }
}
#[derive(Default)]
struct Frame {
    bytes: Vec<u8>,
    entries: Vec<Entry>,
}
struct State<'b> {
    budget: &'b mut WorkBudget,
    hash: Sha256,
    frames: Vec<Frame>,
    active: usize,
}
struct Output<'a> {
    budget: &'a mut WorkBudget,
    hash: &'a mut Sha256,
    bytes: Option<&'a mut Vec<u8>>,
}
impl Output<'_> {
    fn write(&mut self, value: &[u8]) -> Result<()> {
        self.budget.charge(0, value.len() as u64 / 64 + 1)?;
        if let Some(target) = &mut self.bytes {
            reserve(target, value.len(), self.budget)?;
            target.extend_from_slice(value);
        } else {
            self.hash.update(value);
        }
        Ok(())
    }
    fn quoted(&mut self, text: &str) -> Result<()> {
        self.write(b"\"")?;
        self.string_content(text)?;
        self.write(b"\"")
    }
    fn string_content(&mut self, text: &str) -> Result<()> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        fn unit(n: u16, out: &mut [u8]) {
            out[0] = b'\\';
            out[1] = b'u';
            for (i, shift) in [12, 8, 4, 0].into_iter().enumerate() {
                out[i + 2] = HEX[((n >> shift) & 15) as usize];
            }
        }
        self.budget.charge(0, text.len() as u64)?;
        let mut start = 0;
        let mut next_check = 4096;
        for (index, c) in text.char_indices() {
            if index >= next_check {
                self.budget.checkpoint()?;
                next_check = index.saturating_add(4096);
            }
            if c.is_ascii() && c >= ' ' && c != '"' && c != '\\' {
                continue;
            }
            if start != index {
                self.write(&text.as_bytes()[start..index])?;
            }
            let mut escape = [0u8; 12];
            let len = match c {
                '"' => {
                    escape[..2].copy_from_slice(b"\\\"");
                    2
                }
                '\\' => {
                    escape[..2].copy_from_slice(b"\\\\");
                    2
                }
                '\u{8}' => {
                    escape[..2].copy_from_slice(b"\\b");
                    2
                }
                '\t' => {
                    escape[..2].copy_from_slice(b"\\t");
                    2
                }
                '\n' => {
                    escape[..2].copy_from_slice(b"\\n");
                    2
                }
                '\u{c}' => {
                    escape[..2].copy_from_slice(b"\\f");
                    2
                }
                '\r' => {
                    escape[..2].copy_from_slice(b"\\r");
                    2
                }
                c if c as u32 <= 0xffff => {
                    unit(c as u16, &mut escape);
                    6
                }
                c => {
                    let n = c as u32 - 0x10000;
                    unit(0xd800 + (n >> 10) as u16, &mut escape[..6]);
                    unit(0xdc00 + (n & 0x3ff) as u16, &mut escape[6..]);
                    12
                }
            };
            self.write(&escape[..len])?;
            start = index + c.len_utf8();
        }
        if start < text.len() {
            self.write(&text.as_bytes()[start..])?;
        }
        Ok(())
    }
}
impl State<'_> {
    fn output(&mut self, sink: Sink) -> Output<'_> {
        Output {
            budget: self.budget,
            hash: &mut self.hash,
            bytes: match sink {
                Sink::Hash => None,
                Sink::Frame(i) => Some(&mut self.frames[i].bytes),
            },
        }
    }
    fn frame(&mut self) -> Result<usize> {
        let i = self.active;
        if i == self.frames.len() {
            reserve(&mut self.frames, 1, self.budget)?;
            self.frames.push(Frame::default());
        }
        self.frames[i].bytes.clear();
        self.frames[i].entries.clear();
        self.active += 1;
        Ok(i)
    }
    fn finish_map(&mut self, i: usize, sink: Sink) -> Result<()> {
        let frame = &mut self.frames[i];
        heap_sort(&mut frame.entries, &frame.bytes, self.budget)?;
        // Active destination is always an ancestor frame, never this buffer.
        let (parents, child) = self.frames.split_at_mut(i);
        let frame = &child[0];
        let mut out = Output {
            budget: self.budget,
            hash: &mut self.hash,
            bytes: match sink {
                Sink::Hash => None,
                Sink::Frame(j) => Some(&mut parents[j].bytes),
            },
        };
        out.write(b"{")?;
        let mut first = true;
        for (index, entry) in frame.entries.iter().copied().enumerate() {
            if let Some(next) = frame.entries.get(index + 1) {
                out.budget.charge(
                    0,
                    (entry.key_end - entry.key_start).min(next.key_end - next.key_start) as u64 + 1,
                )?;
                if frame.bytes[entry.key()] == frame.bytes[next.key()] {
                    continue; // sorted by key then insertion location: last value wins
                }
            }
            if !first {
                out.write(b",")?;
            }
            first = false;
            let key = std::str::from_utf8(&frame.bytes[entry.key()])
                .map_err(|_| invalid("Invalid UTF-8 key"))?;
            out.quoted(key)?;
            out.write(b":")?;
            out.write(&frame.bytes[entry.value()])?;
        }
        out.write(b"}")?;
        self.active -= 1;
        Ok(())
    }
}
fn heap_sort(entries: &mut [Entry], bytes: &[u8], budget: &mut WorkBudget) -> Result<()> {
    fn less(a: Entry, z: Entry, data: &[u8], b: &mut WorkBudget) -> Result<bool> {
        b.charge(
            0,
            (a.key_end - a.key_start).min(z.key_end - z.key_start) as u64 + 1,
        )?;
        Ok(data[a.key()]
            .cmp(&data[z.key()])
            .then(a.value_start.cmp(&z.value_start))
            .is_lt())
    }
    fn down(v: &mut [Entry], mut root: usize, data: &[u8], b: &mut WorkBudget) -> Result<()> {
        while root < v.len() / 2 {
            let mut child = root * 2 + 1;
            if child + 1 < v.len() && less(v[child], v[child + 1], data, b)? {
                child += 1;
            }
            if !less(v[root], v[child], data, b)? {
                break;
            }
            v.swap(root, child);
            root = child;
        }
        Ok(())
    }
    for root in (0..entries.len() / 2).rev() {
        down(entries, root, bytes, budget)?;
    }
    for end in (1..entries.len()).rev() {
        entries.swap(0, end);
        down(&mut entries[..end], 0, bytes, budget)?;
    }
    Ok(())
}

struct Encoder<'a, 'b> {
    state: &'a mut State<'b>,
    sink: Sink,
    depth: u16,
    key: bool,
}
impl Encoder<'_, '_> {
    fn checked(&mut self) -> Result<()> {
        self.state.budget.charge(0, 1)?;
        // New bounded-call-depth refusal, including transparent wrappers; the
        // legacy Value-building hash imposed no corresponding serializer limit.
        if self.depth > 128 {
            return Err(Error(p::error(
                "resource_budget",
                "Canonical nesting exceeds 128",
            )));
        }
        Ok(())
    }
    fn write(mut self, data: &[u8]) -> Result<()> {
        self.checked()?;
        self.state.output(self.sink).write(data)
    }
    fn number<T: Serialize>(mut self, n: T) -> Result<()> {
        self.checked()?;
        // serde_json's pinned numeric formatter, without heap strings. 128-bit
        // integer keys need at most 40 bytes; all f64 spellings fit 32 bytes.
        struct Buffer {
            bytes: [u8; 64],
            len: usize,
        }
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let end = self
                    .len
                    .checked_add(bytes.len())
                    .filter(|n| *n <= 64)
                    .ok_or_else(|| std::io::Error::other("number formatting bound"))?;
                self.bytes[self.len..end].copy_from_slice(bytes);
                self.len = end;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut buffer = Buffer {
            bytes: [0; 64],
            len: 0,
        };
        serde_json::to_writer(&mut buffer, &n)
            .map_err(|_| invalid("Unsupported canonical number"))?;
        self.state
            .output(self.sink)
            .write(&buffer.bytes[..buffer.len])
    }
    fn reject_key(&self) -> Result<()> {
        if self.key {
            Err(invalid("Map key must serialize as a JSON string key"))
        } else {
            Ok(())
        }
    }
}
struct Sequence<'a, 'b> {
    encoder: Encoder<'a, 'b>,
    first: bool,
    variant: bool,
}
impl Sequence<'_, '_> {
    fn element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        if !self.first {
            self.encoder.state.output(self.encoder.sink).write(b",")?;
        }
        self.first = false;
        value.serialize(Encoder {
            state: self.encoder.state,
            sink: self.encoder.sink,
            depth: self.encoder.depth + 1,
            key: false,
        })
    }
    fn finish(self) -> Result<()> {
        self.encoder
            .state
            .output(self.encoder.sink)
            .write(if self.variant { b"]}" } else { b"]" })
    }
}
struct Object<'a, 'b> {
    encoder: Encoder<'a, 'b>,
    frame: usize,
    pending: Option<Range<usize>>,
    variant: bool,
}
impl Object<'_, '_> {
    fn key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<()> {
        let start = self.encoder.state.frames[self.frame].bytes.len();
        key.serialize(Encoder {
            state: self.encoder.state,
            sink: Sink::Frame(self.frame),
            depth: self.encoder.depth + 1,
            key: true,
        })?;
        self.pending = Some(start..self.encoder.state.frames[self.frame].bytes.len());
        Ok(())
    }
    fn value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        let key = self
            .pending
            .take()
            .ok_or_else(|| invalid("Map value has no key"))?;
        let start = self.encoder.state.frames[self.frame].bytes.len();
        value.serialize(Encoder {
            state: self.encoder.state,
            sink: Sink::Frame(self.frame),
            depth: self.encoder.depth + 1,
            key: false,
        })?;
        let frame = &mut self.encoder.state.frames[self.frame];
        reserve(&mut frame.entries, 1, self.encoder.state.budget)?;
        frame.entries.push(Entry {
            key_start: key.start,
            key_end: key.end,
            value_start: start,
            value_end: frame.bytes.len(),
        });
        Ok(())
    }
    fn field<T: ?Sized + Serialize>(&mut self, key: &str, value: &T) -> Result<()> {
        self.key(key)?;
        self.value(value)
    }
    fn finish(self) -> Result<()> {
        self.encoder
            .state
            .finish_map(self.frame, self.encoder.sink)?;
        if self.variant {
            self.encoder.state.output(self.encoder.sink).write(b"}")?;
        }
        Ok(())
    }
}

impl<'a, 'b> ser::Serializer for Encoder<'a, 'b> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Sequence<'a, 'b>;
    type SerializeTuple = Sequence<'a, 'b>;
    type SerializeTupleStruct = Sequence<'a, 'b>;
    type SerializeTupleVariant = Sequence<'a, 'b>;
    type SerializeMap = Object<'a, 'b>;
    type SerializeStruct = Object<'a, 'b>;
    type SerializeStructVariant = Object<'a, 'b>;
    fn serialize_bool(self, v: bool) -> Result<()> {
        self.write(if v { b"true" } else { b"false" })
    }
    fn serialize_i8(self, v: i8) -> Result<()> {
        self.serialize_i64(v.into())
    }
    fn serialize_i16(self, v: i16) -> Result<()> {
        self.serialize_i64(v.into())
    }
    fn serialize_i32(self, v: i32) -> Result<()> {
        self.serialize_i64(v.into())
    }
    fn serialize_i64(self, v: i64) -> Result<()> {
        self.number(v)
    }
    fn serialize_u8(self, v: u8) -> Result<()> {
        self.serialize_u64(v.into())
    }
    fn serialize_u16(self, v: u16) -> Result<()> {
        self.serialize_u64(v.into())
    }
    fn serialize_u32(self, v: u32) -> Result<()> {
        self.serialize_u64(v.into())
    }
    fn serialize_u64(self, v: u64) -> Result<()> {
        self.number(v)
    }
    fn serialize_i128(self, v: i128) -> Result<()> {
        if self.key {
            self.number(v)
        } else if let Ok(n) = u64::try_from(v) {
            self.number(n)
        } else if let Ok(n) = i64::try_from(v) {
            self.number(n)
        } else {
            Err(invalid("Integer exceeds JSON Value range"))
        }
    }
    fn serialize_u128(self, v: u128) -> Result<()> {
        if self.key {
            self.number(v)
        } else {
            self.number(u64::try_from(v).map_err(|_| invalid("Integer exceeds JSON Value range"))?)
        }
    }
    fn serialize_f32(self, v: f32) -> Result<()> {
        if self.key {
            if v.is_finite() {
                self.number(v)
            } else {
                Err(invalid("Float map key must be finite"))
            }
        } else {
            self.serialize_f64(v as f64)
        }
    }
    fn serialize_f64(self, v: f64) -> Result<()> {
        if self.key {
            return if v.is_finite() {
                self.number(v)
            } else {
                Err(invalid("Float map key must be finite"))
            };
        }
        if !v.is_finite() {
            self.write(b"null")
        } else if v.fract() == 0. && v.abs() <= 9_007_199_254_740_992. {
            self.number(v as i64)
        } else {
            self.number(v)
        }
    }
    fn serialize_char(self, v: char) -> Result<()> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_str(mut self, v: &str) -> Result<()> {
        self.checked()?;
        if self.key {
            self.state.output(self.sink).write(v.as_bytes())
        } else {
            self.state.output(self.sink).quoted(v)
        }
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<()> {
        let mut seq = self.serialize_seq(Some(v.len()))?;
        for n in v {
            seq.element(n)?;
        }
        seq.finish()
    }
    fn serialize_none(self) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_some<T: ?Sized + Serialize>(mut self, v: &T) -> Result<()> {
        self.reject_key()?;
        self.checked()?;
        v.serialize(Encoder {
            depth: self.depth + 1,
            ..self
        })
    }
    fn serialize_unit(self) -> Result<()> {
        self.reject_key()?;
        self.write(b"null")
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, name: &'static str) -> Result<()> {
        self.serialize_str(name)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        mut self,
        _: &'static str,
        v: &T,
    ) -> Result<()> {
        self.checked()?;
        v.serialize(Encoder {
            depth: self.depth + 1,
            ..self
        })
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        mut self,
        _: &'static str,
        _: u32,
        name: &'static str,
        v: &T,
    ) -> Result<()> {
        self.reject_key()?;
        self.checked()?;
        self.state.output(self.sink).write(b"{")?;
        self.state.output(self.sink).quoted(name)?;
        self.state.output(self.sink).write(b":")?;
        v.serialize(Encoder {
            state: self.state,
            sink: self.sink,
            depth: self.depth + 1,
            key: false,
        })?;
        self.state.output(self.sink).write(b"}")
    }
    fn serialize_seq(mut self, _: Option<usize>) -> Result<Self::SerializeSeq> {
        self.reject_key()?;
        self.checked()?;
        self.state.output(self.sink).write(b"[")?;
        Ok(Sequence {
            encoder: self,
            first: true,
            variant: false,
        })
    }
    fn serialize_tuple(self, n: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(n))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        n: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(n))
    }
    fn serialize_tuple_variant(
        mut self,
        _: &'static str,
        _: u32,
        name: &'static str,
        n: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        self.reject_key()?;
        self.checked()?;
        self.state.output(self.sink).write(b"{")?;
        self.state.output(self.sink).quoted(name)?;
        self.state.output(self.sink).write(b":")?;
        let mut seq = self.serialize_seq(Some(n))?;
        seq.variant = true;
        Ok(seq)
    }
    fn serialize_map(mut self, _: Option<usize>) -> Result<Self::SerializeMap> {
        self.reject_key()?;
        self.checked()?;
        let frame = self.state.frame()?;
        Ok(Object {
            encoder: self,
            frame,
            pending: None,
            variant: false,
        })
    }
    fn serialize_struct(self, _: &'static str, n: usize) -> Result<Self::SerializeStruct> {
        self.serialize_map(Some(n))
    }
    fn serialize_struct_variant(
        mut self,
        _: &'static str,
        _: u32,
        name: &'static str,
        n: usize,
    ) -> Result<Self::SerializeStructVariant> {
        self.reject_key()?;
        self.checked()?;
        self.state.output(self.sink).write(b"{")?;
        self.state.output(self.sink).quoted(name)?;
        self.state.output(self.sink).write(b":")?;
        let mut obj = self.serialize_map(Some(n))?;
        obj.variant = true;
        Ok(obj)
    }
    fn collect_str<T: ?Sized + fmt::Display>(mut self, v: &T) -> Result<()> {
        self.checked()?;
        struct Writer<'a> {
            out: Output<'a>,
            key: bool,
            error: Option<Error>,
        }
        impl fmt::Write for Writer<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                let result = if self.key {
                    self.out.write(s.as_bytes())
                } else {
                    self.out.string_content(s)
                };
                result.map_err(|e| {
                    self.error = Some(e);
                    fmt::Error
                })
            }
        }
        let mut writer = Writer {
            out: self.state.output(self.sink),
            key: self.key,
            error: None,
        };
        if !self.key {
            writer.out.write(b"\"")?;
        }
        if fmt::write(&mut writer, format_args!("{v}")).is_err() {
            return Err(writer
                .error
                .unwrap_or_else(|| invalid("Display serialization failed")));
        }
        if !self.key {
            writer.out.write(b"\"")?;
        }
        Ok(())
    }
}
macro_rules! sequence {
    ($trait:ident, $method:ident) => {
        impl ser::$trait for Sequence<'_, '_> {
            type Ok = ();
            type Error = Error;
            fn $method<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<()> {
                self.element(v)
            }
            fn end(self) -> Result<()> {
                self.finish()
            }
        }
    };
}
sequence!(SerializeSeq, serialize_element);
sequence!(SerializeTuple, serialize_element);
sequence!(SerializeTupleStruct, serialize_field);
sequence!(SerializeTupleVariant, serialize_field);
impl ser::SerializeMap for Object<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<()> {
        self.key(k)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<()> {
        self.value(v)
    }
    fn end(self) -> Result<()> {
        self.finish()
    }
}
macro_rules! structure {
    ($trait:ident) => {
        impl ser::$trait for Object<'_, '_> {
            type Ok = ();
            type Error = Error;
            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                k: &'static str,
                v: &T,
            ) -> Result<()> {
                self.field(k, v)
            }
            fn end(self) -> Result<()> {
                self.finish()
            }
        }
    };
}
structure!(SerializeStruct);
structure!(SerializeStructVariant);

pub(crate) fn canonical_hash_bounded<T: ?Sized + Serialize>(
    value: &T,
    budget: &mut WorkBudget,
) -> p::Result<String> {
    budget.temporary(|budget| {
        let mut state = State {
            budget,
            hash: Sha256::new(),
            frames: Vec::new(),
            active: 0,
        };
        let encoded = value.serialize(Encoder {
            state: &mut state,
            sink: Sink::Hash,
            depth: 0,
            key: false,
        });
        // Preserve cancellation/deadline precedence even when a caller returns
        // a serialization error immediately after signalling cancellation.
        state.budget.checkpoint()?;
        encoded.map_err(|e| e.0)?;
        state.budget.charge(64, 1)?;
        let bytes = state.hash.finalize();
        let mut result = String::with_capacity(64);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in bytes {
            result.push(HEX[(byte >> 4) as usize] as char);
            result.push(HEX[(byte & 15) as usize] as char);
        }
        Ok((result, 64))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evidence, manufacturing as m};
    use serde::ser::{SerializeMap, SerializeSeq};
    use serde_json::json;
    fn budget(bytes: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &m::ResourceBudget {
                memory_bytes: bytes,
                max_input_bytes: 1024 * 1024,
                wall_time_seconds: 60,
                max_candidates: 1,
            },
            200_000_000,
        )
        .unwrap()
    }
    fn same<T: Serialize>(value: &T) {
        let old = m::canonical_hash(value).unwrap();
        let mut b = budget(16 * 1024 * 1024);
        let new = canonical_hash_bounded(value, &mut b).unwrap();
        assert_eq!(new, old);
        assert_eq!(new.capacity(), 64);
    }
    #[derive(Serialize)]
    enum Choice {
        Unit,
        New(f64),
        Pair(i32, String),
        Fields { z: f32, a: Option<Vec<u8>> },
    }
    #[derive(Serialize)]
    struct Typed {
        z: Vec<Choice>,
        a: m::PlanRequest,
        bytes: ByteSlice,
        text: Displayed,
    }
    struct ByteSlice;
    impl Serialize for ByteSlice {
        fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            s.serialize_bytes(&[0, 1, 127, 128, 255])
        }
    }
    struct Displayed;
    impl fmt::Display for Displayed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Grüezi ")?;
            f.write_str("🖨️\n\\\"\u{1}")
        }
    }
    impl Serialize for Displayed {
        fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            s.collect_str(self)
        }
    }
    struct Pairs<K, V>(Vec<(K, V)>);
    impl<K: Serialize, V: Serialize> Serialize for Pairs<K, V> {
        fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            let mut map = s.serialize_map(None)?;
            for (k, v) in &self.0 {
                map.serialize_entry(k, v)?;
            }
            map.end()
        }
    }
    #[test]
    fn canonical_stream_preserves_typed_request_variants_bytes_and_unicode() {
        let request = serde_json::from_slice(include_bytes!("example/request.json")).unwrap();
        same(&Typed {
            a: request,
            z: vec![
                Choice::Unit,
                Choice::New(-0.),
                Choice::Pair(-1, "中文/\u{7f}\u{2028}".into()),
                Choice::Fields {
                    z: 0.1,
                    a: Some(vec![0, 255]),
                },
            ],
            bytes: ByteSlice,
            text: Displayed,
        });
        let all_controls = (0..=0x7f)
            .map(|n| char::from_u32(n).unwrap())
            .collect::<String>();
        same(&json!({"🖨":all_controls,"ä":"é","\u{e000}":1,"𐀀":2}));
        // Independent explicit canonical bytes, including UTF-16 surrogate pairs
        // and integer/signed-zero normalization. No regenerated golden file.
        let value = json!({"z":-0.0,"ä":"🖨️\n"});
        assert_eq!(
            canonical_hash_bounded(&value, &mut budget(4096)).unwrap(),
            evidence::digest_bytes(br#"{"z":0,"\u00e4":"\ud83d\udda8\ufe0f\n"}"#)
        );
    }
    #[test]
    fn canonical_stream_preserves_numeric_boundaries_and_float_bits() {
        for v in [
            -0.,
            0.,
            1.,
            -1.,
            9_007_199_254_740_992.,
            -9_007_199_254_740_992.,
            9_007_199_254_740_994.,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1.4137166941154067,
        ] {
            same(&v);
        }
        same(&(
            i64::MIN,
            i64::MAX,
            u64::MAX,
            0.1f32,
            f32::from_bits(1),
            f32::MAX,
        ));
        let mut bits = 0x5891_7320_7156_8234u64;
        for _ in 0..2048 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            same(&f64::from_bits(bits));
            same(&f32::from_bits(bits as u32));
        }
        for n in [
            i128::MIN,
            i64::MIN as i128 - 1,
            u64::MAX as i128 + 1,
            i128::MAX,
        ] {
            assert!(m::canonical_hash(&n).is_err());
            assert_eq!(
                canonical_hash_bounded(&n, &mut budget(4096))
                    .unwrap_err()
                    .code,
                "invalid_request"
            );
        }
        assert!(m::canonical_hash(&u128::MAX).is_err());
        assert!(canonical_hash_bounded(&u128::MAX, &mut budget(4096)).is_err());
    }
    #[test]
    fn canonical_stream_map_sort_duplicate_and_key_serialization_match_value() {
        same(&Pairs(vec![
            ("z", vec![1]),
            ("a", vec![2]),
            ("z", vec![3]),
            ("", vec![]),
        ]));
        same(&Pairs(vec![(2i128, false), (-1, true), (i128::MAX, false)]));
        same(&Pairs(vec![(u128::MAX, false), (0, true)]));
        same(&Pairs(vec![(0.1f32, 1), (-0., 2), (f32::from_bits(1), 3)]));
        same(&Pairs(vec![(0.1f64, 1), (-0., 2), (f64::MIN_POSITIVE, 3)]));
        same(&Pairs(vec![(true, 1), (false, 2)]));
        same(&Pairs(vec![('🖨', 1), ('ä', 2), ('a', 3)]));
        same(&Pairs(vec![(Choice::Unit, 1)]));
        #[derive(Serialize)]
        struct Key(i128);
        same(&Pairs(vec![(Key(i128::MAX), 1), (Key(-5), 2)]));
        #[derive(Serialize)]
        struct Tuple(u64, f32);
        #[derive(Serialize)]
        struct Unit;
        same(&(Tuple(u64::MAX, 0.1), Unit, Option::<u8>::None));
        same(&Pairs(vec![(Displayed, 1)]));
        let mut pairs = (0..257)
            .rev()
            .map(|i| (format!("key-{i:03}"), i))
            .collect::<Vec<_>>();
        same(&Pairs(pairs.clone()));
        pairs.rotate_left(111);
        same(&Pairs(pairs));
        let nan_keys = Pairs(vec![(f64::NAN, 1)]);
        let some_keys = Pairs(vec![(Some("a"), 1)]);
        let sequence_keys = Pairs(vec![(vec![1], 1)]);
        assert!(m::canonical_hash(&nan_keys).is_err());
        assert!(m::canonical_hash(&some_keys).is_err());
        assert!(m::canonical_hash(&sequence_keys).is_err());
        assert_eq!(
            canonical_hash_bounded(&nan_keys, &mut budget(4096))
                .unwrap_err()
                .code,
            "invalid_request"
        );
        assert_eq!(
            canonical_hash_bounded(&some_keys, &mut budget(4096))
                .unwrap_err()
                .code,
            "invalid_request"
        );
        assert_eq!(
            canonical_hash_bounded(&sequence_keys, &mut budget(4096))
                .unwrap_err()
                .code,
            "invalid_request"
        );
    }
    #[test]
    fn canonical_stream_retained_full50_schedule_and_events_match_legacy() {
        // Exact full output of the real FS07 overhang generation in wave73:
        // /tmp/fs07-schedule-f9b4ca94-422b-4c4b-bfda-be2d324b6db0/
        // actual-native-schedule.json. Generation completed; subsequent lowering
        // replay failed the old hash reservation. This is retained SOFTWARE
        // evidence, not a successful full route or a physical print. The fixture
        // is not repaired/rehashed/reformatted, and needs no surviving /tmp path.
        let bytes =
            include_bytes!("../../tests/fixtures/fslicer_canonical/full50-native-schedule.json");
        assert_eq!(
            evidence::digest_bytes(bytes),
            "21bcda484d615b3f592c7b4edd3413c1a6a92fce950b71b8e8e7c284452e16b0"
        );
        let actual: crate::native_schedule::NativeSchedule = serde_json::from_slice(bytes).unwrap();
        assert_eq!(actual.schedule.events.len(), 50);
        assert_eq!(actual.events.len(), 553);
        assert_eq!(actual.layers.len(), 50);
        let crate::deposition::ScheduleSource::Native { intent } = &actual.schedule.source else {
            panic!("Retained full50 artifact is not native generation");
        };
        let resources = intent.manufacturing.resources();
        assert_eq!(resources.memory_bytes, 64 * 1024 * 1024);
        // Compare current typed serialization through BOTH real algorithms.
        // Do not pretend an archived implementation SHA qualifies current replay.
        let expected_schedule = m::canonical_hash(&actual).unwrap();
        let expected_events = m::canonical_hash(&actual.events).unwrap();
        let mut b = WorkBudget::new(resources).unwrap();
        // Preserve at least the already-live reservation observed at the failed
        // wave73 stage (37463028 bytes remained); this is a fixed quota test,
        // not a new measurement of source allocations or a budget increase.
        b.charge(resources.memory_bytes - 37_463_028, 0).unwrap();
        assert_eq!(
            canonical_hash_bounded(&actual, &mut b).unwrap(),
            expected_schedule
        );
        assert_eq!(
            canonical_hash_bounded(&actual.events, &mut b).unwrap(),
            expected_events
        );
    }
    #[derive(Serialize)]
    struct Row {
        z: f64,
        a: [f64; 3],
        id: usize,
        role: &'static str,
    }
    #[test]
    fn canonical_stream_large_array_reuses_frames_and_large_object_avoids_value_trees() {
        let rows = (0..20_000)
            .map(|id| Row {
                id,
                z: id as f64 * 0.16,
                a: [1., -0., 0.1],
                role: "Inner wall",
            })
            .collect::<Vec<_>>();
        let expected = m::canonical_hash(&rows).unwrap();
        // A direct array needs one small reusable map frame, irrespective of
        // row count. Input rows pre-exist and are not hash-owned allocations.
        let mut small = budget(16 * 1024);
        assert_eq!(canonical_hash_bounded(&rows, &mut small).unwrap(), expected);
        #[derive(Serialize)]
        struct Plan<'a> {
            z: u32,
            paths: &'a [Row],
            a: bool,
        }
        let plan = Plan {
            z: 1,
            paths: &rows,
            a: true,
        };
        let expected = m::canonical_hash(&plan).unwrap();
        let mut bounded = budget(8 * 1024 * 1024);
        assert_eq!(
            canonical_hash_bounded(&plan, &mut bounded).unwrap(),
            expected
        );
    }
    #[test]
    fn canonical_stream_budget_cancellation_errors_restore_scratch_not_work() {
        let value = json!({"a":vec!["large ordinary value"; 100],"z":1});
        let mut b = budget(1024);
        b.cancel();
        assert_eq!(
            canonical_hash_bounded(&value, &mut b).unwrap_err().code,
            "cancelled"
        );
        struct Cancel(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Serialize for Cancel {
            fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                let mut seq = s.serialize_seq(Some(2))?;
                seq.serialize_element(&json!({"key":"first"}))?;
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                seq.serialize_element(&"second")?;
                seq.end()
            }
        }
        let mut b = budget(4096);
        let signal = b.cancellation_handle();
        assert_eq!(
            canonical_hash_bounded(&Cancel(signal.clone()), &mut b)
                .unwrap_err()
                .code,
            "cancelled"
        );
        signal.store(false, std::sync::atomic::Ordering::Relaxed);
        struct Nested(u16);
        impl Serialize for Nested {
            fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                if self.0 == 0 {
                    s.serialize_unit()
                } else {
                    s.serialize_newtype_struct("Nested", &Nested(self.0 - 1))
                }
            }
        }
        assert_eq!(
            canonical_hash_bounded(&Nested(512), &mut b)
                .unwrap_err()
                .code,
            "resource_budget"
        );
        struct Bad;
        impl Serialize for Bad {
            fn serialize<S: ser::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
                Err(ser::Error::custom("actual serializer failure"))
            }
        }
        assert_eq!(
            canonical_hash_bounded(&Bad, &mut b).unwrap_err().code,
            "invalid_request"
        );
    }
}
