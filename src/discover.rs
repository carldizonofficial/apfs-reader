//! Finds the APFS volumes on this PC, and opens one of them.
use crate::{btree::Container, partition, source::Source, volume::Volume};
use anyhow::{Context, Result};
use std::{path::PathBuf, rc::Rc};

const MAX_DISKS: u32 = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Disk(u32),
    Image(PathBuf),
}

impl Place {
    fn open(&self) -> Result<Source> {
        match self {
            Place::Disk(n) => Source::open_disk(*n),
            Place::Image(p) => Source::open_image(p),
        }
    }
}

/// Enough to open a volume again later, from any thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub place: Place,
    offset: u64,
    pub uuid: [u8; 16],
}

#[derive(Clone, Debug)]
pub struct Found {
    pub target: Target,
    /// The disk's model, or the image's path.
    pub disk: String,
    pub disk_size: u64,
    pub name: String,
    pub files: u64,
    pub folders: u64,
    pub encrypted: bool,
    /// Why the volume cannot be read, if it cannot.
    pub problem: Option<String>,
}

#[derive(Default)]
pub struct Scan {
    pub found: Vec<Found>,
    /// APFS areas that could not be read at all: disk, then reason.
    pub broken: Vec<(String, anyhow::Error)>,
    /// Why some disk could not be opened, if any was refused.
    pub denied: Option<anyhow::Error>,
    pub disks: usize,
}

/// Looks in one place, or on every disk.
pub fn scan(only: Option<&Place>) -> Result<Scan> {
    let mut s = Scan::default();
    let places = match only {
        Some(p) => vec![p.clone()],
        None => (0..MAX_DISKS).map(Place::Disk).collect(),
    };
    for place in places {
        let src = match place.open() {
            Ok(x) => Rc::new(x),
            Err(e) if only.is_some() => return Err(e),
            Err(e) => {
                let code = e
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error());
                if code != Some(2) {
                    s.denied = Some(e);
                }
                continue;
            }
        };
        s.disks += 1;
        for offset in partition::find(&src) {
            let c = match Container::open(src.clone(), offset) {
                Ok(c) => Rc::new(c),
                Err(e) => {
                    s.broken.push((src.label.clone(), e));
                    continue;
                }
            };
            for v in Volume::all(&c) {
                match v {
                    Err(e) => s.broken.push((src.label.clone(), e)),
                    Ok(v) => s.found.push(Found {
                        target: Target {
                            place: place.clone(),
                            offset,
                            uuid: v.uuid,
                        },
                        disk: src.label.clone(),
                        disk_size: src.size,
                        problem: v.check_readable().err().map(|e| format!("{e:#}")),
                        encrypted: v.encrypted,
                        name: v.name,
                        files: v.files,
                        folders: v.folders,
                    }),
                }
            }
        }
    }
    Ok(s)
}

pub fn open(t: &Target) -> Result<Volume> {
    let c = Rc::new(Container::open(Rc::new(t.place.open()?), t.offset)?);
    let v = Volume::all(&c)
        .into_iter()
        .flatten()
        .find(|v| v.uuid == t.uuid)
        .context("the drive has changed; refresh and try again")?;
    v.check_readable()?;
    Ok(v)
}
