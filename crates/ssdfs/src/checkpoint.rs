//! Checkpoint records — atomic commit points for the inode map.

use byteorder::{ByteOrder, LittleEndian};
use serde::{Deserialize, Serialize};

use crate::inode::{frame, unframe};
use crate::layout::{BlockAddr, RecordKind};
use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub generation: u64,
    pub next_ino: u64,
    pub append_seg: u32,
    pub append_off: u32,
    /// Latest physical location of each live inode.
    pub inode_locs: Vec<(u64, BlockAddr)>,
}

impl Checkpoint {
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&self.generation.to_le_bytes());
        payload.extend_from_slice(&self.next_ino.to_le_bytes());
        payload.extend_from_slice(&self.append_seg.to_le_bytes());
        payload.extend_from_slice(&self.append_off.to_le_bytes());
        payload.extend_from_slice(&(self.inode_locs.len() as u32).to_le_bytes());
        for (ino, addr) in &self.inode_locs {
            payload.extend_from_slice(&ino.to_le_bytes());
            payload.extend_from_slice(&addr.segment.to_le_bytes());
            payload.extend_from_slice(&addr.offset.to_le_bytes());
        }
        frame(RecordKind::Checkpoint, &payload)
    }

    pub fn decode(buf: &[u8]) -> Result<(Self, usize)> {
        let (kind, payload, total) = unframe(buf)?;
        if kind != RecordKind::Checkpoint {
            return Err(Error::Corrupt("expected checkpoint".into()));
        }
        if payload.len() < 28 {
            return Err(Error::Corrupt("checkpoint truncated".into()));
        }
        let generation = LittleEndian::read_u64(&payload[0..8]);
        let next_ino = LittleEndian::read_u64(&payload[8..16]);
        let append_seg = LittleEndian::read_u32(&payload[16..20]);
        let append_off = LittleEndian::read_u32(&payload[20..24]);
        let n = LittleEndian::read_u32(&payload[24..28]) as usize;
        let mut inode_locs = Vec::with_capacity(n);
        let mut off = 28;
        for _ in 0..n {
            if off + 16 > payload.len() {
                return Err(Error::Corrupt("checkpoint inode loc truncated".into()));
            }
            let ino = LittleEndian::read_u64(&payload[off..off + 8]);
            let segment = LittleEndian::read_u32(&payload[off + 8..off + 12]);
            let offset = LittleEndian::read_u32(&payload[off + 12..off + 16]);
            inode_locs.push((ino, BlockAddr { segment, offset }));
            off += 16;
        }
        Ok((
            Self {
                generation,
                next_ino,
                append_seg,
                append_off,
                inode_locs,
            },
            total,
        ))
    }
}
