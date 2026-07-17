//! High-level FlashFS API: path operations on a mounted image.

use std::collections::HashMap;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::checkpoint::Checkpoint;
use crate::device::BlockDevice;
use crate::directory::{validate_name, DirEntry};
use crate::inode::Inode;
use crate::layout::{
    BlockAddr, Extent, FileType, Superblock, BLOCK_SIZE, MAGIC, ROOT_INO, SEGMENT_SIZE,
    SUPERBLOCK_BLOCKS, VERSION,
};
use crate::segment::SegmentWriter;
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct FsInfo {
    pub label: String,
    pub size_bytes: u64,
    pub segment_count: u32,
    pub segment_size: u64,
    pub block_size: u64,
    pub next_ino: u64,
    pub inode_count: usize,
    pub free_segments: usize,
    pub generation: u64,
}

pub struct FlashFs {
    dev: BlockDevice,
    sb: Superblock,
    writer: SegmentWriter,
    /// ino -> latest inode
    inodes: HashMap<u64, Inode>,
    /// ino -> physical location of latest inode record
    inode_locs: HashMap<u64, BlockAddr>,
    /// directory ino -> entries
    dirs: HashMap<u64, Vec<DirEntry>>,
    generation: u64,
    dirty: bool,
}

impl FlashFs {
    /// Format a new image and return a mounted filesystem.
    pub fn format(path: impl AsRef<std::path::Path>, size: u64, label: &str) -> Result<Self> {
        let mut dev = BlockDevice::create(path, size)?;
        let segment_count = dev.segment_count();
        let now = now_unix();
        let mut uuid = [0u8; 16];
        // Simple deterministic-ish uuid from time + size (not crypto).
        uuid[0..8].copy_from_slice(&now.to_le_bytes());
        uuid[8..16].copy_from_slice(&size.to_le_bytes());

        let mut label_bytes = [0u8; 32];
        let lb = label.as_bytes();
        let n = lb.len().min(31);
        label_bytes[..n].copy_from_slice(&lb[..n]);

        let mut sb = Superblock {
            magic: *MAGIC,
            version: VERSION,
            block_size: BLOCK_SIZE as u32,
            segment_size: SEGMENT_SIZE as u32,
            segment_count,
            uuid,
            checkpoint: BlockAddr::default(),
            next_ino: 2,
            created_unix: now,
            label: label_bytes,
        };

        // Zero reserved area.
        let zeros = vec![0u8; (SUPERBLOCK_BLOCKS * BLOCK_SIZE) as usize];
        dev.write_at(0, &zeros)?;

        let mut writer = SegmentWriter::new(segment_count, &[]);
        let root = Inode::new_dir(ROOT_INO, now);
        let root_bytes = root.encode();
        let root_addr = writer.append(&mut dev, &root_bytes)?;

        let mut inode_locs = HashMap::new();
        inode_locs.insert(ROOT_INO, root_addr);

        let ckpt = Checkpoint {
            generation: 1,
            next_ino: 2,
            append_seg: writer.segment,
            append_off: writer.cursor,
            inode_locs: vec![(ROOT_INO, root_addr)],
        };
        let ckpt_bytes = ckpt.encode();
        let ckpt_addr = writer.append(&mut dev, &ckpt_bytes)?;
        sb.checkpoint = ckpt_addr;
        sb.next_ino = 2;

        let encoded = sb.encode();
        dev.write_at(0, &encoded)?;
        // Backup superblock at block 1.
        dev.write_at(BLOCK_SIZE, &encoded)?;
        dev.sync()?;

        let mut inodes = HashMap::new();
        inodes.insert(ROOT_INO, root);
        let mut dirs = HashMap::new();
        dirs.insert(ROOT_INO, Vec::new());

        Ok(Self {
            dev,
            sb,
            writer,
            inodes,
            inode_locs,
            dirs,
            generation: 1,
            dirty: false,
        })
    }

    pub fn mount(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let mut dev = BlockDevice::open(path)?;
        let mut buf = [0u8; Superblock::ON_DISK_SIZE];
        dev.read_at(0, &mut buf)?;
        let sb = match Superblock::decode(&buf) {
            Ok(sb) => sb,
            Err(_) => {
                // Try backup.
                dev.read_at(BLOCK_SIZE, &mut buf)?;
                Superblock::decode(&buf)?
            }
        };

        if sb.checkpoint.is_null() {
            return Err(Error::Corrupt("missing checkpoint".into()));
        }

        let ckpt = read_checkpoint(&mut dev, sb.checkpoint)?;
        let mut inodes = HashMap::new();
        let mut inode_locs = HashMap::new();
        let mut dirs = HashMap::new();

        for (ino, addr) in &ckpt.inode_locs {
            let inode = read_inode(&mut dev, *addr)?;
            if inode.is_dir() {
                let entries = read_dir_data(&mut dev, &inode)?;
                dirs.insert(*ino, entries);
            }
            inodes.insert(*ino, inode);
            inode_locs.insert(*ino, *addr);
        }

        let used: Vec<u32> = ckpt
            .inode_locs
            .iter()
            .map(|(_, a)| a.segment)
            .chain(std::iter::once(ckpt.append_seg))
            .collect();

        let writer = SegmentWriter::from_checkpoint(
            sb.segment_count,
            ckpt.append_seg,
            ckpt.append_off,
            &used,
        );

        Ok(Self {
            dev,
            sb,
            writer,
            inodes,
            inode_locs,
            dirs,
            generation: ckpt.generation,
            dirty: false,
        })
    }

    pub fn info(&self) -> FsInfo {
        FsInfo {
            label: self.sb.label_str().to_string(),
            size_bytes: self.dev.size(),
            segment_count: self.sb.segment_count,
            segment_size: SEGMENT_SIZE,
            block_size: BLOCK_SIZE,
            next_ino: self.sb.next_ino,
            inode_count: self.inodes.len(),
            free_segments: self.writer.free_count(),
            generation: self.generation,
        }
    }

    pub fn sync(&mut self) -> Result<()> {
        if !self.dirty {
            self.dev.sync()?;
            return Ok(());
        }
        // Flush directory blobs for dirty dirs — directories are written when mutated.
        let mut locs: Vec<(u64, BlockAddr)> = self.inode_locs.iter().map(|(i, a)| (*i, *a)).collect();
        locs.sort_by_key(|(i, _)| *i);

        self.generation += 1;
        let ckpt = Checkpoint {
            generation: self.generation,
            next_ino: self.sb.next_ino,
            append_seg: self.writer.segment,
            append_off: self.writer.cursor,
            inode_locs: locs,
        };
        let bytes = ckpt.encode();
        let addr = self.writer.append(&mut self.dev, &bytes)?;
        self.sb.checkpoint = addr;
        let encoded = self.sb.encode();
        self.dev.write_at(0, &encoded)?;
        self.dev.write_at(BLOCK_SIZE, &encoded)?;
        self.dev.sync()?;
        self.dirty = false;
        Ok(())
    }

    pub fn create(&mut self, path: &str) -> Result<u64> {
        let (parent, name) = split_path(path)?;
        validate_name(name)?;
        let parent_ino = self.resolve_dir(&parent)?;
        if self.lookup_in(parent_ino, name)?.is_some() {
            return Err(Error::AlreadyExists(path.into()));
        }
        let ino = self.alloc_ino();
        let now = now_unix();
        let inode = Inode::new_file(ino, now);
        self.persist_inode(inode)?;
        self.dir_add(parent_ino, DirEntry {
            ino,
            file_type: FileType::Regular,
            name: name.to_string(),
        })?;
        self.dirty = true;
        Ok(ino)
    }

    pub fn mkdir(&mut self, path: &str) -> Result<u64> {
        let (parent, name) = split_path(path)?;
        validate_name(name)?;
        let parent_ino = self.resolve_dir(&parent)?;
        if self.lookup_in(parent_ino, name)?.is_some() {
            return Err(Error::AlreadyExists(path.into()));
        }
        let ino = self.alloc_ino();
        let now = now_unix();
        let inode = Inode::new_dir(ino, now);
        self.persist_inode(inode)?;
        self.dirs.insert(ino, Vec::new());
        self.dir_add(parent_ino, DirEntry {
            ino,
            file_type: FileType::Directory,
            name: name.to_string(),
        })?;
        // bump parent nlink
        if let Some(p) = self.inodes.get_mut(&parent_ino) {
            p.nlink += 1;
            p.mtime = now;
        }
        let parent_inode = self.inodes.get(&parent_ino).cloned().unwrap();
        self.persist_inode(parent_inode)?;
        self.dirty = true;
        Ok(ino)
    }

    pub fn unlink(&mut self, path: &str) -> Result<()> {
        let (parent, name) = split_path(path)?;
        let parent_ino = self.resolve_dir(&parent)?;
        let ent = self
            .lookup_in(parent_ino, name)?
            .ok_or_else(|| Error::NotFound(path.into()))?;
        if ent.file_type == FileType::Directory {
            return Err(Error::IsADirectory(path.into()));
        }
        self.dir_remove(parent_ino, name)?;
        if let Some(inode) = self.inodes.get_mut(&ent.ino) {
            inode.nlink = inode.nlink.saturating_sub(1);
            if inode.nlink == 0 {
                self.inodes.remove(&ent.ino);
                self.inode_locs.remove(&ent.ino);
            } else {
                let inode = self.inodes.get(&ent.ino).cloned().unwrap();
                self.persist_inode(inode)?;
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub fn rmdir(&mut self, path: &str) -> Result<()> {
        let (parent, name) = split_path(path)?;
        let parent_ino = self.resolve_dir(&parent)?;
        let ent = self
            .lookup_in(parent_ino, name)?
            .ok_or_else(|| Error::NotFound(path.into()))?;
        if ent.file_type != FileType::Directory {
            return Err(Error::NotADirectory(path.into()));
        }
        let children = self.dirs.get(&ent.ino).map(|d| d.len()).unwrap_or(0);
        if children > 0 {
            return Err(Error::DirectoryNotEmpty(path.into()));
        }
        self.dir_remove(parent_ino, name)?;
        self.dirs.remove(&ent.ino);
        self.inodes.remove(&ent.ino);
        self.inode_locs.remove(&ent.ino);
        if let Some(p) = self.inodes.get_mut(&parent_ino) {
            p.nlink = p.nlink.saturating_sub(1);
            p.mtime = now_unix();
        }
        let parent_inode = self.inodes.get(&parent_ino).cloned().unwrap();
        self.persist_inode(parent_inode)?;
        self.dirty = true;
        Ok(())
    }

    pub fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<usize> {
        let ino = self.resolve(path)?;
        let inode = self
            .inodes
            .get(&ino)
            .ok_or(Error::InodeNotFound(ino))?;
        if inode.is_dir() {
            return Err(Error::IsADirectory(path.into()));
        }
        if data.is_empty() {
            return Ok(0);
        }

        // Append data payload as a Data record (payload = raw bytes).
        let data_rec = crate::inode::frame(crate::layout::RecordKind::Data, data);
        let phys = self.writer.append(&mut self.dev, &data_rec)?;
        // Data payload starts after record header.
        let data_phys = BlockAddr {
            segment: phys.segment,
            offset: phys.offset + crate::layout::RecordHeader::SIZE as u32,
        };

        let mut inode = self.inodes.get(&ino).cloned().unwrap();
        inode.insert_extent(Extent {
            file_offset: offset,
            length: data.len() as u64,
            phys: data_phys,
        });
        let end = offset + data.len() as u64;
        if end > inode.size {
            inode.size = end;
        }
        inode.mtime = now_unix();
        self.persist_inode(inode)?;
        self.dirty = true;
        Ok(data.len())
    }

    pub fn read(&mut self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        let inode = self
            .inodes
            .get(&ino)
            .ok_or(Error::InodeNotFound(ino))?
            .clone();
        if inode.is_dir() {
            return Err(Error::IsADirectory(path.into()));
        }
        if offset >= inode.size || len == 0 {
            return Ok(Vec::new());
        }
        let want = (inode.size - offset).min(len as u64) as usize;
        let mut out = vec![0u8; want];
        let mapped = inode.map_range(offset, want as u64);
        for (file_off, map_len, phys) in mapped {
            let into = (file_off - offset) as usize;
            let n = map_len as usize;
            let mut buf = vec![0u8; n];
            self.dev.read_at(phys.absolute_byte(), &mut buf)?;
            out[into..into + n].copy_from_slice(&buf);
        }
        Ok(out)
    }

    pub fn read_all(&mut self, path: &str) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        let size = self
            .inodes
            .get(&ino)
            .ok_or(Error::InodeNotFound(ino))?
            .size;
        self.read(path, 0, size as usize)
    }

    pub fn write_all(&mut self, path: &str, data: &[u8]) -> Result<()> {
        // Create if missing.
        if self.resolve(path).is_err() {
            self.create(path)?;
        }
        // Truncate then write.
        self.truncate(path, 0)?;
        self.write(path, 0, data)?;
        Ok(())
    }

    pub fn truncate(&mut self, path: &str, size: u64) -> Result<()> {
        let ino = self.resolve(path)?;
        let mut inode = self
            .inodes
            .get(&ino)
            .ok_or(Error::InodeNotFound(ino))?
            .clone();
        if inode.is_dir() {
            return Err(Error::IsADirectory(path.into()));
        }
        if size < inode.size {
            inode.extents.retain(|e| e.file_offset < size);
            for e in &mut inode.extents {
                if e.file_offset + e.length > size {
                    e.length = size - e.file_offset;
                }
            }
        }
        inode.size = size;
        inode.mtime = now_unix();
        self.persist_inode(inode)?;
        self.dirty = true;
        Ok(())
    }

    pub fn readdir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let ino = self.resolve_dir(path)?;
        Ok(self.dirs.get(&ino).cloned().unwrap_or_default())
    }

    pub fn stat(&self, path: &str) -> Result<Inode> {
        let ino = self.resolve(path)?;
        self.inodes
            .get(&ino)
            .cloned()
            .ok_or(Error::InodeNotFound(ino))
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from_parent, from_name) = split_path(from)?;
        let (to_parent, to_name) = split_path(to)?;
        validate_name(to_name)?;
        let from_parent_ino = self.resolve_dir(&from_parent)?;
        let to_parent_ino = self.resolve_dir(&to_parent)?;
        let ent = self
            .lookup_in(from_parent_ino, from_name)?
            .ok_or_else(|| Error::NotFound(from.into()))?;
        if self.lookup_in(to_parent_ino, to_name)?.is_some() {
            return Err(Error::AlreadyExists(to.into()));
        }
        self.dir_remove(from_parent_ino, from_name)?;
        self.dir_add(
            to_parent_ino,
            DirEntry {
                ino: ent.ino,
                file_type: ent.file_type,
                name: to_name.to_string(),
            },
        )?;
        self.dirty = true;
        Ok(())
    }

    // ---- internals ----

    fn alloc_ino(&mut self) -> u64 {
        let ino = self.sb.next_ino;
        self.sb.next_ino += 1;
        ino
    }

    fn persist_inode(&mut self, inode: Inode) -> Result<()> {
        let bytes = inode.encode();
        let addr = self.writer.append(&mut self.dev, &bytes)?;
        self.inode_locs.insert(inode.ino, addr);
        self.inodes.insert(inode.ino, inode);
        Ok(())
    }

    fn persist_dir(&mut self, dir_ino: u64) -> Result<()> {
        let entries = self.dirs.get(&dir_ino).cloned().unwrap_or_default();
        let blob = DirEntry::encode_list(&entries);
        let phys = self.writer.append(&mut self.dev, &blob)?;
        let mut inode = self
            .inodes
            .get(&dir_ino)
            .cloned()
            .ok_or(Error::InodeNotFound(dir_ino))?;
        inode.extents.clear();
        inode.extents.push(Extent {
            file_offset: 0,
            length: blob.len() as u64,
            phys,
        });
        inode.size = blob.len() as u64;
        inode.mtime = now_unix();
        self.persist_inode(inode)
    }

    fn dir_add(&mut self, parent: u64, ent: DirEntry) -> Result<()> {
        self.dirs.entry(parent).or_default().push(ent);
        self.persist_dir(parent)
    }

    fn dir_remove(&mut self, parent: u64, name: &str) -> Result<()> {
        let list = self.dirs.entry(parent).or_default();
        let idx = list
            .iter()
            .position(|e| e.name == name)
            .ok_or_else(|| Error::NotFound(name.into()))?;
        list.remove(idx);
        self.persist_dir(parent)
    }

    fn lookup_in(&self, parent: u64, name: &str) -> Result<Option<DirEntry>> {
        Ok(self
            .dirs
            .get(&parent)
            .and_then(|d| d.iter().find(|e| e.name == name).cloned()))
    }

    fn resolve(&self, path: &str) -> Result<u64> {
        if path == "/" || path.is_empty() {
            return Ok(ROOT_INO);
        }
        let mut cur = ROOT_INO;
        for comp in Path::new(path).components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    return Err(Error::InvalidArgument(".. not supported in paths".into()));
                }
                Component::Normal(name) => {
                    let name = name.to_string_lossy();
                    let ent = self
                        .lookup_in(cur, &name)?
                        .ok_or_else(|| Error::NotFound(path.into()))?;
                    cur = ent.ino;
                }
                Component::Prefix(_) => {
                    return Err(Error::InvalidArgument("invalid path".into()));
                }
            }
        }
        Ok(cur)
    }

    fn resolve_dir(&self, path: &str) -> Result<u64> {
        let ino = self.resolve(path)?;
        let inode = self
            .inodes
            .get(&ino)
            .ok_or(Error::InodeNotFound(ino))?;
        if !inode.is_dir() {
            return Err(Error::NotADirectory(path.into()));
        }
        Ok(ino)
    }
}

impl Drop for FlashFs {
    fn drop(&mut self) {
        let _ = self.sync();
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn split_path(path: &str) -> Result<(String, &str)> {
    let path = path.trim_end_matches('/');
    if path.is_empty() || path == "/" {
        return Err(Error::InvalidArgument("cannot operate on root".into()));
    }
    match path.rfind('/') {
        Some(0) => Ok(("/".into(), &path[1..])),
        Some(i) => Ok((path[..i].into(), &path[i + 1..])),
        None => Ok(("/".into(), path)),
    }
}

fn read_checkpoint(dev: &mut BlockDevice, addr: BlockAddr) -> Result<Checkpoint> {
    // Read a generous window; checkpoints are small.
    let mut buf = vec![0u8; 256 * 1024];
    let abs = addr.absolute_byte();
    let avail = (dev.size() - abs).min(buf.len() as u64) as usize;
    dev.read_at(abs, &mut buf[..avail])?;
    let (ckpt, _) = Checkpoint::decode(&buf[..avail])?;
    Ok(ckpt)
}

fn read_inode(dev: &mut BlockDevice, addr: BlockAddr) -> Result<Inode> {
    let mut buf = vec![0u8; 64 * 1024];
    let abs = addr.absolute_byte();
    let avail = (dev.size() - abs).min(buf.len() as u64) as usize;
    dev.read_at(abs, &mut buf[..avail])?;
    let (inode, _) = Inode::decode(&buf[..avail])?;
    Ok(inode)
}

fn read_dir_data(dev: &mut BlockDevice, inode: &Inode) -> Result<Vec<DirEntry>> {
    if inode.extents.is_empty() || inode.size == 0 {
        return Ok(Vec::new());
    }
    let ext = &inode.extents[0];
    let mut buf = vec![0u8; ext.length as usize];
    // Directory blob is a framed Dirent record starting at phys.
    dev.read_at(ext.phys.absolute_byte(), &mut buf)?;
    DirEntry::decode_list(&buf)
}

/// Format helper used by CLI without keeping the FS open.
pub fn mkfs(path: impl AsRef<std::path::Path>, size: u64, label: &str) -> Result<FsInfo> {
    let mut fs = FlashFs::format(path, size, label)?;
    let info = fs.info();
    fs.sync()?;
    Ok(info)
}
