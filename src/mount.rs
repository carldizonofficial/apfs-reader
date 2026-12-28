//! Shows a volume as a read-only Windows drive, through the WinFsp driver.
//!
//! The structures here mirror winfsp.h and fsctl.h. WinFsp is loaded when it is
//! needed, so everything else works without it.
use crate::{
    view::{Lookup, View},
    volume::{Inode, Kind, Volume},
};
use anyhow::{bail, Context, Result};
use std::{
    ffi::c_void,
    mem::{offset_of, size_of, transmute, zeroed},
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::{null, null_mut},
    sync::{mpsc, Mutex, OnceLock},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
    Storage::FileSystem::GetLogicalDrives,
    System::{
        Console::SetConsoleCtrlHandler,
        LibraryLoader::{GetProcAddress, LoadLibraryW},
        Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ},
    },
};

type Status = i32;
const SUCCESS: Status = 0;
const BUFFER_OVERFLOW: Status = 0x8000_0005_u32 as i32;
const END_OF_FILE: Status = 0xC000_0011_u32 as i32;
const NAME_NOT_FOUND: Status = 0xC000_0034_u32 as i32;
const PATH_NOT_FOUND: Status = 0xC000_003A_u32 as i32;
const DISK_CORRUPT: Status = 0xC000_0032_u32 as i32;
const DEVICE_DATA_ERROR: Status = 0xC000_009C_u32 as i32;
const WRITE_PROTECTED: Status = 0xC000_00A2_u32 as i32;

const ATTR_HIDDEN: u32 = 0x02;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_NORMAL: u32 = 0x80;

pub const NOTICE: &str =
    "Uses WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos\n\
                          https://github.com/winfsp/winfsp";

#[repr(C)]
struct VolumeParams {
    version: u16,
    sector_size: u16,
    sectors_per_unit: u16,
    max_component: u16,
    created: u64,
    serial: u32,
    transact_timeout: u32,
    irp_timeout: u32,
    irp_capacity: u32,
    info_timeout: u32,
    flags: u32,
    prefix: [u16; 192],
    fs_name: [u16; 16],
}
const _: () = assert!(size_of::<VolumeParams>() == 456);

// Bits of VolumeParams::flags.
const CASE_PRESERVED: u32 = 1 << 1;
const UNICODE: u32 = 1 << 2;
const PERSISTENT_ACLS: u32 = 1 << 3;
const READ_ONLY: u32 = 1 << 9;
const POST_CLEANUP_WHEN_MODIFIED: u32 = 1 << 10;
const CONTEXT_IS_PER_HANDLE: u32 = 1 << 16;

#[repr(C)]
struct VolumeInfo {
    total: u64,
    free: u64,
    label_bytes: u16,
    label: [u16; 32],
}
const _: () = assert!(size_of::<VolumeInfo>() == 88);

#[repr(C)]
struct FileInfo {
    attributes: u32,
    reparse_tag: u32,
    allocation: u64,
    size: u64,
    created: u64,
    accessed: u64,
    written: u64,
    changed: u64,
    index: u64,
    hard_links: u32,
    ea_size: u32,
}
const _: () = assert!(size_of::<FileInfo>() == 72);

#[repr(C)]
struct DirInfo {
    size: u16,
    info: FileInfo,
    pad: [u8; 24],
    name: [u16; 255],
}
const DIR_NAME: usize = offset_of!(DirInfo, name);
const _: () = assert!(DIR_NAME == 104 && offset_of!(DirInfo, info) == 8);

/// The start of FSP_FILE_SYSTEM. WinFsp owns the rest.
#[repr(C)]
struct FileSystem {
    version: u16,
    user: *const State,
}

type Slot = *const c_void;

/// FSP_FILE_SYSTEM_INTERFACE: 64 callbacks, all optional except where used.
#[repr(C)]
struct Interface([Slot; 64]);
// SAFETY: a table of function pointers that never changes.
unsafe impl Sync for Interface {}

static INTERFACE: Interface = {
    let mut t = [null(); 64];
    t[0] = volume_info as Slot;
    t[2] = security_by_name as Slot;
    t[3] = refuse as Slot; // Create
    t[4] = open as Slot;
    t[5] = refuse as Slot; // Overwrite
    t[7] = close as Slot;
    t[8] = read as Slot;
    t[11] = file_info as Slot;
    t[16] = security as Slot;
    t[18] = read_directory as Slot;
    Interface(t)
};

struct State {
    inner: Mutex<Inner>,
    descriptor: Vec<u8>,
}

struct Inner {
    view: View,
    errors: u32,
}
// SAFETY: View uses Rc and RefCell internally. Every clone of those lives inside
// this one value, which is only ever touched while holding State's mutex, so no
// two threads can reach them at once.
unsafe impl Send for Inner {}

impl State {
    /// Runs one request under the lock, turning failures into a status code.
    fn with(&self, what: &str, f: impl FnOnce(&mut View) -> Result<Status>) -> Status {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let res = catch_unwind(AssertUnwindSafe(|| f(&mut inner.view)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("internal error")));
        res.unwrap_or_else(|e| {
            inner.errors += 1;
            if inner.errors <= 50 {
                let what: String = what
                    .chars()
                    .map(|c| if c.is_control() { '?' } else { c })
                    .collect();
                eprintln!("Could not read {what}: {e:#}");
            }
            if e.chain().any(|c| c.is::<std::io::Error>()) {
                DEVICE_DATA_ERROR
            } else {
                DISK_CORRUPT
            }
        })
    }
}

unsafe fn state<'a>(fs: *mut FileSystem) -> &'a State {
    &*(*fs).user
}

unsafe fn text(p: *const u16) -> String {
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Nanoseconds since 1970 to 100 ns units since 1601.
fn filetime(ns: u64) -> u64 {
    ns / 100 + 116_444_736_000_000_000
}

fn attributes(kind: Kind, name: &str) -> u32 {
    let hidden = if name.starts_with('.') {
        ATTR_HIDDEN
    } else {
        0
    };
    match kind {
        Kind::Dir => ATTR_DIRECTORY | hidden,
        _ if hidden != 0 => hidden,
        _ => ATTR_NORMAL,
    }
}

fn describe(n: &Inode, kind: Kind, name: &str) -> FileInfo {
    let size = if kind == Kind::Dir { 0 } else { n.size };
    FileInfo {
        attributes: attributes(kind, name),
        reparse_tag: 0,
        allocation: size.div_ceil(4096).saturating_mul(4096),
        size,
        created: filetime(n.created),
        accessed: filetime(n.accessed),
        written: filetime(n.mtime),
        changed: filetime(n.mtime),
        index: n.ino,
        hard_links: 0,
        ea_size: 0,
    }
}

unsafe extern "C" fn refuse() -> Status {
    WRITE_PROTECTED
}

unsafe extern "C" fn volume_info(fs: *mut FileSystem, out: *mut VolumeInfo) -> Status {
    state(fs).with("volume details", |v| {
        let mut o: VolumeInfo = zeroed();
        o.total = v.vol.capacity;
        o.free = v.vol.capacity.saturating_sub(v.vol.used);
        let mut n = 0;
        for c in v.vol.name.chars().filter(|c| !c.is_control()) {
            if n + c.len_utf16() > 32 {
                break;
            }
            n += c.encode_utf16(&mut o.label[n..]).len();
        }
        o.label_bytes = (n * 2) as u16;
        out.write(o);
        Ok(SUCCESS)
    })
}

unsafe fn give_descriptor(s: &State, out: *mut c_void, size: *mut usize) -> Status {
    if size.is_null() {
        return SUCCESS;
    }
    let room = size.replace(s.descriptor.len());
    if room < s.descriptor.len() {
        return BUFFER_OVERFLOW;
    }
    if !out.is_null() {
        std::ptr::copy_nonoverlapping(s.descriptor.as_ptr(), out.cast(), s.descriptor.len());
    }
    SUCCESS
}

unsafe extern "C" fn security_by_name(
    fs: *mut FileSystem,
    name: *const u16,
    attr: *mut u32,
    out: *mut c_void,
    size: *mut usize,
) -> Status {
    let (s, name) = (state(fs), text(name));
    let st = s.with(&name, |v| {
        Ok(match v.lookup(&name)? {
            Lookup::Found(e) => {
                if !attr.is_null() {
                    attr.write(attributes(e.kind, &e.name));
                }
                SUCCESS
            }
            Lookup::NoFile => NAME_NOT_FOUND,
            Lookup::NoFolder => PATH_NOT_FOUND,
        })
    });
    if st == SUCCESS {
        give_descriptor(s, out, size)
    } else {
        st
    }
}

unsafe extern "C" fn open(
    fs: *mut FileSystem,
    name: *const u16,
    _options: u32,
    _access: u32,
    context: *mut u64,
    out: *mut FileInfo,
) -> Status {
    let name = text(name);
    state(fs).with(&name, |v| {
        Ok(match v.lookup(&name)? {
            Lookup::Found(e) => {
                let id = v.open(e)?;
                let h = v.handle(id)?;
                out.write(describe(&h.node, h.entry.kind, &h.entry.name));
                context.write(id);
                SUCCESS
            }
            Lookup::NoFile => NAME_NOT_FOUND,
            Lookup::NoFolder => PATH_NOT_FOUND,
        })
    })
}

unsafe extern "C" fn close(fs: *mut FileSystem, id: u64) {
    state(fs).with("file", |v| {
        v.close(id);
        Ok(SUCCESS)
    });
}

unsafe extern "C" fn read(
    fs: *mut FileSystem,
    id: u64,
    buf: *mut c_void,
    off: u64,
    len: u32,
    done: *mut u32,
) -> Status {
    done.write(0);
    let s = state(fs);
    let name = s
        .inner
        .lock()
        .ok()
        .and_then(|i| i.view.handle(id).ok().map(|h| h.entry.name.clone()));
    s.with(name.as_deref().unwrap_or("file"), |v| {
        // SAFETY: WinFsp passes a writable, already initialized buffer of `len` bytes.
        let buf = std::slice::from_raw_parts_mut(buf.cast::<u8>(), len as usize);
        let n = v.read(id, off, buf)?;
        done.write(n as u32);
        Ok(if n == 0 && len > 0 {
            END_OF_FILE
        } else {
            SUCCESS
        })
    })
}

unsafe extern "C" fn file_info(fs: *mut FileSystem, id: u64, out: *mut FileInfo) -> Status {
    state(fs).with("file details", |v| {
        let h = v.handle(id)?;
        out.write(describe(&h.node, h.entry.kind, &h.entry.name));
        Ok(SUCCESS)
    })
}

unsafe extern "C" fn security(
    fs: *mut FileSystem,
    _id: u64,
    out: *mut c_void,
    size: *mut usize,
) -> Status {
    give_descriptor(state(fs), out, size)
}

/// Appends one record. Returns false once the buffer is full.
unsafe fn add_dir(buf: *mut u8, len: usize, used: &mut usize, name: &str, info: FileInfo) -> bool {
    let mut d = DirInfo {
        size: 0,
        info,
        pad: [0; 24],
        name: [0; 255],
    };
    let mut n = 0;
    for (slot, c) in d.name.iter_mut().zip(name.encode_utf16()) {
        *slot = c;
        n += 1;
    }
    let size = DIR_NAME + n * 2;
    d.size = size as u16;
    let padded = size.next_multiple_of(8);
    if *used + padded > len {
        return false;
    }
    std::ptr::copy_nonoverlapping((&raw const d).cast::<u8>(), buf.add(*used), size);
    *used += padded;
    true
}

unsafe extern "C" fn read_directory(
    fs: *mut FileSystem,
    id: u64,
    _pattern: *const u16,
    marker: *const u16,
    buf: *mut c_void,
    len: u32,
    done: *mut u32,
) -> Status {
    done.write(0);
    let marker = if marker.is_null() {
        None
    } else {
        Some(text(marker))
    };
    state(fs).with("folder", |v| {
        let (ino, root) = {
            let h = v.handle(id)?;
            (h.entry.ino, h.entry.ino == crate::volume::ROOT)
        };
        let folder = v.folder(ino)?;
        let (buf, len, mut used) = (buf.cast::<u8>(), len as usize, 0);
        // Every folder but the top one starts with "." and "..".
        let dots = if root { 0 } else { 2 };
        let start = match marker.as_deref() {
            None => 0,
            Some(".") => 1,
            Some("..") => 2,
            Some(m) => dots + folder.position(m).map_or(folder.items.len(), |i| i + 1),
        };
        let mut full = false;
        for i in start..dots + folder.items.len() {
            let (name, info) = if i < dots {
                let h = v.handle(id)?;
                ([".", ".."][i], describe(&h.node, Kind::Dir, ""))
            } else {
                let (name, e) = &folder.items[i - dots];
                let info = match v.vol.inode(e.ino) {
                    Ok(n) => describe(&n, e.kind, name),
                    // Keep one damaged file from hiding the whole folder.
                    Err(_) => {
                        let mut d: FileInfo = zeroed();
                        d.attributes = attributes(e.kind, name);
                        d.index = e.ino;
                        d
                    }
                };
                (name.as_str(), info)
            };
            if !add_dir(buf, len, &mut used, name, info) {
                full = true;
                break;
            }
        }
        // A zero size marks the end of the listing.
        if !full && used + 2 <= len {
            buf.add(used).cast::<u16>().write_unaligned(0);
            used += 2;
        }
        done.write(used as u32);
        Ok(SUCCESS)
    })
}

type CreateFn = unsafe extern "C" fn(
    *const u16,
    *const VolumeParams,
    *const Interface,
    *mut *mut FileSystem,
) -> Status;
type MountFn = unsafe extern "C" fn(*mut FileSystem, *const u16) -> Status;
type StartFn = unsafe extern "C" fn(*mut FileSystem, u32) -> Status;
type PlainFn = unsafe extern "C" fn(*mut FileSystem);

pub struct WinFsp {
    create: CreateFn,
    set_mount_point: MountFn,
    remove_mount_point: PlainFn,
    start: StartFn,
    stop: PlainFn,
    delete: PlainFn,
}

impl WinFsp {
    pub fn load() -> Result<Self> {
        const MISSING: &str =
            "WinFsp is not installed. It is the free driver that provides the drive \
                               letter. Get it from https://winfsp.dev/rel/ and run this again";
        let mut dir = [0u16; 512];
        let mut bytes = size_of_val(&dir) as u32;
        // SAFETY: the buffer and its byte size match, and strings are NUL-terminated.
        unsafe {
            if RegGetValueW(
                HKEY_LOCAL_MACHINE,
                wide(r"Software\WOW6432Node\WinFsp").as_ptr(),
                wide("InstallDir").as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                dir.as_mut_ptr().cast(),
                &mut bytes,
            ) != 0
            {
                bail!(MISSING);
            }
            let path = format!(
                r"{}\bin\winfsp-x64.dll",
                text(dir.as_ptr()).trim_end_matches('\\')
            );
            let lib = LoadLibraryW(wide(&path).as_ptr());
            if lib.is_null() {
                return Err(std::io::Error::last_os_error()).context(MISSING);
            }
            let get = |name: &std::ffi::CStr| {
                GetProcAddress(lib, name.as_ptr().cast()).with_context(|| {
                    format!("this WinFsp version has no {name:?}; please update it")
                })
            };
            Ok(Self {
                create: transmute::<_, CreateFn>(get(c"FspFileSystemCreate")?),
                set_mount_point: transmute::<_, MountFn>(get(c"FspFileSystemSetMountPoint")?),
                remove_mount_point: transmute::<_, PlainFn>(get(c"FspFileSystemRemoveMountPoint")?),
                start: transmute::<_, StartFn>(get(c"FspFileSystemStartDispatcher")?),
                stop: transmute::<_, PlainFn>(get(c"FspFileSystemStopDispatcher")?),
                delete: transmute::<_, PlainFn>(get(c"FspFileSystemDelete")?),
            })
        }
    }
}

/// Everyone may read; nobody may write.
fn descriptor() -> Result<Vec<u8>> {
    let mut p = null_mut();
    let mut n = 0u32;
    // SAFETY: on success Windows returns an `n`-byte block that LocalFree releases.
    unsafe {
        let sddl = wide("O:BAG:BAD:P(A;;FRFX;;;SY)(A;;FRFX;;;BA)(A;;FRFX;;;WD)");
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut p, &mut n)
            == 0
        {
            return Err(std::io::Error::last_os_error()).context("cannot prepare permissions");
        }
        let v = std::slice::from_raw_parts(p.cast::<u8>(), n as usize).to_vec();
        LocalFree(p);
        Ok(v)
    }
}

fn choose_letter(want: Option<&str>) -> Result<char> {
    // SAFETY: takes no arguments.
    let taken = unsafe { GetLogicalDrives() };
    let busy = |c: char| taken & (1 << (c as u32 - 'A' as u32)) != 0;
    match want {
        None => ('M'..='Z')
            .chain('D'..='L')
            .find(|c| !busy(*c))
            .context("no drive letter is free"),
        Some(w) => {
            let c = w.trim_end_matches(['\\', ':']).to_ascii_uppercase();
            match c.chars().next() {
                Some(l) if c.len() == 1 && l.is_ascii_uppercase() => {
                    if busy(l) {
                        bail!("{l}: is already in use. Pick another letter");
                    }
                    Ok(l)
                }
                _ => bail!("\"{w}\" is not a drive letter. Use something like M:"),
            }
        }
    }
}

static STOP: OnceLock<Mutex<mpsc::Sender<()>>> = OnceLock::new();

unsafe extern "system" fn on_console_event(kind: u32) -> i32 {
    if let Some(tx) = STOP.get().and_then(|m| m.lock().ok()) {
        let _ = tx.send(());
    }
    // Windows ends the process when this returns for anything except Ctrl+C and
    // Ctrl+Break, so leave time to remove the drive letter.
    if kind > 1 {
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
    1
}

/// A connected drive. Dropping it removes the drive letter.
pub struct Mounted {
    api: WinFsp,
    fs: *mut FileSystem,
    /// Used by WinFsp's threads through `fs`, so it must outlive them.
    _state: Box<State>,
    started: bool,
    pub letter: char,
    /// Whether every program sees the letter, File Explorer included.
    pub shared: bool,
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // SAFETY: `fs` came from WinFsp and is deleted only here. No callback runs
        // after `stop` and `delete` return, and `_state` is freed after that.
        unsafe {
            if self.started {
                (self.api.remove_mount_point)(self.fs);
                (self.api.stop)(self.fs);
            }
            (self.api.delete)(self.fs);
        }
    }
}

pub fn start(api: WinFsp, vol: Volume, want: Option<&str>) -> Result<Mounted> {
    let letter = choose_letter(want)?;
    // SAFETY: zero is valid for every field.
    let mut p: VolumeParams = unsafe { zeroed() };
    p.sector_size = 4096;
    p.sectors_per_unit = 1;
    p.max_component = 255;
    p.serial = 0x4150_4653;
    // Nothing changes on a read-only drive, so Windows may cache indefinitely.
    p.info_timeout = u32::MAX;
    p.flags = CASE_PRESERVED
        | UNICODE
        | PERSISTENT_ACLS
        | READ_ONLY
        | POST_CLEANUP_WHEN_MODIFIED
        | CONTEXT_IS_PER_HANDLE;
    for (d, s) in p.fs_name.iter_mut().zip("APFS".encode_utf16()) {
        *d = s;
    }
    let state = Box::new(State {
        inner: Mutex::new(Inner {
            view: View::new(vol),
            errors: 0,
        }),
        descriptor: descriptor()?,
    });
    let check = |st: Status, what: &str| -> Result<()> {
        if st < 0 {
            bail!("{what} (WinFsp status 0x{:08X})", st as u32);
        }
        Ok(())
    };
    // SAFETY: the pointers are valid for each call, and `Mounted` keeps `state`
    // alive for as long as the file system exists.
    unsafe {
        let mut fs: *mut FileSystem = null_mut();
        check(
            (api.create)(wide("WinFsp.Disk").as_ptr(), &p, &INTERFACE, &mut fs),
            "WinFsp could not create the drive. If it was just installed, restart Windows",
        )?;
        (*fs).user = &*state;
        let mut m = Mounted {
            api,
            fs,
            _state: state,
            started: false,
            letter,
            shared: true,
        };
        // A letter made the usual way by an administrator is hidden from File
        // Explorer. The \\.\ form goes through the Mount Manager and is visible to
        // everyone, but only administrators may use it.
        let mut st = (m.api.set_mount_point)(fs, wide(&format!(r"\\.\{letter}:")).as_ptr());
        if st < 0 {
            m.shared = false;
            st = (m.api.set_mount_point)(fs, wide(&format!("{letter}:")).as_ptr());
        }
        check(st, "could not assign the drive letter")?;
        check((m.api.start)(fs, 0), "could not start the drive")?;
        m.started = true;
        Ok(m)
    }
}

/// The command-line version: connects, then waits for Ctrl+C.
pub fn run(api: WinFsp, vol: Volume, want: Option<&str>) -> Result<()> {
    let name: String = vol.name.chars().filter(|c| !c.is_control()).collect();
    let (tx, rx) = mpsc::channel();
    let _ = STOP.set(Mutex::new(tx));
    let m = start(api, vol, want)?;
    let letter = m.letter;
    // SAFETY: the handler is a plain function that lives as long as the program.
    unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
    println!("\"{name}\" is now drive {letter}: (read-only)");
    if !m.shared {
        println!("If it does not show in File Explorer, run this from Terminal (Admin).");
    }
    println!("Keep this window open. Press Ctrl+C to disconnect the drive.\n\n{NOTICE}");
    let _ = rx.recv();
    println!("Disconnecting...");
    drop(m);
    println!("Drive {letter}: is disconnected. You can unplug it now.");
    Ok(())
}
