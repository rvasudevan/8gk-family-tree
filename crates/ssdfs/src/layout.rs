//! On-disk layout constants and structures for FlashFS.
//!
//! Design goals for SSDs:
//! - Large segments (2 MiB) so writes are sequential within erase-friendly units
//! - Extent-based mapping to cut metadata amplification
//! - Append-only log + periodic checkpoints (no in-place metadata updates)
//! - CRC32 on every on-disk record

use byteorder::{ByteOrder, LittleEndian};
use crc32fast::Hasher;
use serde::{Deserialize, Serialize};

pub const MAGIC: &[u8; 8] = b"FLASHFS\0";
pub const VERSION: u32 = 1;

/// Logical block size — matches common SSD page size.
pub const BLOCK_SIZE: u64 = 4096;

/// Segment size — coarse unit for sequential append + GC.
pub const SEGMENT_SIZE: u64 = 2 * 1024 * 1024; // 2 MiB

/// Superblock lives at block 0; a backup copy at block 1.
pub const SUPERBLOCK_BLOCKS: u64 = 2;

/// Maximum filename component length.
pub const MAX_NAME_LEN: usize = 255;

/// Inode number for the root directory.
pub const ROOT_INO: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordKind {
    Inode = 1,
    Dirent = 2,
    Data = 3,
    Checkpoint = 4,
    SegmentHeader = 5,
}

impl RecordKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Inode),
            2 => Some(Self::Dirent),
            3 => Some(Self::Data),
            4 => Some(Self::Checkpoint),
            5 => Some(Self::SegmentHeader),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum FileType {
    Regular = 1,
    Directory = 2,
}

impl FileType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Regular),
            2 => Some(Self::Directory),
            _ => None,
        }
    }
}

/// Physical location of a block within the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BlockAddr {
    pub segment: u32,
    pub offset: u32, // byte offset within segment
}

impl BlockAddr {
    pub fn absolute_byte(self) -> u64 {
        self.segment as u64 * SEGMENT_SIZE + self.offset as u64
    }

    pub fn is_null(self) -> bool {
        self.segment == 0 && self.offset == 0
    }
}

/// Contiguous run of file data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extent {
    pub file_offset: u64,
    pub length: u64,
    pub phys: BlockAddr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Superblock {
    pub magic: [u8; 8],
    pub version: u32,
    pub block_size: u32,
    pub segment_size: u32,
    pub segment_count: u32,
    pub uuid: [u8; 16],
    pub checkpoint: BlockAddr,
    pub next_ino: u64,
    pub created_unix: u64,
    pub label: [u8; 32],
}

impl Superblock {
    pub const ON_DISK_SIZE: usize = 128;

    pub fn encode(&self) -> [u8; Self::ON_DISK_SIZE] {
        let mut buf = [0u8; Self::ON_DISK_SIZE];
        buf[0..8].copy_from_slice(&self.magic);
        LittleEndian::write_u32(&mut buf[8..12], self.version);
        LittleEndian::write_u32(&mut buf[12..16], self.block_size);
        LittleEndian::write_u32(&mut buf[16..20], self.segment_size);
        LittleEndian::write_u32(&mut buf[20..24], self.segment_count);
        buf[24..40].copy_from_slice(&self.uuid);
        LittleEndian::write_u32(&mut buf[40..44], self.checkpoint.segment);
        LittleEndian::write_u32(&mut buf[44..48], self.checkpoint.offset);
        LittleEndian::write_u64(&mut buf[48..56], self.next_ino);
        LittleEndian::write_u64(&mut buf[56..64], self.created_unix);
        buf[64..96].copy_from_slice(&self.label);
        let crc = crc32(&buf[0..96]);
        LittleEndian::write_u32(&mut buf[96..100], crc);
        buf
    }

    pub fn decode(buf: &[u8]) -> crate::Result<Self> {
        if buf.len() < Self::ON_DISK_SIZE {
            return Err(crate::Error::Corrupt("superblock too short".into()));
        }
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&buf[0..8]);
        if &magic != MAGIC {
            return Err(crate::Error::BadMagic);
        }
        let version = LittleEndian::read_u32(&buf[8..12]);
        if version != VERSION {
            return Err(crate::Error::UnsupportedVersion {
                found: version,
                expected: VERSION,
            });
        }
        let stored = LittleEndian::read_u32(&buf[96..100]);
        let computed = crc32(&buf[0..96]);
        if stored != computed {
            return Err(crate::Error::ChecksumMismatch);
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&buf[24..40]);
        let mut label = [0u8; 32];
        label.copy_from_slice(&buf[64..96]);
        Ok(Self {
            magic,
            version,
            block_size: LittleEndian::read_u32(&buf[12..16]),
            segment_size: LittleEndian::read_u32(&buf[16..20]),
            segment_count: LittleEndian::read_u32(&buf[20..24]),
            uuid,
            checkpoint: BlockAddr {
                segment: LittleEndian::read_u32(&buf[40..44]),
                offset: LittleEndian::read_u32(&buf[44..48]),
            },
            next_ino: LittleEndian::read_u64(&buf[48..56]),
            created_unix: LittleEndian::read_u64(&buf[56..64]),
            label,
        })
    }

    pub fn label_str(&self) -> &str {
        let end = self
            .label
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.label.len());
        std::str::from_utf8(&self.label[..end]).unwrap_or("")
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut h = Hasher::new();
    h.update(data);
    h.finalize()
}

/// Framing header prepended to every log record.
#[derive(Debug, Clone)]
pub struct RecordHeader {
    pub kind: RecordKind,
    pub payload_len: u32,
    pub crc: u32,
}

impl RecordHeader {
    pub const SIZE: usize = 16;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0] = self.kind as u8;
        LittleEndian::write_u32(&mut buf[4..8], self.payload_len);
        LittleEndian::write_u32(&mut buf[8..12], self.crc);
        // bytes 12..16 reserved / padding
        buf
    }

    pub fn decode(buf: &[u8]) -> crate::Result<Self> {
        if buf.len() < Self::SIZE {
            return Err(crate::Error::Corrupt("record header truncated".into()));
        }
        let kind = RecordKind::from_u8(buf[0])
            .ok_or_else(|| crate::Error::Corrupt(format!("bad record kind {}", buf[0])))?;
        Ok(Self {
            kind,
            payload_len: LittleEndian::read_u32(&buf[4..8]),
            crc: LittleEndian::read_u32(&buf[8..12]),
        })
    }
}

pub fn align_up(n: u64, align: u64) -> u64 {
    (n + align - 1) / align * align
}
