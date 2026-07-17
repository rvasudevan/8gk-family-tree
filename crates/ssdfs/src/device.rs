//! Block device abstraction over a file-backed image.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::layout::{BLOCK_SIZE, SEGMENT_SIZE};
use crate::{Error, Result};

pub struct BlockDevice {
    file: File,
    size: u64,
}

impl BlockDevice {
    pub fn create(path: impl AsRef<Path>, size: u64) -> Result<Self> {
        if size < SEGMENT_SIZE * 4 {
            return Err(Error::InvalidArgument(
                "image must be at least 4 segments".into(),
            ));
        }
        if size % BLOCK_SIZE != 0 {
            return Err(Error::InvalidArgument(
                "image size must be a multiple of 4 KiB".into(),
            ));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.set_len(size)?;
        Ok(Self { file, size })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len();
        if size < SEGMENT_SIZE * 4 {
            return Err(Error::Corrupt("image too small".into()));
        }
        Ok(Self { file, size })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn segment_count(&self) -> u32 {
        (self.size / SEGMENT_SIZE) as u32
    }

    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset.saturating_add(buf.len() as u64) > self.size {
            return Err(Error::InvalidArgument("read past end of device".into()));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)?;
        Ok(())
    }

    pub fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<()> {
        if offset.saturating_add(buf.len() as u64) > self.size {
            return Err(Error::InvalidArgument("write past end of device".into()));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(buf)?;
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.file.sync_all()?;
        Ok(())
    }
}
