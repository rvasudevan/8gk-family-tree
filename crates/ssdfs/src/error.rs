use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid superblock magic")]
    BadMagic,

    #[error("unsupported filesystem version {found} (expected {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },

    #[error("checksum mismatch")]
    ChecksumMismatch,

    #[error("filesystem is full")]
    NoSpace,

    #[error("inode {0} not found")]
    InodeNotFound(u64),

    #[error("path not found: {0}")]
    NotFound(String),

    #[error("path already exists: {0}")]
    AlreadyExists(String),

    #[error("not a directory: {0}")]
    NotADirectory(String),

    #[error("is a directory: {0}")]
    IsADirectory(String),

    #[error("directory not empty: {0}")]
    DirectoryNotEmpty(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("name too long")]
    NameTooLong,

    #[error("filesystem corrupt: {0}")]
    Corrupt(String),
}
