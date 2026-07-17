//! In-memory and on-disk inode representation.

use byteorder::{ByteOrder, LittleEndian};
use serde::{Deserialize, Serialize};

use crate::layout::{crc32, BlockAddr, Extent, FileType, RecordHeader, RecordKind};
use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inode {
    pub ino: u64,
    pub file_type: FileType,
    pub mode: u16,
    pub nlink: u32,
    pub size: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub extents: Vec<Extent>,
}

impl Inode {
    pub fn new_file(ino: u64, now: u64) -> Self {
        Self {
            ino,
            file_type: FileType::Regular,
            mode: 0o644,
            nlink: 1,
            size: 0,
            mtime: now,
            ctime: now,
            extents: Vec::new(),
        }
    }

    pub fn new_dir(ino: u64, now: u64) -> Self {
        Self {
            ino,
            file_type: FileType::Directory,
            mode: 0o755,
            nlink: 2, // . and parent link
            size: 0,
            mtime: now,
            ctime: now,
            extents: Vec::new(),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Directory
    }

    /// Map a logical file range onto physical extents (may return multiple).
    pub fn map_range(&self, offset: u64, len: u64) -> Vec<(u64, u64, BlockAddr)> {
        let end = offset.saturating_add(len).min(self.size);
        if offset >= end {
            return Vec::new();
        }
        let mut out = Vec::new();
        for ext in &self.extents {
            let ext_end = ext.file_offset + ext.length;
            if ext_end <= offset || ext.file_offset >= end {
                continue;
            }
            let start = offset.max(ext.file_offset);
            let stop = end.min(ext_end);
            let within = start - ext.file_offset;
            out.push((
                start,
                stop - start,
                BlockAddr {
                    segment: ext.phys.segment,
                    offset: ext.phys.offset + within as u32,
                },
            ));
        }
        out.sort_by_key(|(o, _, _)| *o);
        out
    }

    /// Replace overlapping extents with `new_ext`, coalescing adjacent runs.
    pub fn insert_extent(&mut self, new_ext: Extent) {
        let new_end = new_ext.file_offset + new_ext.length;
        let mut kept = Vec::new();
        for ext in self.extents.drain(..) {
            let ext_end = ext.file_offset + ext.length;
            if ext_end <= new_ext.file_offset || ext.file_offset >= new_end {
                kept.push(ext);
                continue;
            }
            // left remnant
            if ext.file_offset < new_ext.file_offset {
                kept.push(Extent {
                    file_offset: ext.file_offset,
                    length: new_ext.file_offset - ext.file_offset,
                    phys: ext.phys,
                });
            }
            // right remnant
            if ext_end > new_end {
                let skip = new_end - ext.file_offset;
                kept.push(Extent {
                    file_offset: new_end,
                    length: ext_end - new_end,
                    phys: BlockAddr {
                        segment: ext.phys.segment,
                        offset: ext.phys.offset + skip as u32,
                    },
                });
            }
        }
        kept.push(new_ext);
        kept.sort_by_key(|e| e.file_offset);
        self.extents = coalesce(kept);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&self.ino.to_le_bytes());
        payload.push(self.file_type as u8);
        payload.extend_from_slice(&self.mode.to_le_bytes());
        payload.extend_from_slice(&self.nlink.to_le_bytes());
        payload.extend_from_slice(&self.size.to_le_bytes());
        payload.extend_from_slice(&self.mtime.to_le_bytes());
        payload.extend_from_slice(&self.ctime.to_le_bytes());
        payload.extend_from_slice(&(self.extents.len() as u32).to_le_bytes());
        for e in &self.extents {
            payload.extend_from_slice(&e.file_offset.to_le_bytes());
            payload.extend_from_slice(&e.length.to_le_bytes());
            payload.extend_from_slice(&e.phys.segment.to_le_bytes());
            payload.extend_from_slice(&e.phys.offset.to_le_bytes());
        }
        frame(RecordKind::Inode, &payload)
    }

    pub fn decode(buf: &[u8]) -> Result<(Self, usize)> {
        let (kind, payload, total) = unframe(buf)?;
        if kind != RecordKind::Inode {
            return Err(Error::Corrupt("expected inode record".into()));
        }
        if payload.len() < 41 {
            return Err(Error::Corrupt("inode payload truncated".into()));
        }
        let ino = LittleEndian::read_u64(&payload[0..8]);
        let file_type = FileType::from_u8(payload[8])
            .ok_or_else(|| Error::Corrupt("bad file type".into()))?;
        let mode = LittleEndian::read_u16(&payload[9..11]);
        let nlink = LittleEndian::read_u32(&payload[11..15]);
        let size = LittleEndian::read_u64(&payload[15..23]);
        let mtime = LittleEndian::read_u64(&payload[23..31]);
        let ctime = LittleEndian::read_u64(&payload[31..39]);
        let n_ext = LittleEndian::read_u32(&payload[39..43]) as usize;
        let mut extents = Vec::with_capacity(n_ext);
        let mut off = 43;
        for _ in 0..n_ext {
            if off + 24 > payload.len() {
                return Err(Error::Corrupt("extent truncated".into()));
            }
            extents.push(Extent {
                file_offset: LittleEndian::read_u64(&payload[off..off + 8]),
                length: LittleEndian::read_u64(&payload[off + 8..off + 16]),
                phys: BlockAddr {
                    segment: LittleEndian::read_u32(&payload[off + 16..off + 20]),
                    offset: LittleEndian::read_u32(&payload[off + 20..off + 24]),
                },
            });
            off += 24;
        }
        Ok((
            Self {
                ino,
                file_type,
                mode,
                nlink,
                size,
                mtime,
                ctime,
                extents,
            },
            total,
        ))
    }
}

fn coalesce(extents: Vec<Extent>) -> Vec<Extent> {
    if extents.is_empty() {
        return extents;
    }
    let mut out = Vec::new();
    let mut cur = extents[0];
    for next in extents.into_iter().skip(1) {
        let cur_end = cur.file_offset + cur.length;
        let phys_end = cur.phys.offset as u64 + cur.length;
        if next.file_offset == cur_end
            && next.phys.segment == cur.phys.segment
            && next.phys.offset as u64 == phys_end
        {
            cur.length += next.length;
        } else {
            out.push(cur);
            cur = next;
        }
    }
    out.push(cur);
    out
}

pub fn frame(kind: RecordKind, payload: &[u8]) -> Vec<u8> {
    let hdr = RecordHeader {
        kind,
        payload_len: payload.len() as u32,
        crc: crc32(payload),
    };
    let mut out = Vec::with_capacity(RecordHeader::SIZE + payload.len());
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(payload);
    out
}

pub fn unframe(buf: &[u8]) -> Result<(RecordKind, Vec<u8>, usize)> {
    let hdr = RecordHeader::decode(buf)?;
    let total = RecordHeader::SIZE + hdr.payload_len as usize;
    if buf.len() < total {
        return Err(Error::Corrupt("record payload truncated".into()));
    }
    let payload = buf[RecordHeader::SIZE..total].to_vec();
    if crc32(&payload) != hdr.crc {
        return Err(Error::ChecksumMismatch);
    }
    Ok((hdr.kind, payload, total))
}
