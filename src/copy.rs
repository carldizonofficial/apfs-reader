//! Copying files off the drive, onto a file system with Windows' naming rules.
use crate::volume::{Entry, Kind, Volume};
use anyhow::{bail, Context, Result};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};
use unicode_normalization::UnicodeNormalization;

/// Turns a Mac file name into one Windows accepts. It can never contain a path
/// separator or be `..`, so a copy cannot land outside its destination.
pub fn safe_name(mac: &str) -> String {
    // macOS often stores accents as separate characters; Windows expects them joined.
    let mut s: String = mac
        .nfc()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    let kept = s.trim_end_matches(['.', ' ']).len();
    let tail = s[kept..].chars().count();
    s.truncate(kept);
    s.extend(std::iter::repeat_n('_', tail));
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|r| {
            r.chars().count() == 1 && r.chars().all(|c| matches!(c, '1'..='9' | '¹' | '²' | '³'))
        })
    };
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
    {
        s.insert(0, '_');
    }
    if s.is_empty() {
        "_".into()
    } else {
        s
    }
}

/// A safe name not yet used in this folder. Two Mac names can become the same
/// Windows name, for example `a` and `A`.
pub fn unique_name(e: &Entry, used: &mut HashSet<String>) -> String {
    let base = safe_name(&e.name);
    let mut name = base.clone();
    let mut n = 2;
    while !used.insert(name.to_lowercase()) {
        let p = Path::new(&base);
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        name = match p.extension() {
            Some(x) if e.kind == Kind::File => format!("{stem} ({n}).{}", x.to_string_lossy()),
            _ => format!("{base} ({n})"),
        };
        n += 1;
    }
    name
}

#[derive(Default)]
pub struct Report {
    pub files: u64,
    pub bytes: u64,
    pub already: u64,
    pub renamed: Vec<(String, String)>,
    pub skipped: Vec<String>,
    pub failed: Vec<(String, String)>,
    /// Why copying ended before everything was tried.
    pub stopped: Option<String>,
}

/// Told the file name, a number of bytes, and whether they were just copied
/// (false means the file was already there).
pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, bool);

pub struct Copier<'a> {
    pub vol: &'a Volume,
    pub overwrite: bool,
    pub report: Report,
    pub progress: Progress<'a>,
    /// Set to true from another thread to stop.
    pub cancel: Option<&'a AtomicBool>,
    stack: Vec<u64>,
}

impl<'a> Copier<'a> {
    pub fn new(vol: &'a Volume, overwrite: bool, progress: Progress<'a>) -> Self {
        Self {
            vol,
            overwrite,
            report: Report::default(),
            progress,
            cancel: None,
            stack: vec![],
        }
    }

    /// Copies items from the Mac folder `parent` into the folder `dest`. The top
    /// of the drive has no name, so its contents go straight into `dest`.
    pub fn run(&mut self, items: &[Entry], parent: &str, dest: &Path) -> Result<()> {
        fs::create_dir_all(dest).with_context(|| format!("cannot create {}", dest.display()))?;
        // On Windows this gives a \\?\ path, which lifts the 260-character limit.
        let dest = fs::canonicalize(dest)?;
        let mut used = HashSet::new();
        for e in items {
            if e.name.is_empty() {
                self.folder(e.ino, "", &dest);
            } else {
                self.item(e, parent, &dest, &mut used);
            }
        }
        Ok(())
    }

    fn halted(&mut self) -> bool {
        if self.report.stopped.is_none() && self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.report.stopped = Some("cancelled".into());
        }
        self.report.stopped.is_some()
    }

    fn folder(&mut self, ino: u64, mac: &str, dest: &Path) {
        // A folder inside itself would mean a damaged drive.
        if self.stack.contains(&ino) || self.stack.len() > 1000 {
            self.report
                .failed
                .push((mac.into(), "folder loop (the drive is damaged)".into()));
            return;
        }
        let list = match self.vol.list(ino) {
            Ok(l) => l,
            Err(e) => return self.report.failed.push((mac.into(), format!("{e:#}"))),
        };
        self.stack.push(ino);
        let mut used = HashSet::new();
        for e in &list {
            self.item(e, mac, dest, &mut used);
        }
        self.stack.pop();
    }

    fn item(&mut self, e: &Entry, parent: &str, dest: &Path, used: &mut HashSet<String>) {
        if self.halted() {
            return;
        }
        let mac = format!("{parent}/{}", e.name);
        match e.kind {
            Kind::Symlink => {
                let to = self
                    .vol
                    .symlink_target(e.ino)
                    .unwrap_or_else(|_| "?".into());
                return self.report.skipped.push(format!("{mac} (link to {to})"));
            }
            Kind::Other => return self.report.skipped.push(format!("{mac} (special file)")),
            _ => {}
        }
        let out = dest.join(self.pick_name(e, &mac, used));
        if e.kind == Kind::Dir {
            // A link here could send the copy somewhere else, so only use a real folder.
            let ready = match fs::symlink_metadata(&out) {
                Ok(m) if m.is_dir() => Ok(()),
                Ok(_) => Err("something that is not a folder is in the way".to_string()),
                Err(_) => fs::create_dir(&out).map_err(|e| e.to_string()),
            };
            match ready {
                Ok(()) => self.folder(e.ino, &mac, &out),
                Err(m) => self.report.failed.push((mac, m)),
            }
        } else {
            match self.file(e.ino, &mac, &out) {
                Ok(Some(n)) => {
                    self.report.files += 1;
                    self.report.bytes += n;
                }
                Ok(None) => self.report.already += 1,
                // The cancelled file is not a failure: it simply was not copied.
                Err(_) if self.halted() => {}
                Err(err) => {
                    let full = |c: &(dyn std::error::Error + 'static)| {
                        c.downcast_ref::<io::Error>()
                            .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull)
                    };
                    if err.chain().any(full) {
                        self.report.stopped = Some("the destination is full".into());
                    }
                    self.report.failed.push((mac, format!("{err:#}")));
                }
            }
        }
    }

    fn pick_name(&mut self, e: &Entry, mac: &str, used: &mut HashSet<String>) -> String {
        let name = unique_name(e, used);
        if name != e.name.nfc().collect::<String>() {
            self.report.renamed.push((mac.into(), name.clone()));
        }
        name
    }

    fn file(&mut self, ino: u64, mac: &str, out: &Path) -> Result<Option<u64>> {
        let node = self.vol.inode(ino)?;
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_nanos(node.mtime);
        if let Ok(m) = fs::symlink_metadata(out) {
            let same_time = m.modified().is_ok_and(|t| {
                // FAT and exFAT round times to 2 seconds.
                t.duration_since(mtime).unwrap_or_else(|e| e.duration()) <= Duration::from_secs(2)
            });
            if m.is_file() && m.len() == node.size && same_time {
                (self.progress)(mac, node.size, false);
                return Ok(None);
            }
            if !m.is_file() || !self.overwrite {
                bail!("a different file with this name is already there (use --overwrite to replace it)");
            }
        }
        // Copy under a temporary name, so a half-copied file never looks finished.
        let mut part = out.as_os_str().to_owned();
        part.push(".apfsread-part");
        let part = PathBuf::from(part);
        if fs::symlink_metadata(&part).is_ok() {
            fs::remove_file(&part)?;
        }
        let res = (|| -> Result<u64> {
            let mut f = Counter {
                file: File::create_new(&part)?,
                done: 0,
                mac,
                tell: self.progress,
                cancel: self.cancel,
            };
            let n = self.vol.read_file(&node, &mut f)?;
            if n != node.size || f.done != n {
                bail!("copied {} bytes, expected {}", f.done, node.size);
            }
            f.file.set_modified(mtime)?;
            Ok(n)
        })();
        match res {
            Ok(n) => {
                fs::rename(&part, out)?;
                Ok(Some(n))
            }
            Err(e) => {
                let _ = fs::remove_file(&part);
                Err(e)
            }
        }
    }
}

struct Counter<'a> {
    file: File,
    done: u64,
    mac: &'a str,
    tell: Progress<'a>,
    cancel: Option<&'a AtomicBool>,
}

impl Write for Counter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.write(b)?;
        self.done += n as u64;
        (self.tell)(self.mac, n as u64, true);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    #[test]
    fn names_are_safe_on_windows() {
        for (mac, win) in [
            ("photo.jpg", "photo.jpg"),
            ("照片.jpg", "照片.jpg"),
            ("e\u{301}.txt", "é.txt"),
            ("a:b?.txt", "a_b_.txt"),
            ("..", "__"),
            ("..\\..\\x", ".._.._x"),
            ("dots. .", "dots___"),
            ("CON", "_CON"),
            ("aux.txt", "_aux.txt"),
            ("com1.log", "_com1.log"),
            ("com10.log", "com10.log"),
            ("", "_"),
        ] {
            assert_eq!(safe_name(mac), win, "{mac:?}");
        }
    }
}
