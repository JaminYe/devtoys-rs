use std::fs;
use std::io::Read;
use std::path::Path;

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Sha256, Sha384, Sha512};

const CHUNK_SIZE: usize = 64 * 1024;

/// Serialized as PascalCase (`"Md5"` | `"Sha1"` | `"Sha256"` | `"Sha384"` | `"Sha512"`)
/// to match legacy settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HashAlgorithm {
    #[default]
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HashError {
    #[error("无法读取文件")]
    FileRead,
    #[error("未知算法")]
    UnknownAlgorithm,
    #[error("已取消")]
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HashProgress {
    pub bytes_read: u64,
    pub total_bytes: Option<u64>,
}

impl HashProgress {
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total_bytes.filter(|&total| total > 0)?;
        Some((self.bytes_read as f64 / total as f64).min(1.0) as f32)
    }
}

/// Internal streaming byte source seam; production wraps `Read`, tests inject gated sources.
pub(super) trait ByteSource {
    fn total_len(&self) -> Option<u64>;
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError>;
}

impl<T: ByteSource + ?Sized> ByteSource for Box<T> {
    fn total_len(&self) -> Option<u64> {
        (**self).total_len()
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
        (**self).read_chunk(buf)
    }
}

pub(super) struct ReadSource<R> {
    reader: R,
    total: Option<u64>,
}

impl<R> ReadSource<R> {
    pub(super) fn new(reader: R, total: Option<u64>) -> Self {
        Self { reader, total }
    }
}

impl<R: Read> ByteSource for ReadSource<R> {
    fn total_len(&self) -> Option<u64> {
        self.total
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, HashError> {
        self.reader.read(buf).map_err(|_| HashError::FileRead)
    }
}

/// Hash UTF-8 text, or file bytes when `as_file` or the path exists.
#[allow(dead_code)]
pub fn compute_hash(
    input: &str,
    algorithm: HashAlgorithm,
    hmac_key: Option<&str>,
    uppercase: bool,
    as_file: bool,
) -> Result<String, HashError> {
    let key = hmac_key.map(str::as_bytes);
    if as_file || Path::new(input).is_file() {
        let file = fs::File::open(input).map_err(|_| HashError::FileRead)?;
        let total = file.metadata().ok().map(|meta| meta.len());
        stream_hash_source(
            ReadSource::new(file, total),
            algorithm,
            key,
            uppercase,
            || false,
            |_| {},
        )
    } else {
        let bytes = input.as_bytes();
        stream_hash_source(
            ReadSource::new(std::io::Cursor::new(bytes), Some(bytes.len() as u64)),
            algorithm,
            key,
            uppercase,
            || false,
            |_| {},
        )
    }
}

pub(super) fn stream_hash_source<S: ByteSource>(
    source: S,
    algorithm: HashAlgorithm,
    hmac_key: Option<&[u8]>,
    uppercase: bool,
    is_cancelled: impl Fn() -> bool,
    on_progress: impl FnMut(HashProgress),
) -> Result<String, HashError> {
    match hmac_key {
        None => match algorithm {
            HashAlgorithm::Md5 => {
                stream_digest::<Md5>(source, uppercase, &is_cancelled, on_progress)
            }
            HashAlgorithm::Sha1 => {
                stream_digest::<Sha1>(source, uppercase, &is_cancelled, on_progress)
            }
            HashAlgorithm::Sha256 => {
                stream_digest::<Sha256>(source, uppercase, &is_cancelled, on_progress)
            }
            HashAlgorithm::Sha384 => {
                stream_digest::<Sha384>(source, uppercase, &is_cancelled, on_progress)
            }
            HashAlgorithm::Sha512 => {
                stream_digest::<Sha512>(source, uppercase, &is_cancelled, on_progress)
            }
        },
        Some(key) => match algorithm {
            HashAlgorithm::Md5 => stream_mac(
                Hmac::<Md5>::new_from_slice(key).unwrap(),
                source,
                uppercase,
                &is_cancelled,
                on_progress,
            ),
            HashAlgorithm::Sha1 => stream_mac(
                Hmac::<Sha1>::new_from_slice(key).unwrap(),
                source,
                uppercase,
                &is_cancelled,
                on_progress,
            ),
            HashAlgorithm::Sha256 => stream_mac(
                Hmac::<Sha256>::new_from_slice(key).unwrap(),
                source,
                uppercase,
                &is_cancelled,
                on_progress,
            ),
            HashAlgorithm::Sha384 => stream_mac(
                Hmac::<Sha384>::new_from_slice(key).unwrap(),
                source,
                uppercase,
                &is_cancelled,
                on_progress,
            ),
            HashAlgorithm::Sha512 => stream_mac(
                Hmac::<Sha512>::new_from_slice(key).unwrap(),
                source,
                uppercase,
                &is_cancelled,
                on_progress,
            ),
        },
    }
}

pub fn checksum_matches(actual: &str, expected: &str) -> bool {
    actual.eq_ignore_ascii_case(expected.trim())
}

/// Existing file → read text and trim; otherwise treat `expected` as a literal.
pub fn resolve_checksum_expected(expected: &str) -> String {
    let trimmed = expected.trim();
    let path = Path::new(trimmed);
    if path.is_file() {
        fs::read_to_string(path)
            .map(|contents| contents.trim().to_string())
            .unwrap_or_else(|_| trimmed.to_string())
    } else {
        trimmed.to_string()
    }
}

pub fn checksum_matches_input(actual: &str, expected: &str) -> bool {
    checksum_matches(actual, &resolve_checksum_expected(expected))
}

fn stream_digest<D: Digest>(
    mut source: impl ByteSource,
    uppercase: bool,
    is_cancelled: &impl Fn() -> bool,
    mut on_progress: impl FnMut(HashProgress),
) -> Result<String, HashError> {
    let mut hasher = D::new();
    pump(&mut source, is_cancelled, &mut on_progress, |chunk| {
        hasher.update(chunk);
    })?;
    Ok(format_hex(hasher.finalize().as_ref(), uppercase))
}

fn stream_mac(
    mut mac: impl Mac,
    mut source: impl ByteSource,
    uppercase: bool,
    is_cancelled: &impl Fn() -> bool,
    mut on_progress: impl FnMut(HashProgress),
) -> Result<String, HashError> {
    pump(&mut source, is_cancelled, &mut on_progress, |chunk| {
        mac.update(chunk);
    })?;
    Ok(format_hex(mac.finalize().into_bytes().as_ref(), uppercase))
}

fn pump(
    source: &mut impl ByteSource,
    is_cancelled: &impl Fn() -> bool,
    on_progress: &mut impl FnMut(HashProgress),
    mut update: impl FnMut(&[u8]),
) -> Result<(), HashError> {
    let total_bytes = source.total_len();
    let mut bytes_read = 0u64;
    let mut buf = [0u8; CHUNK_SIZE];
    loop {
        if is_cancelled() {
            return Err(HashError::Cancelled);
        }
        let n = source.read_chunk(&mut buf)?;
        if n == 0 {
            break;
        }
        if is_cancelled() {
            return Err(HashError::Cancelled);
        }
        update(&buf[..n]);
        bytes_read += n as u64;
        on_progress(HashProgress {
            bytes_read,
            total_bytes,
        });
    }
    if is_cancelled() {
        Err(HashError::Cancelled)
    } else {
        Ok(())
    }
}

fn format_hex(digest: &[u8], uppercase: bool) -> String {
    if uppercase {
        hex::encode_upper(digest)
    } else {
        hex::encode(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD5_EMPTY: &str = "d41d8cd98f00b204e9800998ecf8427e";
    /// RFC 1321 MD5("abc")
    const MD5_ABC: &str = "900150983cd24fb0d6963f7d28e17f72";
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const HMAC_SHA256_ABC_KEY: &str =
        "9c196e32dc0175f86f4b1cb89289d6619de6bee699e4c378e68309ed97a1a6ab";

    #[test]
    fn md5_of_empty_string() {
        let got = compute_hash("", HashAlgorithm::Md5, None, false, false).unwrap();
        assert_eq!(got, MD5_EMPTY);
        assert_eq!(got.len(), 32);
        assert!(got.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(got, got.to_ascii_lowercase());
    }

    #[test]
    fn sha256_of_abc() {
        let got = compute_hash("abc", HashAlgorithm::Sha256, None, false, false).unwrap();
        assert_eq!(got, SHA256_ABC);
        assert_eq!(got.len(), 64);
    }

    #[test]
    fn hmac_sha256_of_abc_with_key() {
        let got = compute_hash("abc", HashAlgorithm::Sha256, Some("key"), false, false).unwrap();
        assert_eq!(got, HMAC_SHA256_ABC_KEY);
        assert_eq!(got.len(), 64);
        assert!(got.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    }

    #[test]
    fn uppercase_hex() {
        let got = compute_hash("", HashAlgorithm::Md5, None, true, false).unwrap();
        assert_eq!(got, MD5_EMPTY.to_ascii_uppercase());
        assert_eq!(got, got.to_ascii_uppercase());
    }

    #[test]
    fn compare_is_case_insensitive() {
        assert!(checksum_matches(MD5_EMPTY, &MD5_EMPTY.to_ascii_uppercase()));
        assert!(!checksum_matches(MD5_EMPTY, "deadbeef"));
    }

    #[test]
    fn hashes_existing_file_bytes() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        fs::write(temp.path(), b"").unwrap();
        let got = compute_hash(
            temp.path().to_str().unwrap(),
            HashAlgorithm::Md5,
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(got, MD5_EMPTY);
    }

    #[test]
    fn missing_file_with_as_file_errors_without_contents() {
        let secret = "this-must-not-appear-in-errors-xyz";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("no-such-file.bin");
        let err = compute_hash(
            path.to_str().unwrap(),
            HashAlgorithm::Md5,
            None,
            false,
            true,
        )
        .unwrap_err();
        assert_eq!(err, HashError::FileRead);
        let message = err.to_string();
        assert!(!message.contains(secret));
        assert!(!message.contains("this-must-not-appear"));
        assert_eq!(message, "无法读取文件");
    }

    #[test]
    fn algorithm_serde_uses_pascal_case() {
        assert!(serde_json::from_str::<HashAlgorithm>(r#""md5""#).is_err());
        assert_eq!(
            serde_json::from_str::<HashAlgorithm>(r#""Md5""#).unwrap(),
            HashAlgorithm::Md5
        );
        assert_eq!(
            serde_json::to_string(&HashAlgorithm::Sha256).unwrap(),
            r#""Sha256""#
        );
    }

    #[test]
    fn checksum_file_contents_match_not_filename() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        fs::write(temp.path(), format!("\t{MD5_ABC}\r\n")).unwrap();
        let path = temp.path().to_str().unwrap();
        assert_ne!(path, MD5_ABC);
        assert!(
            !checksum_matches(MD5_ABC, path),
            "raw compare must use the path string, not file contents"
        );
        assert_eq!(resolve_checksum_expected(path), MD5_ABC);
        assert!(checksum_matches_input(MD5_ABC, path));
        assert!(checksum_matches_input(&MD5_ABC.to_ascii_uppercase(), path));
    }

    #[test]
    fn checksum_literal_hex_still_matches() {
        assert!(checksum_matches_input(MD5_ABC, MD5_ABC));
        assert!(checksum_matches_input(
            MD5_ABC,
            &format!("  {}  ", MD5_ABC.to_ascii_uppercase())
        ));
        assert!(!checksum_matches_input(MD5_ABC, "deadbeef"));
    }

    #[test]
    fn missing_checksum_path_is_literal_and_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-digest.txt");
        let path = missing.to_str().unwrap();
        assert!(!Path::new(path).is_file());
        assert_eq!(resolve_checksum_expected(path), path);
        assert!(!checksum_matches_input(MD5_ABC, path));
    }
}
