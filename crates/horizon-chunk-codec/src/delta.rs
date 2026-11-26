use crate::{ChunkCodec, Codec, NATIVE_LZ4, NATIVE_NONE, NATIVE_ZSTD, native, read_tag};
use horizon_client_lib::{
    chunk::{Chunk, Section},
    save::{BackendChunk, BackendContext},
};
use horizon_world::worldgen::blending::BlendingData;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Weak},
};

const MAX_DELTA_SECTIONS: u32 = 8;
const MAX_DELTA_PERCENT: u64 = 60;
pub(crate) const MAX_TRACKED_POSITIONS: usize = 16_384;

pub enum SaveRecord {
    /// Replace the base. Delete the old delta atomically with this write, or only after it is durable.
    Full(Vec<u8>),
    /// Replace the delta without touching the base.
    Delta(Vec<u8>),
}

#[must_use]
pub struct PreparedSave {
    pub record: SaveRecord,
    position: (i32, i32),
    ticket: u64,
    issuer: Arc<()>,
}

struct Baseline {
    stamp: u64,
    base_bytes: usize,
    lit: bool,
    sections: Vec<Weak<Section>>,
    mask: Vec<u8>,
    pending: Option<u64>,
}

/// A decoded record whose baseline can be installed after parallel decoding.
#[must_use]
pub struct DurableLoad {
    chunk: BackendChunk,
    baseline: Option<Baseline>,
}

impl DurableLoad {
    /// Decode a pair known to be durable. Serialize the pair read, decode and any
    /// subsequent installation with writes to the position.
    pub fn decode(codec: &ChunkCodec<'_>, base: &[u8], delta: Option<&[u8]>) -> io::Result<Self> {
        if !matches!(
            base.first(),
            Some(&NATIVE_NONE | &NATIVE_LZ4 | &NATIVE_ZSTD)
        ) {
            return Ok(Self {
                chunk: BackendChunk::Tag(read_tag(base)?),
                baseline: None,
            });
        }
        let (chunk, stamp, mask) = codec.decode_native(base, delta)?;
        let baseline = Baseline::new(&chunk, stamp, base.len(), mask);
        Ok(Self {
            chunk: BackendChunk::Chunk(chunk),
            baseline: Some(baseline),
        })
    }

    pub fn into_chunk(self) -> BackendChunk {
        self.chunk
    }
}

impl Baseline {
    fn new(chunk: &Chunk, stamp: u64, base_bytes: usize, mask: Vec<u8>) -> Self {
        Self {
            stamp,
            base_bytes,
            lit: chunk.lit,
            sections: chunk.sections.iter().map(Arc::downgrade).collect(),
            mask,
            pending: None,
        }
    }

    fn changed(&self, chunk: &Chunk) -> Vec<u8> {
        let mut mask = self.mask.clone();
        for (index, (previous, current)) in self.sections.iter().zip(&chunk.sections).enumerate() {
            if previous.as_ptr() != Arc::as_ptr(current) {
                mask[index / 8] |= 1 << (index % 8);
            }
        }
        mask
    }
}

/// Tracks saves for one dimension and set of ID tables. See the storage ordering in the format docs.
pub struct DeltaCodec<'a> {
    codec: ChunkCodec<'a>,
    entries: HashMap<(i32, i32), Baseline>,
    ticket: u64,
    issuer: Arc<()>,
    evicted_pending: bool,
}

impl<'a> DeltaCodec<'a> {
    pub fn new(context: BackendContext<'a>, codec: Codec) -> io::Result<Self> {
        Ok(Self {
            codec: ChunkCodec::new(context, codec)?,
            entries: HashMap::new(),
            ticket: 0,
            issuer: Arc::new(()),
            evicted_pending: false,
        })
    }

    /// Prepare one write. Apply writes in preparation order for each position. Until confirmed,
    /// a prepared write cannot be used to make another delta. Forget the position on failure.
    pub fn encode(
        &mut self,
        chunk: &Chunk,
        blending: Option<&BlendingData>,
    ) -> io::Result<PreparedSave> {
        let position = (chunk.x, chunk.z);
        let old = self.entries.remove(&position);
        let (record, mut next) = self.prepare(chunk, blending, old.as_ref())?;
        self.ticket += 1;
        next.pending = Some(self.ticket);
        self.track(position, next);
        Ok(PreparedSave {
            record,
            position,
            ticket: self.ticket,
            issuer: Arc::clone(&self.issuer),
        })
    }

    fn track(&mut self, position: (i32, i32), next: Baseline) {
        if self.entries.len() == MAX_TRACKED_POSITIONS && !self.entries.contains_key(&position) {
            let (&evicted, _) = self
                .entries
                .iter()
                .find(|(_, entry)| entry.pending.is_none())
                .or_else(|| self.entries.iter().next())
                .expect("tracker is at capacity");
            self.evicted_pending |= self.entries.remove(&evicted).unwrap().pending.is_some();
        }
        self.entries.insert(position, next);
    }

    fn prepare(
        &self,
        chunk: &Chunk,
        blending: Option<&BlendingData>,
        old: Option<&Baseline>,
    ) -> io::Result<(SaveRecord, Baseline)> {
        if let Some(old) = old.filter(|old| {
            old.pending.is_none()
                && old.stamp != 0
                && old.lit == chunk.lit
                && old.sections.len() == chunk.sections.len()
        }) {
            let mask = old.changed(chunk);
            if mask.iter().map(|byte| byte.count_ones()).sum::<u32>() <= MAX_DELTA_SECTIONS {
                let record = self
                    .codec
                    .encode_native(chunk, blending, old.stamp, Some(&mask))?;
                if record.len() as u64 * 100 <= old.base_bytes as u64 * MAX_DELTA_PERCENT {
                    return Ok((
                        SaveRecord::Delta(record),
                        Baseline::new(chunk, old.stamp, old.base_bytes, mask),
                    ));
                }
            }
        }
        let stamp = native::fresh_stamp()?;
        let record = self.codec.encode_native(chunk, blending, stamp, None)?;
        let next = Baseline::new(
            chunk,
            stamp,
            record.len(),
            vec![0; chunk.sections.len().div_ceil(8)],
        );
        Ok((SaveRecord::Full(record), next))
    }

    /// Confirm only after this write is durable, using the receipt from this tracker.
    /// A receipt superseded by another encode, forget, or eviction is ignored.
    pub fn confirm_durable(&mut self, prepared: PreparedSave) {
        if Arc::ptr_eq(&self.issuer, &prepared.issuer)
            && let Some(entry) = self.entries.get_mut(&prepared.position)
            && entry.pending == Some(prepared.ticket)
        {
            entry.pending = None;
        }
    }

    /// Allow durable loads to seed untracked positions again. Call only after the backend
    /// has drained all outstanding writes for this tracker, including evicted writes.
    /// This does not confirm any write receipts.
    pub fn writes_drained(&mut self) {
        self.evicted_pending = false;
    }

    /// Decode a pair known to be durable and track the returned sections for the next save.
    /// A load while a write is outstanding invalidates the baseline without confirming it.
    /// For reads that might include an unsynced base, use `ChunkCodec::decode_with_delta` instead.
    pub fn decode_durable(&mut self, base: &[u8], delta: Option<&[u8]>) -> io::Result<Box<Chunk>> {
        let (chunk, stamp, mask) = self.codec.decode_native(base, delta)?;
        let baseline = Baseline::new(&chunk, stamp, base.len(), mask);
        self.install_baseline((chunk.x, chunk.z), baseline);
        Ok(chunk)
    }

    /// Install a load from this dimension and codec context while still excluding writes.
    pub fn finish_load(&mut self, load: DurableLoad) -> BackendChunk {
        if let (BackendChunk::Chunk(chunk), Some(baseline)) = (&load.chunk, load.baseline) {
            self.install_baseline((chunk.x, chunk.z), baseline);
        }
        load.chunk
    }

    fn install_baseline(&mut self, position: (i32, i32), baseline: Baseline) {
        match self.entries.get_mut(&position) {
            Some(entry) if entry.pending.is_some() => entry.stamp = 0,
            None if self.evicted_pending => {}
            _ => self.track(position, baseline),
        }
    }

    /// Drop tracking on unload or after a failed write or sync.
    pub fn forget(&mut self, position: (i32, i32)) {
        self.entries.remove(&position);
    }

    /// Drop confirmed entries with no surviving section. Shared sections can outlive the chunk.
    pub fn sweep(&mut self) {
        self.entries.retain(|_, entry| {
            entry.pending.is_some()
                || entry
                    .sections
                    .iter()
                    .any(|section| section.strong_count() != 0)
        });
    }
}
