use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

const DIGEST_BYTES: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    pub modified_ns: i64,
    /// First 8 bytes of the file's SHA-256 digest in lowercase hex
    pub digest: String,
}

impl FileStamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        let bytes = fs::read(path)?;
        Ok(Self::of_bytes(&bytes, &metadata))
    }

    pub fn of_bytes(bytes: &[u8], metadata: &Metadata) -> Self {
        let digest = Sha256::digest(bytes);
        Self {
            size: metadata.len(),

            modified_ns: metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_nanos() as i64)
                .unwrap_or_default(),

            digest: digest[..DIGEST_BYTES]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        }
    }
}
