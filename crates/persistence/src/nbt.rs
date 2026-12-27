//! Java Edition NBT, including Java's modified UTF-8 strings.

use std::io::{self, BufWriter, Cursor, Read, Write};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::{GzDecoder, ZlibDecoder};

pub const MAX_NBT_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 512;
const MAX_NODES: usize = 1_000_000;

/// Java strings retain UTF-16 code units, including unpaired surrogates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JavaString(pub Vec<u16>);

impl JavaString {
    pub fn matches(&self, text: &str) -> bool {
        self.0.iter().copied().eq(text.encode_utf16())
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }
}

impl From<&str> for JavaString {
    fn from(value: &str) -> Self {
        Self(value.encode_utf16().collect())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TagType {
    End = 0,
    Byte = 1,
    Short = 2,
    Int = 3,
    Long = 4,
    Float = 5,
    Double = 6,
    ByteArray = 7,
    String = 8,
    List = 9,
    Compound = 10,
    IntArray = 11,
    LongArray = 12,
}

impl TryFrom<u8> for TagType {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        Ok(match value {
            0 => Self::End,
            1 => Self::Byte,
            2 => Self::Short,
            3 => Self::Int,
            4 => Self::Long,
            5 => Self::Float,
            6 => Self::Double,
            7 => Self::ByteArray,
            8 => Self::String,
            9 => Self::List,
            10 => Self::Compound,
            11 => Self::IntArray,
            12 => Self::LongArray,
            _ => bail!("unknown NBT tag type {value}"),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(JavaString),
    List {
        element_type: TagType,
        values: Vec<Tag>,
    },
    Compound(Vec<(JavaString, Tag)>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Tag {
    /// Compare the stored structure and floating-point bits without encoding.
    /// Compound order and list element types are significant. This does not
    /// validate whether an in-memory tag can be serialized.
    pub fn exact_eq(&self, other: &Self) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        match (self, other) {
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Double(a), Self::Double(b)) => a.to_bits() == b.to_bits(),
            (Self::Compound(a), Self::Compound(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|((a_key, a_value), (b_key, b_value))| {
                        a_key == b_key && a_value.exact_eq(b_value)
                    })
            }
            (
                Self::List {
                    element_type: a_type,
                    values: a,
                },
                Self::List {
                    element_type: b_type,
                    values: b,
                },
            ) => {
                a_type == b_type
                    && a.len() == b.len()
                    && a.iter().zip(b).all(|(a, b)| a.exact_eq(b))
            }
            _ => self == other,
        }
    }

    /// Match `Number.longValue()` for Java dynamic numeric values.
    pub fn as_java_long(&self) -> Option<i64> {
        match self {
            Self::Byte(value) => Some(i64::from(*value)),
            Self::Short(value) => Some(i64::from(*value)),
            Self::Int(value) => Some(i64::from(*value)),
            Self::Long(value) => Some(*value),
            Self::Float(value) => Some(*value as i64),
            Self::Double(value) => Some(*value as i64),
            _ => None,
        }
    }

    /// Match `Number.intValue()` for numeric NBT tags used by Java codecs.
    pub fn as_java_int(&self) -> Option<i32> {
        match self {
            Self::Byte(value) => Some(i32::from(*value)),
            Self::Short(value) => Some(i32::from(*value)),
            Self::Int(value) => Some(*value),
            Self::Long(value) => Some(*value as i32),
            Self::Float(value) => Some(*value as i32),
            Self::Double(value) => Some(*value as i32),
            _ => None,
        }
    }

    pub fn tag_type(&self) -> TagType {
        match self {
            Self::Byte(_) => TagType::Byte,
            Self::Short(_) => TagType::Short,
            Self::Int(_) => TagType::Int,
            Self::Long(_) => TagType::Long,
            Self::Float(_) => TagType::Float,
            Self::Double(_) => TagType::Double,
            Self::ByteArray(_) => TagType::ByteArray,
            Self::String(_) => TagType::String,
            Self::List { .. } => TagType::List,
            Self::Compound(_) => TagType::Compound,
            Self::IntArray(_) => TagType::IntArray,
            Self::LongArray(_) => TagType::LongArray,
        }
    }

    /// Java's compound reader keeps the last value for duplicate names.
    pub fn get(&self, name: &str) -> Option<&Tag> {
        match self {
            Self::Compound(entries) => entries
                .iter()
                .rev()
                .find(|(key, _)| key.matches(name))
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedTag {
    pub name: JavaString,
    pub value: Tag,
}

pub fn read(bytes: &[u8]) -> Result<NamedTag> {
    ensure!(
        bytes.len() <= MAX_NBT_BYTES,
        "NBT exceeds the {MAX_NBT_BYTES}-byte limit"
    );
    let mut parser = Parser {
        bytes,
        position: 0,
        nodes: 0,
    };
    let kind = TagType::try_from(parser.byte()?)?;
    ensure!(kind != TagType::End, "NBT root cannot be an end tag");
    let name = parser.string()?;
    let value = parser.payload(kind, 0)?;
    ensure!(
        parser.position == bytes.len(),
        "trailing bytes after NBT root"
    );
    Ok(NamedTag { name, value })
}

pub fn read_gzip(reader: impl Read) -> Result<NamedTag> {
    read(&decompress_limited(GzDecoder::new(reader))?)
}

pub fn read_zlib(reader: impl Read) -> Result<NamedTag> {
    read(&decompress_limited(ZlibDecoder::new(reader))?)
}

pub fn decompress_limited(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_NBT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("cannot decompress NBT")?;
    ensure!(
        bytes.len() <= MAX_NBT_BYTES,
        "decompressed NBT exceeds the {MAX_NBT_BYTES}-byte limit"
    );
    Ok(bytes)
}

pub fn write(root: &NamedTag) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write_document(&mut bytes, root)?;
    ensure!(
        bytes.len() <= MAX_NBT_BYTES,
        "serialized NBT exceeds the {MAX_NBT_BYTES}-byte limit"
    );
    Ok(bytes)
}

/// Serialize a borrowed value as an unnamed root without cloning its tree.
pub(crate) fn write_unnamed(value: &Tag) -> Result<Vec<u8>> {
    let mut bytes = vec![value.tag_type() as u8, 0, 0];
    write_payload(&mut bytes, value, 0)?;
    ensure!(
        bytes.len() <= MAX_NBT_BYTES,
        "serialized NBT exceeds the {MAX_NBT_BYTES}-byte limit"
    );
    Ok(bytes)
}

/// Fingerprint the complete decoded document, including unknown fields, for
/// comparison with the source used by a running session.
pub fn fingerprint(root: &NamedTag) -> Result<[u8; 32]> {
    use sha2::Digest;

    let mut output = BufWriter::with_capacity(8 * 1024, FingerprintWriter::default());
    write_document(&mut output, root)?;
    output.flush()?;
    let output = output.into_inner().map_err(|error| error.into_error())?;
    ensure!(
        output.length <= MAX_NBT_BYTES,
        "serialized NBT exceeds the {MAX_NBT_BYTES}-byte limit"
    );
    Ok(output.digest.finalize().into())
}

#[derive(Default)]
struct FingerprintWriter {
    digest: sha2::Sha256,
    length: usize,
}

impl Write for FingerprintWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        use sha2::Digest;

        self.length = self
            .length
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("serialized NBT length overflow"))?;
        // Continue validating later tags after the size limit is exceeded,
        // but no digest can be returned for that oversized document.
        if self.length <= MAX_NBT_BYTES {
            self.digest.update(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_document(output: &mut impl Write, root: &NamedTag) -> Result<()> {
    output.write_all(&[root.value.tag_type() as u8])?;
    write_string(output, &root.name)?;
    write_payload(output, &root.value, 0)
}

struct Parser<'a> {
    bytes: &'a [u8],
    position: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(length)
            .context("NBT offset overflow")?;
        let value = self
            .bytes
            .get(self.position..end)
            .context("truncated NBT")?;
        self.position = end;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn short(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into()?))
    }
    fn int(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into()?))
    }
    fn long(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into()?))
    }

    fn length(&mut self, bytes_per_element: usize) -> Result<usize> {
        let length = self.int()?;
        ensure!(length >= 0, "negative NBT collection length");
        let length = length as usize;
        let required = length
            .checked_mul(bytes_per_element)
            .context("NBT collection length overflow")?;
        ensure!(
            required <= self.bytes.len() - self.position,
            "NBT collection exceeds remaining input"
        );
        Ok(length)
    }

    fn string(&mut self) -> Result<JavaString> {
        let length = u16::from_be_bytes(self.take(2)?.try_into()?) as usize;
        let bytes = self.take(length)?;
        let mut units = Vec::with_capacity(length);
        let mut i = 0;
        while i < bytes.len() {
            let first = bytes[i];
            if first & 0x80 == 0 {
                units.push(u16::from(first));
                i += 1;
            } else if first & 0xe0 == 0xc0 {
                ensure!(
                    i + 1 < bytes.len() && bytes[i + 1] & 0xc0 == 0x80,
                    "invalid modified UTF-8"
                );
                units.push((u16::from(first & 0x1f) << 6) | u16::from(bytes[i + 1] & 0x3f));
                i += 2;
            } else if first & 0xf0 == 0xe0 {
                ensure!(
                    i + 2 < bytes.len()
                        && bytes[i + 1] & 0xc0 == 0x80
                        && bytes[i + 2] & 0xc0 == 0x80,
                    "invalid modified UTF-8"
                );
                units.push(
                    (u16::from(first & 0x0f) << 12)
                        | (u16::from(bytes[i + 1] & 0x3f) << 6)
                        | u16::from(bytes[i + 2] & 0x3f),
                );
                i += 3;
            } else {
                bail!("invalid modified UTF-8");
            }
        }
        Ok(JavaString(units))
    }

    fn payload(&mut self, kind: TagType, depth: usize) -> Result<Tag> {
        ensure!(depth <= MAX_DEPTH, "NBT nesting exceeds {MAX_DEPTH}");
        self.nodes += 1;
        ensure!(self.nodes <= MAX_NODES, "NBT contains too many tags");
        Ok(match kind {
            TagType::End => bail!("end tag is not a value"),
            TagType::Byte => Tag::Byte(self.byte()? as i8),
            TagType::Short => Tag::Short(self.short()?),
            TagType::Int => Tag::Int(self.int()?),
            TagType::Long => Tag::Long(self.long()?),
            TagType::Float => Tag::Float(f32::from_bits(self.int()? as u32)),
            TagType::Double => Tag::Double(f64::from_bits(self.long()? as u64)),
            TagType::ByteArray => {
                let len = self.length(1)?;
                Tag::ByteArray(self.take(len)?.to_vec())
            }
            TagType::String => Tag::String(self.string()?),
            TagType::List => {
                let element_type = TagType::try_from(self.byte()?)?;
                let length = self.length(1)?;
                ensure!(
                    length == 0 || element_type != TagType::End,
                    "nonempty NBT list has end element type"
                );
                ensure!(
                    length <= MAX_NODES - self.nodes,
                    "NBT list contains too many tags"
                );
                let mut values = Vec::with_capacity(length);
                for _ in 0..length {
                    values.push(self.payload(element_type, depth + 1)?);
                }
                Tag::List {
                    element_type,
                    values,
                }
            }
            TagType::Compound => {
                let mut entries = Vec::new();
                loop {
                    let child = TagType::try_from(self.byte()?)?;
                    if child == TagType::End {
                        break;
                    }
                    let name = self.string()?;
                    entries.push((name, self.payload(child, depth + 1)?));
                }
                Tag::Compound(entries)
            }
            TagType::IntArray => {
                let length = self.length(4)?;
                let mut values = Vec::with_capacity(length);
                for _ in 0..length {
                    values.push(self.int()?);
                }
                Tag::IntArray(values)
            }
            TagType::LongArray => {
                let length = self.length(8)?;
                let mut values = Vec::with_capacity(length);
                for _ in 0..length {
                    values.push(self.long()?);
                }
                Tag::LongArray(values)
            }
        })
    }
}

fn write_string(output: &mut impl Write, value: &JavaString) -> Result<()> {
    let mut encoded = Vec::new();
    for &unit in &value.0 {
        if (1..=0x7f).contains(&unit) {
            encoded.push(unit as u8);
        } else if unit <= 0x7ff {
            encoded.push((0xc0 | (unit >> 6)) as u8);
            encoded.push((0x80 | (unit & 0x3f)) as u8);
        } else {
            encoded.push((0xe0 | (unit >> 12)) as u8);
            encoded.push((0x80 | ((unit >> 6) & 0x3f)) as u8);
            encoded.push((0x80 | (unit & 0x3f)) as u8);
        }
    }
    let length =
        u16::try_from(encoded.len()).context("Java NBT string exceeds 65535 encoded bytes")?;
    output.write_all(&length.to_be_bytes())?;
    output.write_all(&encoded)?;
    Ok(())
}

fn write_length(output: &mut impl Write, length: usize) -> Result<()> {
    let length = i32::try_from(length).context("NBT collection exceeds signed 32-bit length")?;
    output.write_all(&length.to_be_bytes())?;
    Ok(())
}

fn write_payload(output: &mut impl Write, value: &Tag, depth: usize) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "NBT nesting exceeds {MAX_DEPTH}");
    match value {
        Tag::Byte(value) => output.write_all(&[*value as u8])?,
        Tag::Short(value) => output.write_all(&value.to_be_bytes())?,
        Tag::Int(value) => output.write_all(&value.to_be_bytes())?,
        Tag::Long(value) => output.write_all(&value.to_be_bytes())?,
        Tag::Float(value) => output.write_all(&value.to_bits().to_be_bytes())?,
        Tag::Double(value) => output.write_all(&value.to_bits().to_be_bytes())?,
        Tag::ByteArray(values) => {
            write_length(output, values.len())?;
            output.write_all(values)?;
        }
        Tag::String(value) => write_string(output, value)?,
        Tag::List {
            element_type,
            values,
        } => {
            ensure!(
                values.is_empty() || *element_type != TagType::End,
                "nonempty NBT list has end element type"
            );
            ensure!(
                values.iter().all(|value| value.tag_type() == *element_type),
                "NBT list has mixed element types"
            );
            output.write_all(&[*element_type as u8])?;
            write_length(output, values.len())?;
            for value in values {
                write_payload(output, value, depth + 1)?;
            }
        }
        Tag::Compound(entries) => {
            for (name, value) in entries {
                output.write_all(&[value.tag_type() as u8])?;
                write_string(output, name)?;
                write_payload(output, value, depth + 1)?;
            }
            output.write_all(&[TagType::End as u8])?;
        }
        Tag::IntArray(values) => {
            write_length(output, values.len())?;
            for value in values {
                output.write_all(&value.to_be_bytes())?;
            }
        }
        Tag::LongArray(values) => {
            write_length(output, values.len())?;
            for value in values {
                output.write_all(&value.to_be_bytes())?;
            }
        }
    }
    Ok(())
}

pub fn decode_payload(compression: u8, bytes: &[u8]) -> Result<NamedTag> {
    read(&decompress_payload(compression, bytes)?)
}

pub(crate) fn decompress_payload(compression: u8, bytes: &[u8]) -> Result<Vec<u8>> {
    match compression {
        1 => decompress_limited(GzDecoder::new(Cursor::new(bytes))),
        2 => decompress_limited(ZlibDecoder::new(Cursor::new(bytes))),
        3 => {
            ensure!(
                bytes.len() <= MAX_NBT_BYTES,
                "NBT exceeds the {MAX_NBT_BYTES}-byte limit"
            );
            Ok(bytes.to_vec())
        }
        4 => {
            validate_java_lz4(bytes)?;
            let reader = lz4_java_wrc::Lz4BlockInput::new(Cursor::new(bytes));
            decompress_limited(reader)
        }
        _ => bail!("unsupported Anvil compression type {compression}"),
    }
}

// Validate block lengths before handing bytes to the decoder: a corrupt header must not
// cause a large allocation before the decompressed-stream limit is enforced.
fn validate_java_lz4(bytes: &[u8]) -> Result<()> {
    const HEADER: usize = 21;
    let mut offset = 0usize;
    let mut total = 0usize;
    loop {
        let end = offset
            .checked_add(HEADER)
            .context("LZ4 header offset overflow")?;
        let header = bytes
            .get(offset..end)
            .context("truncated LZ4 block header")?;
        ensure!(&header[..8] == b"LZ4Block", "invalid Java LZ4 block magic");
        let compressed = u32::from_le_bytes(header[9..13].try_into()?) as usize;
        let uncompressed = u32::from_le_bytes(header[13..17].try_into()?) as usize;
        if compressed == 0 && uncompressed == 0 {
            ensure!(
                header[17..21] == [0; 4] && end == bytes.len(),
                "invalid Java LZ4 end marker"
            );
            return Ok(());
        }
        ensure!(
            compressed > 0 && uncompressed > 0,
            "invalid Java LZ4 block lengths"
        );
        total = total
            .checked_add(uncompressed)
            .context("LZ4 output size overflow")?;
        ensure!(
            total <= MAX_NBT_BYTES,
            "decompressed NBT exceeds the {MAX_NBT_BYTES}-byte limit"
        );
        offset = end
            .checked_add(compressed)
            .context("LZ4 block size overflow")?;
        ensure!(offset <= bytes.len(), "truncated Java LZ4 block");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_fingerprint_matches_serialized_nbt() {
        use sha2::Digest;

        let root = NamedTag {
            name: JavaString(vec![0, 0x41, 0xd800]),
            value: Tag::Compound(vec![
                ("byte".into(), Tag::Byte(-128)),
                ("short".into(), Tag::Short(i16::MIN)),
                ("int".into(), Tag::Int(i32::MIN)),
                ("long".into(), Tag::Long(i64::MAX)),
                ("nan".into(), Tag::Float(f32::from_bits(0x7fc0_1234))),
                ("negative_zero".into(), Tag::Double(-0.0)),
                ("bytes".into(), Tag::ByteArray(vec![0x5a; 20_000])),
                (
                    "string".into(),
                    Tag::String(JavaString(vec![0, 0xd83d, 0xde00, 0xd800])),
                ),
                ("ints".into(), Tag::IntArray(vec![i32::MIN, 0, i32::MAX])),
                ("longs".into(), Tag::LongArray(vec![i64::MIN, 0, i64::MAX])),
                (
                    "empty".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ),
                (
                    "list".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("same".into(), Tag::Int(1)),
                            ("same".into(), Tag::Int(2)),
                        ])],
                    },
                ),
            ]),
        };
        let expected: [u8; 32] = sha2::Sha256::digest(write(&root).unwrap()).into();
        assert_eq!(fingerprint(&root).unwrap(), expected);

        let mut changed = root.clone();
        let Tag::Compound(fields) = &mut changed.value else {
            unreachable!()
        };
        fields[4].1 = Tag::Float(f32::from_bits(0x7fc0_4321));
        assert_ne!(fingerprint(&root).unwrap(), fingerprint(&changed).unwrap());
        changed = root.clone();
        let Tag::Compound(fields) = &mut changed.value else {
            unreachable!()
        };
        fields[5].1 = Tag::Double(0.0);
        assert_ne!(fingerprint(&root).unwrap(), fingerprint(&changed).unwrap());
    }

    #[test]
    fn streaming_fingerprint_preserves_validation_errors() {
        let mut too_deep = Tag::Int(1);
        for _ in 0..=MAX_DEPTH {
            too_deep = Tag::List {
                element_type: too_deep.tag_type(),
                values: vec![too_deep],
            };
        }
        let invalid = [
            Tag::List {
                element_type: TagType::Int,
                values: vec![Tag::String("x".into())],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![Tag::Int(1)],
            },
            Tag::String(JavaString(vec![0; 32_768])),
            too_deep,
        ];
        for value in invalid {
            let root = NamedTag {
                name: "".into(),
                value,
            };
            assert_eq!(
                write(&root).unwrap_err().to_string(),
                fingerprint(&root).unwrap_err().to_string()
            );
        }
        let mut bytes = vec![0; MAX_NBT_BYTES];
        bytes.truncate(MAX_NBT_BYTES - 7);
        let mut root = NamedTag {
            name: "".into(),
            value: Tag::ByteArray(bytes),
        };
        // Root tag, empty name and array length occupy seven bytes.
        assert!(fingerprint(&root).is_ok());
        let Tag::ByteArray(bytes) = &mut root.value else {
            unreachable!()
        };
        bytes.push(0);
        assert!(
            fingerprint(&root)
                .unwrap_err()
                .to_string()
                .contains("serialized NBT exceeds")
        );
        let oversized = std::mem::replace(&mut root.value, Tag::Int(0));
        root.value = Tag::Compound(vec![
            ("oversized".into(), oversized),
            (
                "invalid".into(),
                Tag::List {
                    element_type: TagType::Int,
                    values: vec![Tag::String("x".into())],
                },
            ),
        ]);
        assert!(
            fingerprint(&root)
                .unwrap_err()
                .to_string()
                .contains("mixed element types")
        );
    }

    #[test]
    #[ignore = "manual timing with RECRAFT_NBT_BENCHMARK_WORLD pointing to a private world copy"]
    fn benchmark_saved_chunk_fingerprints() -> Result<()> {
        use sha2::Digest;
        use std::{hint::black_box, path::PathBuf, time::Instant};

        let path = PathBuf::from(
            std::env::var_os("RECRAFT_NBT_BENCHMARK_WORLD")
                .context("set RECRAFT_NBT_BENCHMARK_WORLD to a private world copy")?,
        );
        let mut reader =
            crate::world::WorldReader::open(&path, crate::world::DimensionId::parse("overworld")?)?;
        let mut chunks = Vec::new();
        for (x, z) in [(25, 18), (22, 20), (26, 17)] {
            if let Some(chunk) = reader.read_chunk(x, z)? {
                chunks.push(chunk.document);
            }
        }
        ensure!(!chunks.is_empty(), "no benchmark chunks are present");
        for chunk in &chunks {
            let expected: [u8; 32] = sha2::Sha256::digest(write(chunk)?).into();
            ensure!(
                fingerprint(chunk)? == expected,
                "saved chunk fingerprint differs"
            );
        }
        let bytes: usize = chunks.iter().map(|chunk| write(chunk).unwrap().len()).sum();
        let mut buffered = Vec::new();
        let mut streaming = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..10 {
                for chunk in &chunks {
                    black_box(sha2::Sha256::digest(write(black_box(chunk))?));
                }
            }
            buffered.push(start.elapsed());
            let start = Instant::now();
            for _ in 0..10 {
                for chunk in &chunks {
                    black_box(fingerprint(black_box(chunk))?);
                }
            }
            streaming.push(start.elapsed());
        }
        buffered.sort_unstable();
        streaming.sort_unstable();
        eprintln!(
            "{} saved chunks, {bytes} encoded bytes, 10 passes: buffered {:?}; streaming {:?}",
            chunks.len(),
            buffered[2],
            streaming[2]
        );
        Ok(())
    }

    #[test]
    fn all_types_round_trip_including_java_utf16_and_empty_list_type() {
        let root = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("byte".into(), Tag::Byte(-5)),
                ("short".into(), Tag::Short(-1234)),
                ("int".into(), Tag::Int(-42)),
                ("long".into(), Tag::Long(i64::MIN)),
                ("float".into(), Tag::Float(0.25)),
                ("double".into(), Tag::Double(-42.5)),
                ("bytes".into(), Tag::ByteArray(vec![0, 128, 255])),
                (
                    "text".into(),
                    Tag::String(JavaString(vec![0, 0x0041, 0xd83d, 0xde00, 0xd800])),
                ),
                (
                    "list".into(),
                    Tag::List {
                        element_type: TagType::Int,
                        values: vec![Tag::Int(1), Tag::Int(2)],
                    },
                ),
                (
                    "empty".into(),
                    Tag::List {
                        element_type: TagType::String,
                        values: vec![],
                    },
                ),
                ("ints".into(), Tag::IntArray(vec![i32::MIN, 0, i32::MAX])),
                ("longs".into(), Tag::LongArray(vec![i64::MIN, 0, i64::MAX])),
            ]),
        };
        let bytes = write(&root).unwrap();
        assert_eq!(read(&bytes).unwrap(), root);
        assert!(bytes.windows(2).any(|window| window == [0xc0, 0x80]));
    }

    #[test]
    fn exact_equality_retains_float_bits_and_nbt_order() {
        let record = |nan_bits, zero| {
            Tag::Compound(vec![
                ("nan".into(), Tag::Float(f32::from_bits(nan_bits))),
                (
                    "values".into(),
                    Tag::List {
                        element_type: TagType::Double,
                        values: vec![
                            Tag::Double(zero),
                            Tag::Double(f64::from_bits(0x7ff8_0000_0000_1234)),
                        ],
                    },
                ),
                ("name".into(), Tag::String(JavaString(vec![0xd800, 0x41]))),
            ])
        };
        let original = record(0x7fc0_1234, -0.0);
        let clone = original.clone();
        assert!(original.exact_eq(&clone));
        assert!(!original.exact_eq(&record(0x7fc0_4321, -0.0)));
        assert!(!original.exact_eq(&record(0x7fc0_1234, 0.0)));
        let Tag::Compound(mut reversed) = clone else {
            unreachable!()
        };
        reversed.reverse();
        assert!(!original.exact_eq(&Tag::Compound(reversed)));
        assert!(
            !Tag::List {
                element_type: TagType::End,
                values: vec![]
            }
            .exact_eq(&Tag::List {
                element_type: TagType::Compound,
                values: vec![]
            },)
        );
        let encoded = |value: Tag| {
            write(&NamedTag {
                name: "".into(),
                value,
            })
            .unwrap()
        };
        assert_eq!(
            encoded(original.clone()),
            encoded(record(0x7fc0_1234, -0.0))
        );
        assert_ne!(encoded(original), encoded(record(0x7fc0_1234, 0.0)));
    }

    #[test]
    fn truncated_and_invalid_lengths_fail() {
        assert!(read(&[10, 0, 0, 3]).is_err());
        assert!(read(&[7, 0, 0, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(read(&[9, 0, 0, 0, 0, 0, 0, 1]).is_err());
    }

    #[test]
    fn mixed_list_cannot_be_written() {
        let root = NamedTag {
            name: "".into(),
            value: Tag::List {
                element_type: TagType::Int,
                values: vec![Tag::String("x".into())],
            },
        };
        assert!(write(&root).is_err());
    }

    #[test]
    fn corrupt_lz4_header_is_rejected_before_allocation() {
        let mut header = b"LZ4Block".to_vec();
        header.push(0x20);
        header.extend_from_slice(&u32::MAX.to_le_bytes());
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode_payload(4, &header).is_err());
    }
}
