#![doc = include_str!("../format.md")]

use horizon_core::nbt::{self, Limits, NamedTag};
use horizon_world::compression::Compression;
use std::{borrow::Cow, io};
use xxhash_rust::xxh3::xxh3_64;

mod native;
mod tables;

pub use native::ChunkCodec;

const NATIVE_NONE: u8 = 0x40;
const NATIVE_LZ4: u8 = 0x41;
const NBT_LZ4: u8 = 0x22;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    None,
    Lz4,
}

impl Codec {
    fn frame(self, format: u8, bytes: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(1 + bytes.len());
        out.push(format);
        match self {
            Self::None => out.extend_from_slice(bytes),
            Self::Lz4 => {
                out.extend((bytes.len() as u32).to_le_bytes());
                let start = out.len();
                out.resize(
                    start + lz4_flex::block::get_maximum_output_size(bytes.len()),
                    0,
                );
                let count = lz4_flex::block::compress_into(bytes, &mut out[start..])
                    .map_err(|err| invalid(err.to_string()))?;
                out.truncate(start + count);
            }
        }
        Ok(out)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn nbt_limits() -> Limits {
    Limits {
        max_bytes: MAX_BYTES,
        max_nodes: 1 << 20,
        max_depth: 128,
    }
}

fn bounded(bytes: &[u8]) -> io::Result<&[u8]> {
    if bytes.len() > MAX_BYTES {
        return Err(invalid("chunk record exceeds the size limit"));
    }
    Ok(bytes)
}

fn inflate_lz4(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let (size, block) = bytes
        .split_first_chunk::<4>()
        .ok_or_else(|| invalid("missing LZ4 size"))?;
    let size = u32::from_le_bytes(*size) as usize;
    if size > MAX_BYTES {
        return Err(invalid("LZ4 output exceeds the size limit"));
    }
    let out = lz4_flex::decompress(block, size).map_err(|err| invalid(err.to_string()))?;
    if out.len() != size {
        return Err(invalid("LZ4 output differs from its declared size"));
    }
    Ok(out)
}

pub(crate) fn parse_nbt(bytes: &[u8]) -> io::Result<NamedTag> {
    let (tag, used) =
        nbt::read_named(bytes, nbt_limits()).map_err(|err| invalid(err.to_string()))?;
    if used != bytes.len() {
        return Err(invalid("trailing bytes after record NBT"));
    }
    Ok(tag)
}

/// Write vanilla NBT, for a proto chunk or a record from entities or POI.
pub fn encode_tag(tag: &NamedTag, codec: Codec) -> io::Result<Vec<u8>> {
    let bytes = nbt::write_named(tag, nbt_limits()).map_err(|err| invalid(err.to_string()))?;
    let format = match codec {
        Codec::None => Compression::None as u8,
        Codec::Lz4 => NBT_LZ4,
    };
    let record = codec.frame(format, &bytes)?;
    bounded(&record)?;
    Ok(record)
}

/// The NBT for `Backend::read_tag`. Native records return only their rest NBT;
/// other records return the entire tag. No registry is needed for this read.
pub fn read_tag(record: &[u8]) -> io::Result<NamedTag> {
    match record.first() {
        Some(&NATIVE_NONE | &NATIVE_LZ4) => native::rest(&native_payload(record)?),
        _ => read_nbt_record(record),
    }
}

fn read_nbt_record(record: &[u8]) -> io::Result<NamedTag> {
    let (&format, bytes) = bounded(record)?
        .split_first()
        .ok_or_else(|| invalid("empty chunk record"))?;
    match format {
        NBT_LZ4 => parse_nbt(&inflate_lz4(bytes)?),
        3 => parse_nbt(bytes),
        _ => parse_nbt(&Compression::try_from(format)?.decode(bytes, MAX_BYTES)?),
    }
}

fn native_payload(record: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    let (frame, checksum) = bounded(record)?
        .split_last_chunk::<8>()
        .ok_or_else(|| invalid("missing native record checksum"))?;
    if xxh3_64(frame) != u64::from_le_bytes(*checksum) {
        return Err(invalid("native record checksum mismatch"));
    }
    match frame.split_first() {
        Some((&NATIVE_NONE, bytes)) => Ok(Cow::Borrowed(bytes)),
        Some((&NATIVE_LZ4, bytes)) => Ok(Cow::Owned(inflate_lz4(bytes)?)),
        _ => Err(invalid("unknown native chunk format")),
    }
}

#[cfg(test)]
mod tests;
