//! Bounds-checked little-endian reads. On-disk data is never trusted.
use anyhow::{Context, Result};

pub fn slice(b: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    at.checked_add(len)
        .and_then(|e| b.get(at..e))
        .context("damaged structure (out of bounds)")
}
pub fn u16le(b: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(slice(b, at, 2)?.try_into()?))
}
pub fn u32le(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(slice(b, at, 4)?.try_into()?))
}
pub fn u32be(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(slice(b, at, 4)?.try_into()?))
}
pub fn u64le(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(slice(b, at, 8)?.try_into()?))
}
/// A name as stored on disk: UTF-8, NUL-terminated.
pub fn name(b: &[u8]) -> String {
    let b = b.split(|c| *c == 0).next().unwrap_or(&[]);
    String::from_utf8_lossy(b).into_owned()
}
