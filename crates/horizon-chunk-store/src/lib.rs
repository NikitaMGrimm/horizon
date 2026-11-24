//! Opaque chunk records. Serialization and compression happen above this layer.
//!
//! Stores use [`vfs::Vfs`] for all file access so tests can run the same code on
//! the real filesystem and a simulated drive.
use std::io;

pub mod vfs;

#[cfg(any(test, feature = "test-support"))]
#[path = "tests/faultkit.rs"]
pub mod faultkit;
#[cfg(any(test, feature = "test-support"))]
pub mod sim;
#[cfg(any(test, feature = "test-support"))]
#[path = "tests/testkit.rs"]
pub mod testkit;

#[cfg(test)]
mod tests;

/// The record kinds vanilla keeps per chunk, one region folder each. Stores that are not
/// bound to region folders accept any kind; kinds from [`KIND_PART`] up are free for
/// sub-chunk records (sections).
pub const KIND_CHUNK: u8 = 0;
pub const KIND_ENTITIES: u8 = 1;
pub const KIND_POI: u8 = 2;
pub const KIND_PART: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub kind: u8,
    pub x: i32,
    pub z: i32,
}
impl Key {
    pub const fn new(kind: u8, x: i32, z: i32) -> Self {
        Self { kind, x, z }
    }
    pub const fn chunk(x: i32, z: i32) -> Self {
        Self::new(KIND_CHUNK, x, z)
    }
    /// The 32x32 region the chunk lies in.
    pub const fn region(self) -> (i32, i32) {
        (self.x >> 5, self.z >> 5)
    }
    /// The chunk's slot in its region, `x + z * 32`.
    pub const fn slot(self) -> usize {
        ((self.x & 31) + (self.z & 31) * 32) as usize
    }
}

/// One write of a batch: `Some` stores the record, `None` deletes it.
pub type Write<'a> = (Key, Option<&'a [u8]>);

/// What a store holds and what it cost to get there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// Records the store holds.
    pub records: u64,
    /// Bytes of the records themselves.
    pub live_bytes: u64,
    /// Bytes of the store's files.
    pub file_bytes: u64,
}

/// Reads may run concurrently with the writer and must not wait for a sync.
/// An unsynced record may be lost after a crash, but must never return mixed bytes.
/// An I/O error does not undo earlier changes in the same batch or sync.
pub trait RecordStore: Send + Sync {
    /// The newest record written for `key`, durable or not. A record the store cannot
    /// deliver intact (failed checksum, damaged index) is an error, never wrong bytes.
    fn read(&self, key: Key) -> io::Result<Option<Vec<u8>>>;
    /// Apply `batch`. Later entries for one key win. The writes are visible to `read`
    /// when this returns, and durable after the next `sync`.
    fn write(&self, batch: &[Write<'_>]) -> io::Result<()>;
    /// Make every completed `write` durable. After a crash the store holds, for each
    /// key, a version at least as new as the last one synced.
    fn sync(&self) -> io::Result<()>;
    /// The keys of `kind` the store holds.
    fn keys(&self, kind: u8) -> io::Result<Vec<Key>>;
    fn stats(&self) -> io::Result<StoreStats>;
    /// Background maintenance (compaction, defragmentation), bounded to about
    /// `budget_bytes` of rewriting. Returns the bytes it rewrote; 0 when there is nothing
    /// to do. Stores without maintenance return 0.
    fn maintain(&self, _budget_bytes: u64) -> io::Result<u64> {
        Ok(0)
    }

    /// Run maintenance over the whole store. Returns the bytes rewritten.
    /// Stores whose `maintain` only visits records touched this session must override this.
    fn maintain_all(&self) -> io::Result<u64> {
        let mut total = 0;
        loop {
            let step = self.maintain(64 << 20)?;
            if step == 0 {
                return Ok(total);
            }
            total += step;
        }
    }
}

/// Compute a CRC-32C (Castagnoli) checksum.
pub fn crc32c(bytes: &[u8]) -> u32 {
    crc32c_append(0, bytes)
}
pub fn crc32c_append(crc: u32, bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[[u32; 256]; 8]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [[0u32; 256]; 8];
        for i in 0..256u32 {
            let mut crc = i;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0x82F6_3B78
                } else {
                    crc >> 1
                };
            }
            table[0][i as usize] = crc;
        }
        for i in 0..256 {
            for k in 1..8 {
                let prev = table[k - 1][i];
                table[k][i] = (prev >> 8) ^ table[0][(prev & 0xFF) as usize];
            }
        }
        table
    });
    let mut crc = !crc;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = table[7][(low & 0xFF) as usize]
            ^ table[6][((low >> 8) & 0xFF) as usize]
            ^ table[5][((low >> 16) & 0xFF) as usize]
            ^ table[4][(low >> 24) as usize]
            ^ table[3][(high & 0xFF) as usize]
            ^ table[2][((high >> 8) & 0xFF) as usize]
            ^ table[1][((high >> 16) & 0xFF) as usize]
            ^ table[0][(high >> 24) as usize];
    }
    for &byte in remainder {
        crc = (crc >> 8) ^ table[0][((crc ^ u32::from(byte)) & 0xFF) as usize];
    }
    !crc
}
