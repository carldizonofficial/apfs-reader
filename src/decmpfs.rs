//! macOS transparent file compression.
//!
//! Small files are held in the com.apple.decmpfs attribute (odd method
//! numbers). Larger ones are split into 64 KB blocks in the resource fork (even).
use crate::{bytes::*, volume::Stream};
use anyhow::{bail, Context, Result};
use std::io::{Read, Write};

const BLOCK: u64 = 0x10000;

pub struct Header {
    method: u32,
    pub size: u64,
}

impl Header {
    pub fn parse(b: &[u8]) -> Result<Self> {
        if slice(b, 0, 4)? != b"fpmc" {
            bail!("unknown compression header");
        }
        Ok(Self {
            method: u32le(b, 4)?,
            size: u64le(b, 8)?,
        })
    }
}

pub enum Fork {
    Disk(Stream),
    Memory(Vec<u8>),
}

impl Fork {
    fn read(&self, off: u64, len: usize) -> Result<Vec<u8>> {
        match self {
            Fork::Memory(d) => Ok(slice(d, usize::try_from(off)?, len)?.to_vec()),
            Fork::Disk(s) => {
                if len as u64 > s.size {
                    bail!("damaged compressed file");
                }
                let mut b = vec![0; len];
                s.read_at(&mut b, off)?;
                Ok(b)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Codec {
    Zlib,
    Lzvn,
    Plain,
    Lzfse,
}

fn codec(method: u32) -> Result<Codec> {
    Ok(match method {
        3 | 4 => Codec::Zlib,
        7 | 8 => Codec::Lzvn,
        9 | 10 => Codec::Plain,
        11 | 12 => Codec::Lzfse,
        13 | 14 => bail!("this file uses LZBITMAP compression, which is not supported yet"),
        m => bail!("unknown compression method {m}"),
    })
}

fn unpack(c: Codec, src: &[u8], want: usize) -> Result<Vec<u8>> {
    let first = *src.first().context("empty compressed block")?;
    let mut out = Vec::with_capacity(want.min(1 << 20));
    // A marker byte that no compressed stream starts with means "stored as is".
    let stored = match c {
        Codec::Zlib => first & 0x0F == 0x0F,
        Codec::Lzvn => first == 0x06,
        Codec::Plain => true,
        Codec::Lzfse => first != b'b',
    };
    if stored {
        out.extend_from_slice(&src[1..]);
    } else {
        match c {
            Codec::Zlib => {
                flate2::read::ZlibDecoder::new(src)
                    .take(want as u64 + 1)
                    .read_to_end(&mut out)?;
            }
            Codec::Lzfse => lzfse(src, want, &mut out)?,
            Codec::Lzvn => {
                // Wrap the bare LZVN stream in the block header the decoder expects.
                let mut f = Vec::with_capacity(src.len() + 16);
                f.extend_from_slice(b"bvxn");
                f.extend_from_slice(&(want as u32).to_le_bytes());
                f.extend_from_slice(&(src.len() as u32).to_le_bytes());
                f.extend_from_slice(src);
                f.extend_from_slice(b"bvx$");
                lzfse(&f, want, &mut out)?;
            }
            Codec::Plain => unreachable!(),
        }
    }
    if out.len() != want {
        bail!(
            "compressed data unpacked to {} bytes, expected {want}",
            out.len()
        );
    }
    Ok(out)
}

/// Collects output, refusing to grow past the expected size.
struct Capped<'a> {
    out: &'a mut Vec<u8>,
    max: usize,
}

impl Write for Capped<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.out.len() + b.len() > self.max {
            return Err(std::io::Error::other("unpacks to more than expected"));
        }
        self.out.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn lzfse(mut src: &[u8], want: usize, out: &mut Vec<u8>) -> Result<()> {
    lzfse_rust::LzfseRingDecoder::default()
        .decode(&mut src, &mut Capped { out, max: want })
        .map_err(|e| anyhow::anyhow!("damaged compressed data: {e}"))?;
    Ok(())
}

/// Random access to a compressed file, one block at a time.
pub struct Unpacker {
    codec: Codec,
    pub size: u64,
    /// Unpacked size of every block except perhaps the last.
    pub block: u64,
    data: Packed,
}

enum Packed {
    Inline(Vec<u8>),
    Blocks { fork: Fork, table: Vec<(u64, u32)> },
}

impl Unpacker {
    pub fn new(head: Vec<u8>, fork: Option<Fork>) -> Result<Self> {
        let h = Header::parse(&head)?;
        let codec = codec(h.method)?;
        if h.size == 0 || h.method % 2 == 1 {
            if h.size > 1 << 24 {
                bail!("damaged compressed file");
            }
            let data = Packed::Inline(head[16..].to_vec());
            return Ok(Self {
                codec,
                size: h.size,
                block: h.size.max(1),
                data,
            });
        }
        let fork = fork.context("compressed data is missing")?;
        let blocks = h.size.div_ceil(BLOCK);
        if blocks > 1 << 24 {
            bail!("damaged compressed file");
        }
        let n = blocks as usize;
        // (offset, length) of every block.
        let table: Vec<(u64, u32)> = if h.method == 4 {
            let base = u32be(&fork.read(0, 4)?, 0)? as u64 + 4;
            if (u32le(&fork.read(base, 4)?, 0)? as usize) < n {
                bail!("damaged compressed file (block table)");
            }
            let t = fork.read(base + 4, n * 8)?;
            (0..n)
                .map(|i| Ok((base + u32le(&t, i * 8)? as u64, u32le(&t, i * 8 + 4)?)))
                .collect::<Result<_>>()?
        } else {
            let t = fork.read(0, (n + 1) * 4)?;
            (0..n)
                .map(|i| {
                    let (a, b) = (u32le(&t, i * 4)?, u32le(&t, i * 4 + 4)?);
                    Ok((
                        a as u64,
                        b.checked_sub(a)
                            .context("damaged compressed file (block table)")?,
                    ))
                })
                .collect::<Result<_>>()?
        };
        Ok(Self {
            codec,
            size: h.size,
            block: BLOCK,
            data: Packed::Blocks { fork, table },
        })
    }

    pub fn read_block(&self, i: u64) -> Result<Vec<u8>> {
        let left = i
            .checked_mul(self.block)
            .and_then(|o| self.size.checked_sub(o));
        let want = left
            .context("read past the end of the file")?
            .min(self.block) as usize;
        match &self.data {
            Packed::Inline(d) => unpack(self.codec, d, want),
            Packed::Blocks { fork, table } => {
                let (off, len) = *table
                    .get(i as usize)
                    .context("read past the end of the file")?;
                if len as u64 > 8 * BLOCK {
                    bail!("damaged compressed file (block size)");
                }
                unpack(self.codec, &fork.read(off, len as usize)?, want)
                    .with_context(|| format!("compressed block {i}"))
            }
        }
    }
}
