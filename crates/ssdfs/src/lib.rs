//! FlashFS — a log-structured filesystem tuned for SSDs.
//!
//! # Why this design is fast on flash
//!
//! - **Append-only segments (2 MiB):** writes are sequential, matching SSD
//!   internal page programming and cutting random write amplification.
//! - **Extent-based files:** large contiguous runs instead of per-block
//!   pointers, so metadata stays small under streaming I/O.
//! - **Copy-on-write inodes + checkpoints:** no in-place metadata updates;
//!   crash consistency comes from atomic checkpoint publish in the superblock.
//! - **4 KiB block alignment:** matches common NAND page size.

mod checkpoint;
mod device;
mod directory;
mod error;
mod fs;
mod inode;
mod layout;
mod segment;

pub use directory::DirEntry;
pub use error::{Error, Result};
pub use fs::{mkfs, FlashFs, FsInfo};
pub use inode::Inode;
pub use layout::{
    BlockAddr, Extent, FileType, BLOCK_SIZE, SEGMENT_SIZE, VERSION,
};
