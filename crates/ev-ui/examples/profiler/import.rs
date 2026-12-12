//! Decode at the file boundary. A small gzip file can expand far beyond
//! available memory, so the same bound applies on either side of the decoder.

pub mod browser;
pub mod instruments;
pub mod stacks;

use flate2::read::MultiGzDecoder;
use std::io::{BufRead, Read};

pub const MAX_BYTES: usize = 256 * 1024 * 1024;

pub fn read(mut source: impl BufRead) -> Result<Vec<u8>, String> {
    let gzip = source
        .fill_buf()
        .map_err(|e| e.to_string())?
        .starts_with(&[0x1f, 0x8b]);
    if gzip {
        limited(
            MultiGzDecoder::new(source.take(MAX_BYTES as u64 + 1)),
            MAX_BYTES,
        )
    } else {
        limited(source, MAX_BYTES)
    }
}

fn limited(input: impl Read, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read profile ({e})"))?;
    if bytes.len() > limit {
        return Err(format!("profile exceeds {limit} bytes"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decodes_by_magic_and_rejects_truncated_or_oversized_input() {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(b"profile").unwrap();
        let gzip = writer.finish().unwrap();
        for bytes in [&gzip[..], b"profile"] {
            assert_eq!(read(bytes).unwrap(), b"profile");
        }
        assert!(read(&gzip[..gzip.len() - 1]).is_err());
        assert!(limited(MultiGzDecoder::new(&gzip[..]), 6).is_err());
        assert!(limited(&b"profile"[..], 6).is_err());
    }
}
