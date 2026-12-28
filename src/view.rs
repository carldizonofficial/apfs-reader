//! The volume as Windows should see it: Windows-safe names, looked up without
//! regard to case, and handles for open files. Links and special files are left
//! out, since a link to a parent folder would make programs loop.
use crate::{
    copy::unique_name,
    volume::{Entry, Inode, Kind, Reader, Volume, ROOT},
};
use anyhow::{Context, Result};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

pub struct Folder {
    pub items: Vec<(String, Entry)>,
    index: HashMap<String, usize>,
}

impl Folder {
    pub fn position(&self, name: &str) -> Option<usize> {
        self.index.get(&name.to_lowercase()).copied()
    }
}

pub struct Handle {
    pub entry: Entry,
    pub node: Inode,
    reader: Option<Reader>,
}

pub enum Lookup {
    Found(Entry),
    NoFile,
    NoFolder,
}

pub struct View {
    pub vol: Volume,
    folders: HashMap<u64, Rc<Folder>>,
    cached_items: usize,
    handles: HashMap<u64, Handle>,
    next: u64,
}

impl View {
    pub fn new(vol: Volume) -> Self {
        Self {
            vol,
            folders: HashMap::new(),
            cached_items: 0,
            handles: HashMap::new(),
            next: 1,
        }
    }

    pub fn folder(&mut self, ino: u64) -> Result<Rc<Folder>> {
        if let Some(f) = self.folders.get(&ino) {
            return Ok(f.clone());
        }
        let mut used = HashSet::new();
        let mut f = Folder {
            items: vec![],
            index: HashMap::new(),
        };
        for e in self.vol.list(ino)? {
            if !matches!(e.kind, Kind::Dir | Kind::File) {
                continue;
            }
            let name = unique_name(&e, &mut used);
            if name.encode_utf16().count() > 255 {
                continue; // Longer than Windows can show.
            }
            f.index.insert(name.to_lowercase(), f.items.len());
            f.items.push((name, e));
        }
        if self.cached_items > 500_000 {
            self.folders.clear();
            self.cached_items = 0;
        }
        self.cached_items += f.items.len() + 1;
        let f = Rc::new(f);
        self.folders.insert(ino, f.clone());
        Ok(f)
    }

    /// Looks up a path such as `\Photos\2024`.
    pub fn lookup(&mut self, path: &str) -> Result<Lookup> {
        let mut at = Entry {
            name: String::new(),
            ino: ROOT,
            kind: Kind::Dir,
        };
        let mut parts = path.split('\\').filter(|p| !p.is_empty()).peekable();
        while let Some(part) = parts.next() {
            if at.kind != Kind::Dir {
                return Ok(Lookup::NoFolder);
            }
            let f = self.folder(at.ino)?;
            match f.position(part) {
                Some(i) => at = f.items[i].1.clone(),
                None if parts.peek().is_some() => return Ok(Lookup::NoFolder),
                None => return Ok(Lookup::NoFile),
            }
        }
        Ok(Lookup::Found(at))
    }

    pub fn open(&mut self, entry: Entry) -> Result<u64> {
        let node = self.vol.inode(entry.ino)?;
        let id = self.next;
        self.next += 1;
        self.handles.insert(
            id,
            Handle {
                entry,
                node,
                reader: None,
            },
        );
        Ok(id)
    }

    pub fn handle(&self, id: u64) -> Result<&Handle> {
        self.handles.get(&id).context("unknown file handle")
    }

    pub fn close(&mut self, id: u64) {
        self.handles.remove(&id);
    }

    /// Reads up to the end of the file. Returns 0 at or past the end.
    pub fn read(&mut self, id: u64, off: u64, buf: &mut [u8]) -> Result<usize> {
        let h = self.handles.get_mut(&id).context("unknown file handle")?;
        let n = h.node.size.saturating_sub(off).min(buf.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        if h.reader.is_none() {
            h.reader = Some(self.vol.open_file(&h.node)?);
        }
        h.reader.as_mut().unwrap().read_at(&mut buf[..n], off)?;
        Ok(n)
    }
}
