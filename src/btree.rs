//! Containers, checksummed blocks, and B-tree walking.
use crate::{bytes::*, source::Source};
use anyhow::{bail, Context, Result};
use std::{cell::RefCell, collections::HashMap, ops::ControlFlow, rc::Rc};

const OBJ_PHYSICAL: u32 = 0x4000_0000;
const NODE_ROOT: u16 = 1;
const NODE_LEAF: u16 = 2;
const NODE_FIXED: u16 = 4;

/// Fletcher-64 as used by APFS over everything after the checksum field.
pub fn checksum_ok(b: &[u8]) -> bool {
    const M: u64 = 0xFFFF_FFFF;
    if b.len() < 32 {
        return false;
    }
    let (mut lo, mut hi) = (0u64, 0u64);
    for w in b[8..].chunks_exact(4) {
        lo = (lo + u32::from_le_bytes(w.try_into().unwrap()) as u64) % M;
        hi = (hi + lo) % M;
    }
    let c1 = M - (lo + hi) % M;
    let c2 = M - (lo + c1) % M;
    b[..8] == ((c2 << 32) | c1).to_le_bytes()
}

pub struct Node {
    data: Vec<u8>,
    flags: u16,
    level: u16,
    nkeys: usize,
    toc: usize,
    keys: usize,
    vals_end: usize,
}

impl Node {
    fn parse(data: Vec<u8>) -> Result<Self> {
        let flags = u16le(&data, 32)?;
        let toc = 56 + u16le(&data, 40)? as usize;
        let keys = toc + u16le(&data, 42)? as usize;
        let vals_end = data.len() - if flags & NODE_ROOT != 0 { 40 } else { 0 };
        let nkeys = u32le(&data, 36)? as usize;
        let level = u16le(&data, 34)?;
        let entry = if flags & NODE_FIXED != 0 { 4 } else { 8 };
        if keys > vals_end || nkeys > (vals_end - toc) / entry {
            bail!("damaged B-tree node");
        }
        if (flags & NODE_LEAF != 0) != (level == 0) {
            bail!("damaged B-tree node (level)");
        }
        Ok(Self {
            flags,
            level,
            nkeys,
            toc,
            keys,
            vals_end,
            data,
        })
    }

    fn leaf(&self) -> bool {
        self.level == 0
    }

    /// Fixed-size entries carry no length, so those slices run on to the end of
    /// their area and the caller reads just what it needs.
    fn entry(&self, i: usize) -> Result<(&[u8], &[u8])> {
        let d = &self.data;
        let (koff, klen, voff, vlen) = if self.flags & NODE_FIXED != 0 {
            let t = self.toc + i * 4;
            (u16le(d, t)?, None, u16le(d, t + 2)?, None)
        } else {
            let t = self.toc + i * 8;
            (
                u16le(d, t)?,
                Some(u16le(d, t + 2)?),
                u16le(d, t + 4)?,
                Some(u16le(d, t + 6)?),
            )
        };
        let area = &d[..self.vals_end];
        let kstart = self.keys + koff as usize;
        let key = match klen {
            Some(n) => slice(area, kstart, n as usize)?,
            None => area.get(kstart..).context("damaged B-tree key")?,
        };
        let val: &[u8] = if voff == 0xFFFF {
            &[]
        } else {
            let vstart = self
                .vals_end
                .checked_sub(voff as usize)
                .context("damaged B-tree value")?;
            match vlen {
                Some(n) => slice(area, vstart, n as usize)?,
                None => &area[vstart..],
            }
        };
        Ok((key, val))
    }
}

/// How a tree's node ids become block numbers.
#[derive(Clone, Copy)]
pub enum Addr {
    Physical,
    /// Through the object map whose tree root is at this block.
    Virtual {
        omap_root: u64,
    },
}

#[derive(Clone, Copy)]
pub struct Tree {
    pub root: u64,
    pub addr: Addr,
}

pub struct Container {
    src: Rc<Source>,
    base: u64,
    pub block_size: usize,
    pub block_count: u64,
    pub xid: u64,
    omap_root: u64,
    fs_oids: Vec<u64>,
    cache: RefCell<HashMap<u64, Rc<Node>>>,
}

impl Container {
    pub fn open(src: Rc<Source>, base: u64) -> Result<Self> {
        let first = src.read_vec(base, 4096)?;
        if &first[32..36] != b"NXSB" {
            bail!("not an APFS container");
        }
        let bs = u32le(&first, 36)? as usize;
        if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
            bail!("unsupported APFS block size {bs}");
        }
        let mut c = Self {
            src,
            base,
            block_size: bs,
            block_count: u64le(&first, 40)?,
            xid: 0,
            omap_root: 0,
            fs_oids: vec![],
            cache: RefCell::default(),
        };
        // Block 0 can be out of date. The current state is the newest intact
        // superblock in the checkpoint area.
        let mut cands = Vec::new();
        let block0 = c.raw_block(0)?;
        let count = u32le(&first, 104)? & 0x7FFF_FFFF;
        let desc = u64le(&first, 112)?;
        if desc >> 63 == 0 {
            for i in 0..count.min(65536) as u64 {
                if let Ok(b) = c.raw_block(desc.saturating_add(i)) {
                    if &b[32..36] == b"NXSB" && checksum_ok(&b) {
                        cands.push(b);
                    }
                }
            }
        }
        if checksum_ok(&block0) {
            cands.push(block0);
        }
        cands.sort_by_key(|b| std::cmp::Reverse(u64le(b, 16).unwrap_or(0)));
        let mut last = anyhow::anyhow!("no intact APFS superblock found");
        for sb in &cands {
            match c.adopt(sb) {
                Ok(()) => return Ok(c),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn adopt(&mut self, sb: &[u8]) -> Result<()> {
        if u64le(sb, 64)? & 0x100 != 0 {
            bail!("this is a Fusion Drive (two disks joined together), which is not supported");
        }
        self.xid = u64le(sb, 16)?;
        self.omap_root = self.omap_tree(u64le(sb, 160)?)?;
        self.fs_oids = (0..100)
            .map(|i| u64le(sb, 184 + i * 8))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .filter(|o| *o != 0)
            .collect();
        self.node(self.omap_root)?;
        for v in self.volume_blocks() {
            v?;
        }
        Ok(())
    }

    /// Follows an object map block to its tree root.
    pub fn omap_tree(&self, omap: u64) -> Result<u64> {
        let b = self.block(omap).context("object map")?;
        u64le(&b, 48)
    }

    pub fn volume_blocks(&self) -> Vec<Result<Vec<u8>>> {
        self.fs_oids
            .iter()
            .map(|oid| {
                let b = self.block(self.lookup(self.omap_root, *oid)?)?;
                if &b[32..36] != b"APSB" {
                    bail!("damaged volume superblock");
                }
                Ok(b)
            })
            .collect()
    }

    fn offset(&self, block: u64) -> Result<u64> {
        block
            .checked_mul(self.block_size as u64)
            .and_then(|o| o.checked_add(self.base))
            .context("block number out of range")
    }

    fn raw_block(&self, n: u64) -> Result<Vec<u8>> {
        self.src.read_vec(self.offset(n)?, self.block_size)
    }

    pub fn block(&self, n: u64) -> Result<Vec<u8>> {
        let b = self.raw_block(n)?;
        if !checksum_ok(&b) {
            bail!("checksum mismatch in block {n} (the drive may be damaged)");
        }
        Ok(b)
    }

    /// File contents. APFS keeps no checksum for these.
    pub fn read_data(&self, block: u64, skip: u64, buf: &mut [u8]) -> Result<()> {
        let off = self
            .offset(block)?
            .checked_add(skip)
            .context("offset overflow")?;
        self.src.read_at(buf, off)
    }

    fn node(&self, block: u64) -> Result<Rc<Node>> {
        if let Some(n) = self.cache.borrow().get(&block) {
            return Ok(n.clone());
        }
        let n = Rc::new(Node::parse(self.block(block)?)?);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= 8192 {
            cache.clear();
        }
        cache.insert(block, n.clone());
        Ok(n)
    }

    /// The newest version of `oid` that is no newer than the checkpoint in use.
    fn lookup(&self, omap_root: u64, oid: u64) -> Result<u64> {
        let want = (oid, self.xid);
        let mut n = self.node(omap_root)?;
        loop {
            let (mut lo, mut hi) = (0, n.nkeys);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let k = n.entry(mid)?.0;
                if (u64le(k, 0)?, u64le(k, 8)?) <= want {
                    lo = mid + 1
                } else {
                    hi = mid
                }
            }
            if lo == 0 {
                bail!("object {oid} is missing from the object map");
            }
            let (k, v) = n.entry(lo - 1)?;
            if n.leaf() {
                if u64le(k, 0)? != oid || u32le(v, 0)? & 1 != 0 {
                    bail!("object {oid} is missing from the object map");
                }
                return u64le(v, 8);
            }
            let child = self.node(u64le(v, 0)?)?;
            if child.level + 1 != n.level {
                bail!("damaged object map");
            }
            n = child;
        }
    }

    fn tree_node(&self, t: &Tree, oid: u64) -> Result<Rc<Node>> {
        match t.addr {
            Addr::Physical => self.node(oid),
            Addr::Virtual { omap_root } => self.node(self.lookup(omap_root, oid)?),
        }
    }

    /// Visits every record of one type belonging to one object, in key order.
    pub fn records(
        &self,
        t: &Tree,
        oid: u64,
        kind: u8,
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        let root = self.tree_node(t, t.root)?;
        self.walk(t, &root, (oid, kind), f).map(|_| ())
    }

    fn walk(
        &self,
        t: &Tree,
        n: &Node,
        want: (u64, u8),
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<()>,
    ) -> Result<ControlFlow<()>> {
        let key = |i: usize| -> Result<(u64, u8)> {
            let k = u64le(n.entry(i)?.0, 0)?;
            Ok((k & 0x0FFF_FFFF_FFFF_FFFF, (k >> 60) as u8))
        };
        let (mut lo, mut hi) = (0, n.nkeys);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if key(mid)? < want {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        // A match can begin inside the child before the first equal key.
        let start = if n.leaf() { lo } else { lo.saturating_sub(1) };
        for i in start..n.nkeys {
            if key(i)? > want {
                return Ok(ControlFlow::Break(()));
            }
            let (k, v) = n.entry(i)?;
            if n.leaf() {
                f(k, v)?;
            } else {
                let child = self.tree_node(t, u64le(v, 0)?)?;
                if child.level + 1 != n.level {
                    bail!("damaged B-tree");
                }
                if self.walk(t, &child, want, f)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    pub fn catalog(&self, root: u64, kind: u32, omap_root: u64) -> Tree {
        let addr = if kind & OBJ_PHYSICAL != 0 {
            Addr::Physical
        } else {
            Addr::Virtual { omap_root }
        };
        Tree { root, addr }
    }
}
