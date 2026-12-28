//! Background work. Every thread opens the drive for itself and reports back to
//! the window through a queue, so the window never waits for the disk.
use anyhow::{bail, Result};
use apfsread::{
    copy::{unique_name, Copier, Report},
    discover::{self, Found, Place, Scan, Target},
    mount,
    volume::{Entry, Kind, Volume, ROOT},
};
use std::{
    collections::HashSet,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

pub const WM_JOB: u32 = WM_APP + 1;
pub const MAX_RESULTS: usize = 10_000;

/// One step from the top of the drive down to a folder.
#[derive(Clone, Debug)]
pub struct Step {
    pub entry: Entry,
    /// Its name on the drive letter.
    pub win: String,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub step: Step,
    pub size: u64,
    /// Nanoseconds since 1970.
    pub mtime: u64,
    pub error: bool,
    /// The folder it is in, for search results.
    pub folder: Option<Arc<Vec<Step>>>,
}

pub enum Event {
    Scanned(Result<Scan>),
    Listed {
        id: u64,
        rows: Result<Vec<Row>>,
    },
    Hits {
        id: u64,
        rows: Vec<Row>,
        folders: u64,
    },
    SearchDone {
        id: u64,
        folders: u64,
        unreadable: u64,
        limit: bool,
    },
    Counting {
        files: u64,
    },
    Copying {
        done: u64,
        total: u64,
        rate: u64,
        name: String,
    },
    Copied(Result<Report>),
    Mounted {
        letter: char,
        shared: bool,
    },
    MountFailed(String),
    Unmounted,
}

#[derive(Clone)]
pub struct Reply {
    hwnd: isize,
    tx: mpsc::Sender<Event>,
}

impl Reply {
    pub fn new(hwnd: HWND, tx: mpsc::Sender<Event>) -> Self {
        Self {
            hwnd: hwnd as isize,
            tx,
        }
    }
    pub fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            // SAFETY: posting to a window that has gone away simply fails.
            unsafe { PostMessageW(self.hwnd as HWND, WM_JOB, 0, 0) };
        }
    }
}

pub enum Ask {
    Scan(Option<Place>),
    Choose(Option<Target>),
    List { id: u64, ino: u64 },
}

/// The thread that finds drives and lists folders.
pub fn browser(reply: Reply) -> mpsc::Sender<Ask> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut target: Option<Target> = None;
        let mut vol: Option<Volume> = None;
        for ask in rx {
            match ask {
                Ask::Scan(only) => reply.send(Event::Scanned(discover::scan(only.as_ref()))),
                Ask::Choose(t) => {
                    vol = None;
                    target = t;
                }
                Ask::List { id, ino } => {
                    let rows = (|| {
                        if vol.is_none() {
                            let Some(t) = &target else {
                                bail!("no drive is selected")
                            };
                            vol = Some(discover::open(t)?);
                        }
                        rows(vol.as_ref().unwrap(), ino)
                    })();
                    if rows.is_err() {
                        vol = None; // Start afresh next time, in case it was replugged.
                    }
                    reply.send(Event::Listed { id, rows });
                }
            }
        }
    });
    tx
}

/// Lists a folder, with the same Windows names the drive letter uses.
fn steps(v: &Volume, ino: u64) -> Result<Vec<Step>> {
    let mut used = HashSet::new();
    Ok(v.list(ino)?
        .into_iter()
        .map(|entry| {
            let shown = matches!(entry.kind, Kind::Dir | Kind::File);
            let win = if shown {
                unique_name(&entry, &mut used)
            } else {
                String::new()
            };
            Step { entry, win }
        })
        .collect())
}

fn row(v: &Volume, step: Step, folder: Option<Arc<Vec<Step>>>) -> Row {
    let (size, mtime, error) = match v.inode(step.entry.ino) {
        Ok(n) => (n.size, n.mtime, false),
        Err(_) => (0, 0, true),
    };
    Row {
        step,
        size,
        mtime,
        error,
        folder,
    }
}

fn rows(v: &Volume, ino: u64) -> Result<Vec<Row>> {
    Ok(steps(v, ino)?
        .into_iter()
        .map(|s| row(v, s, None))
        .collect())
}

/// Looks for names containing `text` in `start` and everything below it.
pub fn search(
    reply: Reply,
    id: u64,
    t: Target,
    start: Vec<Step>,
    text: String,
    stop: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let want = text.to_lowercase();
        let (mut folders, mut bad, mut found, mut limit) = (0u64, 0u64, 0usize, false);
        let mut batch = Vec::new();
        let mut last = Instant::now();
        let mut seen = HashSet::new();
        match discover::open(&t) {
            Err(_) => bad = 1,
            Ok(v) => {
                let mut todo = vec![Arc::new(start)];
                'all: while let Some(chain) = todo.pop() {
                    let ino = chain.last().map_or(ROOT, |s| s.entry.ino);
                    if stop.load(Relaxed) {
                        break;
                    }
                    if !seen.insert(ino) {
                        continue;
                    }
                    folders += 1;
                    let Ok(list) = steps(&v, ino) else {
                        bad += 1;
                        continue;
                    };
                    let mut below = Vec::new();
                    for s in list {
                        if s.entry.kind == Kind::Dir {
                            let mut c = (*chain).clone();
                            c.push(s.clone());
                            below.push(Arc::new(c));
                        }
                        if s.entry.name.to_lowercase().contains(&want)
                            || s.win.to_lowercase().contains(&want)
                        {
                            batch.push(row(&v, s, Some(chain.clone())));
                            found += 1;
                            if found >= MAX_RESULTS {
                                limit = true;
                                break 'all;
                            }
                        }
                    }
                    below.reverse(); // So folders are searched in name order.
                    todo.append(&mut below);
                    if last.elapsed() > Duration::from_millis(200) {
                        last = Instant::now();
                        reply.send(Event::Hits {
                            id,
                            rows: std::mem::take(&mut batch),
                            folders,
                        });
                    }
                }
            }
        }
        reply.send(Event::Hits {
            id,
            rows: batch,
            folders,
        });
        reply.send(Event::SearchDone {
            id,
            folders,
            unreadable: bad,
            limit,
        });
    });
}

/// Adds up what a copy will involve, so progress and free space mean something.
fn measure(
    v: &Volume,
    items: &[Entry],
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    let mut seen = HashSet::new();
    let mut todo: Vec<Entry> = items.to_vec();
    while let Some(e) = todo.pop() {
        if stop.load(Relaxed) {
            break;
        }
        match e.kind {
            Kind::Dir if seen.insert(e.ino) => todo.extend(v.list(e.ino).unwrap_or_default()),
            Kind::File => {
                files += 1;
                bytes += v.inode(e.ino).map_or(0, |n| n.size);
                if files % 500 == 0 {
                    tell(files);
                }
            }
            _ => {}
        }
    }
    (files, bytes)
}

pub struct CopyJob {
    pub target: Target,
    pub items: Vec<Entry>,
    /// The Mac folder the items are in.
    pub parent: String,
    pub dest: PathBuf,
}

/// `enough` is asked, from the copy thread, whether to go on if space looks short.
pub fn copy(
    reply: Reply,
    job: CopyJob,
    stop: Arc<AtomicBool>,
    enough: impl FnOnce(u64) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        let res = (|| {
            let v = discover::open(&job.target)?;
            let mut last = Instant::now();
            let (_, total) = measure(&v, &job.items, &stop, &mut |files| {
                if last.elapsed() > Duration::from_millis(150) {
                    last = Instant::now();
                    reply.send(Event::Counting { files });
                }
            });
            if stop.load(Relaxed) || !enough(total) {
                return Ok(Report {
                    stopped: Some("cancelled".into()),
                    ..Report::default()
                });
            }
            let (mut done, mut fresh_bytes) = (0u64, 0u64);
            let (began, mut last) = (Instant::now(), None::<Instant>);
            let mut progress = |name: &str, n: u64, fresh: bool| {
                done += n;
                fresh_bytes += if fresh { n } else { 0 };
                if last.is_none_or(|l| l.elapsed() > Duration::from_millis(100)) {
                    last = Some(Instant::now());
                    let rate = (fresh_bytes as f64 / began.elapsed().as_secs_f64().max(0.1)) as u64;
                    reply.send(Event::Copying {
                        done,
                        total,
                        rate,
                        name: name.into(),
                    });
                }
            };
            let mut c = Copier::new(&v, false, &mut progress);
            c.cancel = Some(&stop);
            c.run(&job.items, &job.parent, &job.dest)?;
            Ok(c.report)
        })();
        reply.send(Event::Copied(res));
    });
}

/// Writes the parts of a report that need attention. None if there are none.
pub fn save_report(r: &Report, dest: &Path) -> Option<std::io::Result<PathBuf>> {
    if r.renamed.is_empty() && r.skipped.is_empty() && r.failed.is_empty() {
        return None;
    }
    let tidy = |s: &str| {
        s.chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect::<String>()
    };
    let mut t = String::from("\u{feff}APFS Reader copy report\r\n");
    let mut part = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            let _ = write!(t, "\r\n{title} ({})\r\n", lines.len());
            for l in lines {
                let _ = write!(t, "  {}\r\n", tidy(&l));
            }
        }
    };
    part(
        "Could not be copied",
        r.failed.iter().map(|(p, e)| format!("{p}: {e}")).collect(),
    );
    part(
        "Renamed, because Windows does not allow the Mac name",
        r.renamed
            .iter()
            .map(|(a, b)| format!("{a} -> {b}"))
            .collect(),
    );
    part(
        "Links and special files, which are not copied",
        r.skipped.clone(),
    );
    let mut n = 1;
    Some(loop {
        let name = if n == 1 {
            "APFS Reader report.txt".into()
        } else {
            format!("APFS Reader report ({n}).txt")
        };
        let path = dest.join(name);
        match std::fs::File::create_new(&path) {
            Ok(mut f) => break std::io::Write::write_all(&mut f, t.as_bytes()).map(|_| path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => break Err(e),
        }
    })
}

/// Connects a drive letter until the returned sender is used or dropped.
pub fn connect(reply: Reply, found: &Found) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel();
    let target = found.target.clone();
    thread::spawn(move || {
        let m =
            mount::WinFsp::load().and_then(|api| mount::start(api, discover::open(&target)?, None));
        match m {
            Err(e) => reply.send(Event::MountFailed(format!("{e:#}"))),
            Ok(m) => {
                reply.send(Event::Mounted {
                    letter: m.letter,
                    shared: m.shared,
                });
                let _ = rx.recv();
                drop(m);
                reply.send(Event::Unmounted);
            }
        }
    });
    tx
}
