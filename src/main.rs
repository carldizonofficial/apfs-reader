use anyhow::{bail, Context, Result};
use apfsread::{
    copy::Copier,
    discover::{self, Place},
    volume::{Entry, Kind, Volume},
};
use clap::{Args, Parser, Subcommand};
use sha2::{Digest, Sha256};
use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

/// Read files from Mac (APFS) drives on Windows. Never writes to the Mac drive.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct From {
    /// Disk number, as shown by `drives` (found automatically if left out)
    #[arg(long, value_name = "N", conflicts_with = "image")]
    disk: Option<u32>,
    /// Read a raw disk image file instead of a disk
    #[arg(long, value_name = "FILE")]
    image: Option<PathBuf>,
    /// Volume name, needed only if the drive has several
    #[arg(long, value_name = "NAME")]
    volume: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the APFS drives and volumes that can be found
    Drives {
        /// Look inside a raw disk image file instead
        #[arg(long, value_name = "FILE")]
        image: Option<PathBuf>,
    },
    /// List a folder
    List {
        #[arg(default_value = "/")]
        path: String,
        /// Include everything inside subfolders
        #[arg(short, long)]
        recursive: bool,
        #[command(flatten)]
        from: From,
    },
    /// Copy a file or folder to this PC. Use "/" for the whole drive
    Copy {
        path: String,
        /// Folder to copy into
        dest: PathBuf,
        /// Replace files that are already there but differ
        #[arg(long)]
        overwrite: bool,
        #[command(flatten)]
        from: From,
    },
    /// Show the drive in File Explorer as a read-only drive letter (needs WinFsp)
    Mount {
        /// Drive letter, such as M: (the first free one from M if left out)
        letter: Option<String>,
        #[command(flatten)]
        from: From,
    },
    /// Print SHA-256 checksums, in the format `shasum -a 256 -c` accepts on a Mac
    Checksums {
        #[arg(default_value = "/")]
        path: String,
        #[command(flatten)]
        from: From,
    },
}

fn size(n: u64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB"] {
        if v < 1000.0 {
            return if u == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {u}")
            };
        }
        v /= 1000.0;
    }
    format!("{v:.2} TB")
}

/// Drive contents are untrusted, so keep control codes out of the terminal.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn drives(image: Option<PathBuf>) -> Result<()> {
    let s = discover::scan(image.map(Place::Image).as_ref())?;
    if s.disks == 0 {
        return Err(s
            .denied
            .unwrap_or_else(|| anyhow::anyhow!("no disks found")));
    }
    let mut last = String::new();
    for v in &s.found {
        if v.disk != last {
            println!("{} ({})", clean(&v.disk), size(v.disk_size));
            last = v.disk.clone();
        }
        let note = match &v.problem {
            None => "readable",
            Some(_) if v.encrypted => "encrypted, not supported yet",
            Some(_) => "sealed system volume, not supported",
        };
        println!(
            "  \"{}\": {} files, {} folders ({note})",
            clean(&v.name),
            v.files,
            v.folders
        );
    }
    for (disk, e) in &s.broken {
        println!("{}: APFS area that cannot be read: {e:#}", clean(disk));
    }
    if s.found.is_empty() && s.broken.is_empty() {
        println!("No APFS drive found.");
        if let Some(e) = s.denied {
            println!("Some disks could not be opened: {e:#}");
        }
    }
    Ok(())
}

fn open(from: &From) -> Result<Volume> {
    let place = from
        .image
        .clone()
        .map(Place::Image)
        .or(from.disk.map(Place::Disk));
    let s = discover::scan(place.as_ref())?;
    let mut vols = s.found;
    if vols.is_empty() {
        let why = s.broken.into_iter().next().map(|b| b.1);
        let why = why.or(if s.disks == 0 { s.denied } else { None });
        return Err(why.unwrap_or_else(|| anyhow::anyhow!("no APFS drive found")));
    }
    if let Some(want) = &from.volume {
        vols.retain(|v| v.name.to_lowercase() == want.to_lowercase());
        if vols.is_empty() {
            bail!("no volume is called \"{want}\"");
        }
    } else if vols.len() > 1 && vols.iter().any(|v| v.problem.is_none()) {
        vols.retain(|v| v.problem.is_none());
    }
    if vols.len() > 1 {
        let names: Vec<_> = vols
            .iter()
            .map(|v| format!("\"{}\"", clean(&v.name)))
            .collect();
        bail!(
            "found several volumes: {}. Choose one with --volume or --disk",
            names.join(", ")
        );
    }
    discover::open(&vols[0].target)
}

/// Walks a folder tree, carrying on past anything that cannot be read.
fn walk(
    v: &Volume,
    e: &Entry,
    path: &str,
    deep: bool,
    stack: &mut Vec<u64>,
    errors: &mut u64,
    f: &mut dyn FnMut(&Entry, &str) -> Result<()>,
) -> Result<()> {
    if stack.contains(&e.ino) || stack.len() > 1000 {
        bail!("folder loop at {path} (the drive is damaged)");
    }
    stack.push(e.ino);
    match v.list(e.ino) {
        Err(err) => {
            eprintln!("cannot read {}: {err:#}", clean(path));
            *errors += 1;
        }
        Ok(list) => {
            for c in list {
                let p = format!("{path}/{}", c.name);
                f(&c, &p)?;
                if deep && c.kind == Kind::Dir {
                    walk(v, &c, &p, deep, stack, errors, f)?;
                }
            }
        }
    }
    stack.pop();
    Ok(())
}

fn list(v: &Volume, path: &str, deep: bool) -> Result<u64> {
    let start = v.find(path)?;
    let out = std::io::stdout();
    let mut out = std::io::BufWriter::new(out.lock());
    let mut errors = 0;
    let mut bad = 0;
    let mut show = |e: &Entry, p: &str| -> Result<()> {
        let p = clean(if deep { p } else { &e.name });
        match e.kind {
            Kind::Dir => writeln!(out, "{:>10}  {p}/", "folder")?,
            Kind::Symlink => {
                let to = v.symlink_target(e.ino).unwrap_or_else(|_| "?".into());
                writeln!(out, "{:>10}  {p} -> {}", "link", clean(&to))?
            }
            Kind::Other => writeln!(out, "{:>10}  {p}", "special")?,
            Kind::File => match v.inode(e.ino) {
                Ok(n) => writeln!(out, "{:>10}  {p}", size(n.size))?,
                Err(err) => {
                    bad += 1;
                    writeln!(out, "{:>10}  {p} ({err:#})", "damaged")?
                }
            },
        }
        Ok(())
    };
    if start.kind == Kind::Dir {
        walk(v, &start, "", deep, &mut vec![], &mut errors, &mut show)?;
    } else {
        show(&start, &start.name)?;
    }
    out.flush()?;
    Ok(errors + bad)
}

fn checksums(v: &Volume, path: &str) -> Result<u64> {
    let start = v.find(path)?;
    let (mut errors, mut bad) = (0, 0);
    let mut hash = |e: &Entry, p: &str| -> Result<()> {
        if e.kind == Kind::File {
            let mut h = Sha256::new();
            match v.inode(e.ino).and_then(|n| v.read_file(&n, &mut h)) {
                Ok(_) => println!("{:x}  ./{}", h.finalize(), p.trim_start_matches('/')),
                Err(err) => {
                    bad += 1;
                    eprintln!("cannot read {}: {err:#}", clean(p));
                }
            }
        }
        Ok(())
    };
    if start.kind == Kind::Dir {
        walk(v, &start, "", true, &mut vec![], &mut errors, &mut hash)?;
    } else {
        hash(&start, &start.name)?;
    }
    Ok(errors + bad)
}

fn copy(v: &Volume, path: &str, dest: PathBuf, overwrite: bool) -> Result<u64> {
    // cmd.exe turns "D:\Folder\" into D:\Folder" with a stray quote.
    let dest = PathBuf::from(dest.to_string_lossy().trim_end_matches('"').to_string());
    let start = v.find(path)?;
    let tty = std::io::stderr().is_terminal();
    let (began, mut last, mut done) = (Instant::now(), Instant::now(), 0u64);
    let mut progress = |name: &str, n: u64, fresh: bool| {
        done += if fresh { n } else { 0 };
        if tty && last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            let rate = size((done as f64 / began.elapsed().as_secs_f64()) as u64);
            let name: String = clean(name)
                .chars()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            eprint!("\r\x1b[K{} copied, {rate}/s  {name}", size(done));
        }
    };
    let mut c = Copier::new(v, overwrite, &mut progress);
    c.run(std::slice::from_ref(&start), "", &dest)?;
    let r = c.report;
    if tty {
        eprint!("\r\x1b[K");
    }
    println!(
        "Copied {} files ({}) to {}",
        r.files,
        size(r.bytes),
        dest.display()
    );
    if r.already > 0 {
        println!("{} files were already there and unchanged", r.already);
    }
    if let Some(why) = &r.stopped {
        println!("Stopped early: {why}");
    }
    if !r.renamed.is_empty() {
        println!(
            "\n{} renamed because Windows does not allow the Mac name:",
            r.renamed.len()
        );
        for (a, b) in &r.renamed {
            println!("  {} -> {b}", clean(a));
        }
    }
    if !r.skipped.is_empty() {
        println!("\n{} links or special files not copied:", r.skipped.len());
        for s in &r.skipped {
            println!("  {}", clean(s));
        }
    }
    if !r.failed.is_empty() {
        println!("\n{} FAILED:", r.failed.len());
        for (p, e) in &r.failed {
            println!("  {}: {e}", clean(p));
        }
    }
    Ok(r.failed.len() as u64 + r.stopped.is_some() as u64)
}

fn run() -> Result<u64> {
    match Cli::parse().cmd {
        Cmd::Drives { image } => drives(image).map(|_| 0),
        Cmd::List {
            path,
            recursive,
            from,
        } => list(&open(&from)?, &path, recursive),
        #[cfg(windows)]
        Cmd::Mount { letter, from } => {
            // Check for WinFsp first: reading the disk can take a moment.
            let driver = apfsread::mount::WinFsp::load()?;
            apfsread::mount::run(driver, open(&from)?, letter.as_deref()).map(|_| 0)
        }
        #[cfg(not(windows))]
        Cmd::Mount { .. } => bail!("mount only works on Windows"),
        Cmd::Checksums { path, from } => checksums(&open(&from)?, &path),
        Cmd::Copy {
            path,
            dest,
            overwrite,
            from,
        } => copy(&open(&from)?, &path, dest, overwrite).context("copy stopped"),
    }
}

fn main() {
    match run() {
        Ok(0) => {}
        Ok(n) => {
            eprintln!("\n{n} item(s) could not be read or copied.");
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("Error: {e:#}");
            std::process::exit(1);
        }
    }
}
