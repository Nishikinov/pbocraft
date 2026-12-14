use thiserror::Error;

#[derive(Debug, Error)]
pub enum PboError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid pbo: {0}")]
    Invalid(&'static str),
    #[error("invalid pbo: {0}")]
    InvalidMsg(String),
    #[error("entry not found: {0}")]
    EntryNotFound(String),
    #[error("lzss: {0}")]
    Lzss(&'static str),
    #[error("path traversal: {0}")]
    PathTraversal(String),
}

pub type Result<T> = std::result::Result<T, PboError>;
