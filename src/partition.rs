//! Finds APFS containers on a disk or in an image.
use crate::{bytes::*, source::Source};
use anyhow::Result;

fn is_container(src: &Source, off: u64) -> bool {
    src.read_vec(off, 36).is_ok_and(|b| &b[32..36] == b"NXSB")
}

/// Byte offsets of every APFS container found.
pub fn find(src: &Source) -> Vec<u64> {
    if is_container(src, 0) {
        return vec![0];
    }
    let mut out = Vec::new();
    for sector in [512u64, 4096] {
        // Primary table, then the backup in the last sector.
        for header in [sector, src.size.saturating_sub(sector)] {
            if let Ok(list) = gpt(src, header, sector) {
                out.extend(list);
            }
        }
        if let Ok(list) = mbr(src, sector) {
            out.extend(list);
        }
    }
    // Where macOS normally puts the container (straight away, or after a 200 MB
    // EFI partition). Helps if the partition table has been wiped.
    out.extend([40 * 512, 409_640 * 512, 6 * 4096, 76_806 * 4096]);
    out.sort_unstable();
    out.dedup();
    out.retain(|o| is_container(src, *o));
    out
}

fn gpt(src: &Source, header: u64, sector: u64) -> Result<Vec<u64>> {
    let h = src.read_vec(header, 512)?;
    if &h[..8] != b"EFI PART" {
        return Ok(vec![]);
    }
    let table = u64le(&h, 72)?;
    let count = u32le(&h, 80)?.min(1024) as usize;
    let size = (u32le(&h, 84)? as usize).clamp(128, 4096);
    let entries = src.read_vec(table.saturating_mul(sector), count * size)?;
    let mut out = Vec::new();
    for e in entries.chunks_exact(size) {
        if e[..16].iter().any(|b| *b != 0) {
            out.push(u64le(e, 32)?.saturating_mul(sector));
        }
    }
    Ok(out)
}

fn mbr(src: &Source, sector: u64) -> Result<Vec<u64>> {
    let b = src.read_vec(0, 512)?;
    if b[510..512] != [0x55, 0xAA] {
        return Ok(vec![]);
    }
    (0..4)
        .map(|i| Ok(u32le(&b, 446 + i * 16 + 8)? as u64 * sector))
        .collect()
}
