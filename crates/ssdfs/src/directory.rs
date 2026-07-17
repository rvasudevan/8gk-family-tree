//! Directory entries stored as a packed list in the directory inode's data.

use byteorder::{ByteOrder, LittleEndian};

use crate::inode::{frame, unframe};
use crate::layout::{FileType, MAX_NAME_LEN, RecordKind};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub ino: u64,
    pub file_type: FileType,
    pub name: String,
}

impl DirEntry {
    pub fn encode_list(entries: &[DirEntry]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for e in entries {
            let name = e.name.as_bytes();
            payload.extend_from_slice(&e.ino.to_le_bytes());
            payload.push(e.file_type as u8);
            payload.push(name.len() as u8);
            payload.extend_from_slice(name);
        }
        frame(RecordKind::Dirent, &payload)
    }

    pub fn decode_list(buf: &[u8]) -> Result<Vec<DirEntry>> {
        if buf.is_empty() {
            return Ok(Vec::new());
        }
        let (kind, payload, _) = unframe(buf)?;
        if kind != RecordKind::Dirent {
            return Err(Error::Corrupt("expected dirent record".into()));
        }
        if payload.len() < 4 {
            return Err(Error::Corrupt("dirent list truncated".into()));
        }
        let count = LittleEndian::read_u32(&payload[0..4]) as usize;
        let mut entries = Vec::with_capacity(count);
        let mut off = 4;
        for _ in 0..count {
            if off + 10 > payload.len() {
                return Err(Error::Corrupt("dirent truncated".into()));
            }
            let ino = LittleEndian::read_u64(&payload[off..off + 8]);
            let file_type = FileType::from_u8(payload[off + 8])
                .ok_or_else(|| Error::Corrupt("bad dirent type".into()))?;
            let name_len = payload[off + 9] as usize;
            off += 10;
            if off + name_len > payload.len() {
                return Err(Error::Corrupt("dirent name truncated".into()));
            }
            let name = String::from_utf8(payload[off..off + name_len].to_vec())
                .map_err(|_| Error::Corrupt("dirent name not utf-8".into()))?;
            off += name_len;
            entries.push(DirEntry {
                ino,
                file_type,
                name,
            });
        }
        Ok(entries)
    }
}

pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(Error::InvalidArgument("illegal name".into()));
    }
    if name.as_bytes().len() > MAX_NAME_LEN {
        return Err(Error::NameTooLong);
    }
    if name.contains('/') || name.contains('\0') {
        return Err(Error::InvalidArgument("illegal characters in name".into()));
    }
    Ok(())
}
