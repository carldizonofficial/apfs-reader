//! A volume's folders, files and file contents.
use crate::{btree::*, bytes::*, decmpfs};
use anyhow::{bail, Context, Result};
use std::{io::Write, rc::Rc};
use unicode_normalization::UnicodeNormalization;

pub const ROOT: u64 = 2;
const T_INODE: u8 = 3;
const T_XATTR: u8 = 4;
const T_EXTENT: u8 = 8;
const T_DIR: u8 = 9;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub ino: u64,
    pub kind: Kind,
}

pub struct Inode {
    pub ino: u64,
    pub kind: Kind,
    /// Nanoseconds since 1970.
    pub mtime: u64,
    pub created: u64,
    pub accessed: u64,
    pub size: u64,
    data_id: u64,
    compressed: bool,
}

struct Extent {
    logical: u64,
    len: u64,
    block: u64,
}

/// A run of bytes on disk: a file's data or a large attribute.
pub struct Stream {
    c: Rc<Container>,
    extents: Vec<Extent>,
    pub size: u64,
}

impl Stream {
    pub fn read_at(&self, buf: &mut [u8], off: u64) -> Result<()> {
        if off
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > self.size)
        {
            bail!("read past the end of the file");
        }
        buf.fill(0); // Anything no extent covers is a hole, which reads as zeros.
        let end = off + buf.len() as u64;
        let first = self
            .extents
            .partition_point(|e| e.logical.saturating_add(e.len) <= off);
        for e in &self.extents[first..] {
            if e.logical >= end {
                break;
            }
            if e.block == 0 {
                continue;
            }
            let from = off.max(e.logical);
            let to = end.min(e.logical.saturating_add(e.len));
            let dst = &mut buf[(from - off) as usize..(to - off) as usize];
            self.c.read_data(e.block, from - e.logical, dst)?;
        }
        Ok(())
    }
}

enum Xattr {
    Inline(Vec<u8>),
    Stream(Stream),
}

pub struct Volume {
    c: Rc<Container>,
    pub name: String,
    pub uuid: [u8; 16],
    pub encrypted: bool,
    pub files: u64,
    pub folders: u64,
    pub case_sensitive: bool,
    /// Bytes this volume uses, and the size of the container it shares.
    pub used: u64,
    pub capacity: u64,
    sealed: bool,
    hashed_names: bool,
    tree: Tree,
}

impl Volume {
    pub fn all(c: &Rc<Container>) -> Vec<Result<Volume>> {
        c.volume_blocks()
            .into_iter()
            .map(|b| Self::parse(c, &b?))
            .collect()
    }

    fn parse(c: &Rc<Container>, b: &[u8]) -> Result<Volume> {
        let incompat = u64le(b, 56)?;
        let omap_root = c.omap_tree(u64le(b, 128)?)?;
        Ok(Volume {
            c: c.clone(),
            name: name(slice(b, 704, 256)?),
            uuid: slice(b, 240, 16)?.try_into()?,
            encrypted: u64le(b, 264)? & 1 == 0,
            files: u64le(b, 184)?,
            folders: u64le(b, 192)?,
            case_sensitive: incompat & 1 == 0,
            used: u64le(b, 88)?.saturating_mul(c.block_size as u64),
            capacity: c.block_count.saturating_mul(c.block_size as u64),
            sealed: incompat & 0x20 != 0,
            hashed_names: incompat & 0x9 != 0,
            tree: c.catalog(u64le(b, 136)?, u32le(b, 116)?, omap_root),
        })
    }

    pub fn check_readable(&self) -> Result<()> {
        if self.encrypted {
            bail!(
                "volume \"{}\" is encrypted, which this version cannot read yet",
                self.name
            );
        }
        if self.sealed {
            bail!(
                "volume \"{}\" is a sealed macOS system volume, which is not supported",
                self.name
            );
        }
        Ok(())
    }

    pub fn list(&self, dir: u64) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        self.c.records(&self.tree, dir, T_DIR, &mut |k, v| {
            let raw = if self.hashed_names {
                slice(k, 12, (u32le(k, 8)? & 0x3FF) as usize)?
            } else {
                slice(k, 10, u16le(k, 8)? as usize)?
            };
            let kind = match u16le(v, 16)? & 0xF {
                4 => Kind::Dir,
                8 => Kind::File,
                10 => Kind::Symlink,
                _ => Kind::Other,
            };
            out.push(Entry {
                name: name(raw),
                ino: u64le(v, 0)?,
                kind,
            });
            Ok(())
        })?;
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Finds a path such as `/Photos/2024`. Exact spelling wins, then a match
    /// that ignores case and accent encoding.
    pub fn find(&self, path: &str) -> Result<Entry> {
        let fold = |s: &str| {
            s.nfd()
                .collect::<String>()
                .to_lowercase()
                .nfd()
                .collect::<String>()
        };
        let mut at = Entry {
            name: String::new(),
            ino: ROOT,
            kind: Kind::Dir,
        };
        for part in path
            .split(['/', '\\'])
            .filter(|p| !p.is_empty() && *p != ".")
        {
            if at.kind != Kind::Dir {
                bail!("\"{}\" is not a folder", at.name);
            }
            let list = self.list(at.ino)?;
            let want = fold(part);
            at = list
                .iter()
                .find(|e| e.name == part)
                .or_else(|| list.iter().find(|e| fold(&e.name) == want))
                .with_context(|| {
                    format!("\"{part}\" was not found on the drive (looking for {path})")
                })?
                .clone();
        }
        Ok(at)
    }

    pub fn inode(&self, ino: u64) -> Result<Inode> {
        let mut found = None;
        self.c.records(&self.tree, ino, T_INODE, &mut |_, v| {
            let mut size = 0;
            if v.len() >= 96 {
                let count = u16le(v, 92)? as usize;
                let mut at = 96 + count * 4;
                for i in 0..count {
                    let t = slice(v, 96 + i * 4, 4)?;
                    let len = u16le(t, 2)? as usize;
                    if t[0] == 8 {
                        size = u64le(v, at)?;
                    }
                    at += len.next_multiple_of(8);
                }
            }
            found = Some(Inode {
                ino,
                kind: match u16le(v, 80)? & 0xF000 {
                    0x4000 => Kind::Dir,
                    0x8000 => Kind::File,
                    0xA000 => Kind::Symlink,
                    _ => Kind::Other,
                },
                mtime: u64le(v, 24)?,
                created: u64le(v, 16)?,
                accessed: u64le(v, 40)?,
                size,
                data_id: u64le(v, 8)?,
                compressed: u32le(v, 68)? & 0x20 != 0,
            });
            Ok(())
        })?;
        let mut n = found.with_context(|| format!("file record {ino} is missing"))?;
        if n.compressed {
            // The real length is in the compression header.
            match self.xattr(ino, "com.apple.decmpfs")? {
                Some(Xattr::Inline(h)) => n.size = decmpfs::Header::parse(&h)?.size,
                Some(Xattr::Stream(s)) => {
                    let mut h = [0; 16];
                    s.read_at(&mut h, 0)?;
                    n.size = decmpfs::Header::parse(&h)?.size;
                }
                None => n.compressed = false,
            }
        }
        Ok(n)
    }

    fn stream(&self, id: u64, size: u64) -> Result<Stream> {
        let mut extents: Vec<Extent> = Vec::new();
        self.c.records(&self.tree, id, T_EXTENT, &mut |k, v| {
            let e = Extent {
                logical: u64le(k, 8)?,
                len: u64le(v, 0)? & 0x00FF_FFFF_FFFF_FFFF,
                block: u64le(v, 8)?,
            };
            if extents
                .last()
                .is_some_and(|p| p.logical.saturating_add(p.len) > e.logical)
            {
                bail!("damaged file layout (overlapping extents)");
            }
            extents.push(e);
            Ok(())
        })?;
        if size > 0 && extents.is_empty() {
            bail!("the file has a size but no data records");
        }
        // Real sparse files record their holes. A size that is bigger than the
        // whole drive and that no record accounts for is damage, and would
        // otherwise copy endless zeros.
        let covered = extents
            .last()
            .map_or(0, |e| e.logical.saturating_add(e.len));
        if size > covered && size > self.c.block_count.saturating_mul(self.c.block_size as u64) {
            bail!("damaged file (its recorded size is impossible)");
        }
        Ok(Stream {
            c: self.c.clone(),
            extents,
            size,
        })
    }

    fn xattr(&self, ino: u64, want: &str) -> Result<Option<Xattr>> {
        let mut found = None;
        self.c.records(&self.tree, ino, T_XATTR, &mut |k, v| {
            if name(slice(k, 10, u16le(k, 8)? as usize)?) == want {
                let data = slice(v, 4, u16le(v, 2)? as usize)?;
                found = Some((u16le(v, 0)?, data.to_vec()));
            }
            Ok(())
        })?;
        Ok(match found {
            None => None,
            Some((flags, d)) if flags & 1 != 0 => {
                Some(Xattr::Stream(self.stream(u64le(&d, 0)?, u64le(&d, 8)?)?))
            }
            Some((_, d)) => Some(Xattr::Inline(d)),
        })
    }

    pub fn symlink_target(&self, ino: u64) -> Result<String> {
        match self.xattr(ino, "com.apple.fs.symlink")? {
            Some(Xattr::Inline(d)) => Ok(name(&d)),
            _ => bail!("symlink has no target"),
        }
    }

    /// Opens a file for reading at any position.
    pub fn open_file(&self, n: &Inode) -> Result<Reader> {
        if !n.compressed {
            return Ok(Reader::Plain(self.stream(n.data_id, n.size)?));
        }
        let head = match self.xattr(n.ino, "com.apple.decmpfs")? {
            Some(Xattr::Inline(d)) => d,
            Some(Xattr::Stream(s)) => {
                if s.size > 1 << 24 {
                    bail!("damaged compressed file");
                }
                let mut d = vec![0; s.size as usize];
                s.read_at(&mut d, 0)?;
                d
            }
            None => bail!("compression header is missing"),
        };
        let fork = match self.xattr(n.ino, "com.apple.ResourceFork")? {
            Some(Xattr::Stream(s)) => Some(decmpfs::Fork::Disk(s)),
            Some(Xattr::Inline(d)) => Some(decmpfs::Fork::Memory(d)),
            None => None,
        };
        let unpacker = decmpfs::Unpacker::new(head, fork)?;
        Ok(Reader::Packed {
            unpacker,
            last: None,
        })
    }

    /// Writes a file's full contents to `out`, returning the number of bytes.
    pub fn read_file(&self, n: &Inode, out: &mut dyn Write) -> Result<u64> {
        if n.size == 0 {
            return Ok(0);
        }
        let mut r = self.open_file(n)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut off = 0;
        while off < n.size {
            let len = (n.size - off).min(buf.len() as u64) as usize;
            r.read_at(&mut buf[..len], off)?;
            out.write_all(&buf[..len])?;
            off += len as u64;
        }
        Ok(off)
    }
}

pub enum Reader {
    Plain(Stream),
    Packed {
        unpacker: decmpfs::Unpacker,
        last: Option<(u64, Vec<u8>)>,
    },
}

impl Reader {
    pub fn read_at(&mut self, buf: &mut [u8], off: u64) -> Result<()> {
        let (unpacker, last) = match self {
            Reader::Plain(s) => return s.read_at(buf, off),
            Reader::Packed { unpacker, last } => (unpacker, last),
        };
        if off
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > unpacker.size)
        {
            bail!("read past the end of the file");
        }
        let mut done = 0;
        while done < buf.len() {
            let at = off + done as u64;
            let i = at / unpacker.block;
            if last.as_ref().is_none_or(|l| l.0 != i) {
                *last = Some((i, unpacker.read_block(i)?));
            }
            let data = &last.as_ref().unwrap().1[(at % unpacker.block) as usize..];
            let n = data.len().min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&data[..n]);
            done += n;
        }
        Ok(())
    }
}
