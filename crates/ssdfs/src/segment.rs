//! Sequential segment writer — the heart of SSD-friendly append I/O.

use crate::device::BlockDevice;
use crate::inode::frame;
use crate::layout::{
    align_up, BlockAddr, RecordKind, BLOCK_SIZE, SEGMENT_SIZE, SUPERBLOCK_BLOCKS,
};
use crate::{Error, Result};

/// First usable data segment (0 holds superblocks / reserved).
pub const FIRST_DATA_SEGMENT: u32 = 1;

pub struct SegmentWriter {
    pub segment: u32,
    pub cursor: u32,
    /// Segments known free for allocation (simple freelist).
    free: Vec<u32>,
}

impl SegmentWriter {
    pub fn new(segment_count: u32, used: &[u32]) -> Self {
        let mut free: Vec<u32> = (FIRST_DATA_SEGMENT..segment_count)
            .filter(|s| !used.contains(s))
            .collect();
        // Prefer lower numbers first for determinism.
        free.sort_unstable();
        let segment = free.first().copied().unwrap_or(FIRST_DATA_SEGMENT);
        Self {
            segment,
            cursor: 0,
            free,
        }
    }

    pub fn from_checkpoint(segment_count: u32, append_seg: u32, append_off: u32, used: &[u32]) -> Self {
        let mut free: Vec<u32> = (FIRST_DATA_SEGMENT..segment_count)
            .filter(|s| !used.contains(s) || *s == append_seg)
            .collect();
        free.sort_unstable();
        Self {
            segment: append_seg,
            cursor: append_off,
            free,
        }
    }

    fn ensure_space(&mut self, need: u32) -> Result<()> {
        let remaining = SEGMENT_SIZE as u32 - self.cursor;
        if need <= remaining {
            return Ok(());
        }
        // Close current segment and take next free one.
        self.free.retain(|s| *s != self.segment);
        let next = self
            .free
            .iter()
            .copied()
            .find(|s| *s != self.segment)
            .ok_or(Error::NoSpace)?;
        self.segment = next;
        self.cursor = 0;
        Ok(())
    }

    /// Append raw bytes; returns physical address of the start of the write.
    pub fn append(&mut self, dev: &mut BlockDevice, data: &[u8]) -> Result<BlockAddr> {
        let padded = align_up(data.len() as u64, 8) as u32;
        self.ensure_space(padded)?;
        if self.cursor == 0 {
            // Write a tiny segment header on first use of a segment.
            let hdr = frame(RecordKind::SegmentHeader, &self.segment.to_le_bytes());
            let hdr_pad = align_up(hdr.len() as u64, 8) as usize;
            let mut buf = vec![0u8; hdr_pad];
            buf[..hdr.len()].copy_from_slice(&hdr);
            let abs = self.segment as u64 * SEGMENT_SIZE;
            dev.write_at(abs, &buf)?;
            self.cursor = hdr_pad as u32;
            self.ensure_space(padded)?;
        }
        let addr = BlockAddr {
            segment: self.segment,
            offset: self.cursor,
        };
        let mut buf = vec![0u8; padded as usize];
        buf[..data.len()].copy_from_slice(data);
        let abs = addr.absolute_byte();
        // Guard: never overwrite reserved superblock area.
        if abs < SUPERBLOCK_BLOCKS * BLOCK_SIZE {
            return Err(Error::Corrupt("refusing write into superblock area".into()));
        }
        dev.write_at(abs, &buf)?;
        self.cursor += padded;
        // Mark segment as no longer free once written.
        self.free.retain(|s| *s != self.segment);
        Ok(addr)
    }

    pub fn free_count(&self) -> usize {
        self.free.len()
    }
}
