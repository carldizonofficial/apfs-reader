//! The window, using Windows' own controls.
use crate::jobs::*;
use apfsread::{
    copy::Report,
    discover::{Found, Place},
    mount::NOTICE,
    volume::{Entry, Kind, ROOT},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, Arc,
    },
};
use unicode_normalization::UnicodeNormalization;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS},
        Graphics::Gdi::*,
        Storage::FileSystem::{
            GetDiskFreeSpaceExW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        },
        System::{
            Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED},
            LibraryLoader::GetModuleHandleW,
            Threading::CreateMutexW,
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::{
            Controls::*,
            HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const DRIVES: i32 = 101;
const REFRESH: i32 = 102;
const CONNECT: i32 = 103;
const UP: i32 = 104;
const PATH: i32 = 105;
const FIND: i32 = 106;
const SEARCH: i32 = 107;
const LIST: i32 = 108;
const COPY: i32 = 109;
const STATUS: i32 = 110;
const BAR: i32 = 111;
const CANCEL: i32 = 112;
const ABOUT: i32 = 113;
const RESCAN_TIMER: usize = 1;
const CLOSE_TIMER: usize = 2;
const CLASS: windows_sys::core::PCWSTR = w!("APFSReaderWindow");

#[derive(Clone, Copy, PartialEq)]
enum Letter {
    Off,
    Changing,
    On(char),
}

/// Everything the window knows. Fields are borrowed only for a moment, and never
/// while calling Windows, which can call straight back into this code.
struct Ui {
    hwnd: HWND,
    font: Cell<HFONT>,
    only: Option<Place>,
    reply: Reply,
    events: mpsc::Receiver<Event>,
    ask: mpsc::Sender<Ask>,
    drives: RefCell<Vec<Found>>,
    current: RefCell<Option<Found>>,
    path: RefCell<Vec<Step>>,
    rows: RefCell<Vec<Row>>,
    sort: Cell<(i32, bool)>,
    /// Identifies the newest listing or search, so late answers are ignored.
    id: Cell<u64>,
    searching: Cell<bool>,
    results: Cell<bool>,
    search_stop: RefCell<Arc<AtomicBool>>,
    copy_stop: RefCell<Option<Arc<AtomicBool>>>,
    copy_dest: RefCell<PathBuf>,
    letter: Cell<Letter>,
    mount: RefCell<Option<mpsc::Sender<()>>>,
    icons: RefCell<HashMap<String, (i32, String)>>,
    text: RefCell<Vec<u16>>,
    closing: Cell<bool>,
}

thread_local!(static UI: Cell<Option<&'static Ui>> = const { Cell::new(None) });

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Names come from the drive, so make control codes visible. macOS often stores
/// accents as separate characters, which Windows draws badly, so join them.
fn clean(s: &str) -> String {
    s.nfc()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

fn size(n: u64) -> String {
    let mut v = n as f64;
    // 1024-based, as File Explorer shows it.
    for u in ["bytes", "KB", "MB", "GB"] {
        if v < 1000.0 {
            return if u == "bytes" {
                format!("{n} bytes")
            } else {
                format!("{v:.1} {u}")
            };
        }
        v /= 1024.0;
    }
    format!("{v:.2} TB")
}

fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

fn date(ns: u64) -> String {
    if ns == 0 {
        return String::new();
    }
    let t = ns / 100 + 116_444_736_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    // SAFETY: every buffer is passed with its length in characters.
    unsafe {
        let (mut utc, mut st): (SYSTEMTIME, SYSTEMTIME) = (zeroed(), zeroed());
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut st) == 0
        {
            return String::new();
        }
        let (mut d, mut h) = ([0u16; 80], [0u16; 80]);
        GetDateFormatEx(
            null(),
            DATE_SHORTDATE,
            &st,
            null(),
            d.as_mut_ptr(),
            80,
            null(),
        );
        GetTimeFormatEx(null(), TIME_NOSECONDS, &st, null(), h.as_mut_ptr(), 80);
        format!("{} {}", text(&d), text(&h))
    }
}

fn text(b: &[u16]) -> String {
    String::from_utf16_lossy(b.split(|c| *c == 0).next().unwrap_or(&[]))
}

// SAFETY for the small wrappers below: they pass live, NUL-terminated buffers and
// handles belonging to this window, on the thread that created it.
impl Ui {
    fn item(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(self.hwnd, id) }
    }
    fn send(&self, id: i32, msg: u32, w: usize, l: isize) -> isize {
        unsafe { SendMessageW(self.item(id), msg, w, l) }
    }
    fn set_text(&self, id: i32, s: &str) {
        unsafe { SetWindowTextW(self.item(id), wide(s).as_ptr()) };
    }
    fn get_text(&self, id: i32) -> String {
        let mut b = [0u16; 512];
        unsafe { GetWindowTextW(self.item(id), b.as_mut_ptr(), 512) };
        text(&b)
    }
    fn enable(&self, id: i32, on: bool) {
        unsafe { EnableWindow(self.item(id), on as i32) };
    }
    fn show(&self, id: i32, on: bool) {
        unsafe { ShowWindow(self.item(id), if on { SW_SHOW } else { SW_HIDE }) };
    }
    fn status(&self, s: &str) {
        self.set_text(STATUS, s);
    }
    fn message(&self, s: &str, flags: u32) -> i32 {
        unsafe { MessageBoxW(self.hwnd, wide(s).as_ptr(), w!("APFS Reader"), flags) }
    }
    fn dpi(&self, n: i32) -> i32 {
        n * unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32 / 96
    }
    fn copying(&self) -> bool {
        self.copy_stop.borrow().is_some()
    }

    fn create_controls(&self) {
        let make = |class, label: &str, style: u32, ex: u32, id: i32| unsafe {
            CreateWindowExW(
                ex,
                class,
                wide(label).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                self.hwnd,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        let button = |label, id| make(w!("BUTTON"), label, WS_TABSTOP, 0, id);
        make(
            w!("COMBOBOX"),
            "",
            WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            0,
            DRIVES,
        );
        button("Refresh", REFRESH);
        button("Connect to File Explorer", CONNECT);
        button("About", ABOUT);
        button("Up", UP);
        make(
            w!("EDIT"),
            "",
            ES_READONLY as u32 | ES_AUTOHSCROLL as u32,
            WS_EX_CLIENTEDGE,
            PATH,
        );
        make(
            w!("EDIT"),
            "",
            WS_TABSTOP | ES_AUTOHSCROLL as u32,
            WS_EX_CLIENTEDGE,
            FIND,
        );
        button("Search", SEARCH);
        make(
            WC_LISTVIEWW,
            "Files",
            WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS,
            WS_EX_CLIENTEDGE,
            LIST,
        );
        button("Copy to this PC...", COPY);
        make(
            w!("STATIC"),
            "",
            0x80 | 0x4000, /* SS_NOPREFIX, SS_ENDELLIPSIS */
            0,
            STATUS,
        );
        make(w!("msctls_progress32"), "", 0, 0, BAR);
        button("Cancel", CANCEL);
        self.show(BAR, false);
        self.show(CANCEL, false);
        self.send(BAR, PBM_SETRANGE32, 0, 1000);
        self.send(
            FIND,
            EM_SETCUEBANNER,
            1,
            w!("Find by name in this folder") as isize,
        );
        self.send(FIND, EM_LIMITTEXT, 200, 0);
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP;
        self.send(LIST, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, ex as isize);
        unsafe { SetWindowTheme(self.item(LIST), w!("Explorer"), null()) };
        for (i, (name, width)) in [
            ("Name", 330),
            ("Modified", 150),
            ("Type", 150),
            ("Size", 95),
        ]
        .iter()
        .enumerate()
        {
            self.add_column(i, name, self.dpi(*width));
        }
        let mut info: SHFILEINFOW = unsafe { zeroed() };
        let images = unsafe {
            SHGetFileInfoW(
                w!("x"),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_USEFILEATTRIBUTES | SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
            )
        };
        self.send(
            LIST,
            LVM_SETIMAGELIST,
            LVSIL_SMALL as usize,
            images as isize,
        );
        self.set_font();
        self.buttons();
    }

    fn add_column(&self, i: usize, name: &str, width: i32) {
        let mut t = wide(name);
        let mut c: LVCOLUMNW = unsafe { zeroed() };
        c.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_FMT;
        c.fmt = if name == "Size" {
            LVCFMT_RIGHT
        } else {
            LVCFMT_LEFT
        };
        c.cx = width;
        c.pszText = t.as_mut_ptr();
        self.send(LIST, LVM_INSERTCOLUMNW, i, &c as *const _ as isize);
    }

    fn set_font(&self) {
        unsafe {
            let mut m: NONCLIENTMETRICSW = zeroed();
            m.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                m.cbSize,
                &mut m as *mut _ as _,
                0,
                dpi,
            );
            let font = CreateFontIndirectW(&m.lfMessageFont);
            for id in DRIVES..=ABOUT {
                self.send(id, WM_SETFONT, font as usize, 1);
            }
            let old = self.font.replace(font);
            if !old.is_null() {
                DeleteObject(old);
            }
        }
    }

    fn layout(&self) {
        let mut r: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(self.hwnd, &mut r) };
        let d = |n| self.dpi(n);
        let (m, g, h) = (d(12), d(8), d(28));
        let right = r.right - m;
        let place = |id: i32, x: i32, y: i32, w: i32, h: i32| unsafe {
            SetWindowPos(
                self.item(id),
                null_mut(),
                x,
                y,
                w.max(0),
                h.max(0),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        let (about, connect, refresh) = (d(70), d(190), d(80));
        let drives = right - m - about - connect - refresh - 3 * g;
        place(DRIVES, m, m + d(2), drives, d(300));
        place(REFRESH, m + drives + g, m, refresh, h);
        place(CONNECT, m + drives + refresh + 2 * g, m, connect, h);
        place(ABOUT, right - about, m, about, h);
        let y = m + h + g;
        let (up, find, search) = (d(50), d(210), d(80));
        place(UP, m, y, up, h);
        place(
            PATH,
            m + up + g,
            y + d(1),
            right - m - up - find - search - 3 * g,
            h - d(2),
        );
        place(FIND, right - search - g - find, y + d(1), find, h - d(2));
        place(SEARCH, right - search, y, search, h);
        let foot = r.bottom - m - h;
        let top = y + h + g;
        place(LIST, m, top, right - m, foot - g - top);
        let copy = d(170);
        place(COPY, right - copy, foot, copy, h);
        let mut end = right - copy - g;
        if unsafe { GetWindowLongW(self.item(CANCEL), GWL_STYLE) } as u32 & WS_VISIBLE != 0 {
            place(CANCEL, end - d(80), foot, d(80), h);
            end -= d(80) + g;
        }
        if unsafe { GetWindowLongW(self.item(BAR), GWL_STYLE) } as u32 & WS_VISIBLE != 0 {
            place(BAR, end - d(170), foot + d(6), d(170), h - d(12));
            end -= d(170) + g;
        }
        place(STATUS, m, foot + d(6), end - m, h - d(6));
        unsafe { InvalidateRect(self.item(STATUS), null(), 1) };
    }

    /// Brings every button in line with what is going on.
    fn buttons(&self) {
        let cur = self.current.borrow().as_ref().map(|f| f.problem.is_none());
        let ready = cur == Some(true);
        let letter = self.letter.get();
        self.enable(
            CONNECT,
            matches!(letter, Letter::On(_)) || (ready && letter == Letter::Off),
        );
        self.set_text(
            CONNECT,
            &match letter {
                Letter::Off => "Connect to File Explorer".to_string(),
                Letter::Changing => "Please wait...".into(),
                Letter::On(c) => format!("Disconnect {c}:"),
            },
        );
        self.enable(
            UP,
            ready && (self.results.get() || !self.path.borrow().is_empty()),
        );
        self.enable(FIND, ready);
        self.enable(SEARCH, ready);
        self.set_text(
            SEARCH,
            if self.searching.get() {
                "Stop"
            } else {
                "Search"
            },
        );
        let picked = self.send(LIST, LVM_GETSELECTEDCOUNT, 0, 0) as u64;
        let any = picked > 0 || !self.results.get();
        self.enable(COPY, ready && any && !self.copying());
        self.set_text(
            COPY,
            &if picked > 0 {
                format!("Copy {}...", plural(picked, "item", "items"))
            } else if self.results.get() {
                "Copy selected...".into()
            } else if self.path.borrow().is_empty() {
                "Copy whole drive...".into()
            } else {
                "Copy this folder...".into()
            },
        );
    }

    fn scan(&self) {
        let _ = self.ask.send(Ask::Scan(self.only.clone()));
    }

    fn scanned(&self, res: anyhow::Result<apfsread::discover::Scan>) {
        let scan = match res {
            Ok(s) => s,
            Err(e) => {
                self.status(&format!("Could not look for drives: {e:#}"));
                return;
            }
        };
        let key = |l: &[Found]| {
            l.iter()
                .map(|f| (f.target.clone(), f.name.clone()))
                .collect::<Vec<_>>()
        };
        let same = key(&self.drives.borrow()) == key(&scan.found);
        if !same || scan.found.is_empty() {
            let old = self.current.borrow().as_ref().map(|f| f.target.uuid);
            self.send(DRIVES, CB_RESETCONTENT, 0, 0);
            for f in &scan.found {
                let note = match &f.problem {
                    None => String::new(),
                    Some(_) if f.encrypted => ", password-protected".into(),
                    Some(_) => ", system volume".into(),
                };
                let label = format!(
                    "{}   ({}, {}{note})",
                    clean(&f.name),
                    clean(&f.disk),
                    size(f.disk_size)
                );
                self.send(DRIVES, CB_ADDSTRING, 0, wide(&label).as_ptr() as isize);
            }
            // Keep the drive that was selected, or pick the first readable one.
            let pick = scan
                .found
                .iter()
                .position(|f| Some(f.target.uuid) == old)
                .or_else(|| scan.found.iter().position(|f| f.problem.is_none()))
                .or(if scan.found.is_empty() { None } else { Some(0) });
            let kept = pick.is_some_and(|i| {
                Some(&scan.found[i].target) == self.current.borrow().as_ref().map(|f| &f.target)
            });
            *self.drives.borrow_mut() = scan.found;
            if let Some(i) = pick {
                self.send(DRIVES, CB_SETCURSEL, i, 0);
            }
            if !kept {
                self.choose(pick);
            }
        }
        if self.drives.borrow().is_empty() && !self.copying() {
            self.status(&if let Some((disk, e)) = scan.broken.first() {
                format!("{disk} has a Mac drive on it that cannot be read: {e:#}")
            } else if let Some(e) = scan.denied.filter(|_| scan.disks == 0) {
                format!("{e:#}")
            } else {
                "No Mac drive found. Plug one in and it will appear here.".into()
            });
        }
        self.buttons();
    }

    fn choose(&self, i: Option<usize>) {
        let found = i.and_then(|i| self.drives.borrow().get(i).cloned());
        let same = found.as_ref().map(|f| f.target.uuid)
            == self.current.borrow().as_ref().map(|f| f.target.uuid);
        if !same {
            self.disconnect();
        }
        self.stop_search();
        let _ = self
            .ask
            .send(Ask::Choose(found.as_ref().map(|f| f.target.clone())));
        let problem = found.as_ref().and_then(|f| f.problem.clone());
        let ready = found.is_some() && problem.is_none();
        *self.current.borrow_mut() = found;
        self.path.borrow_mut().clear();
        if ready {
            self.go();
        } else {
            self.id.set(self.id.get() + 1);
            self.results.set(false);
            self.set_rows(vec![]);
            self.set_text(PATH, "");
            if let Some(p) = problem {
                self.status(&format!("Cannot open this one: {p}"));
            }
        }
        self.buttons();
    }

    /// Loads the folder that `path` points to.
    fn go(&self) {
        self.stop_search();
        self.id.set(self.id.get() + 1);
        if self.results.replace(false) {
            self.send(LIST, LVM_DELETECOLUMN, 4, 0);
        }
        self.set_rows(vec![]);
        let ino = self.path.borrow().last().map_or(ROOT, |s| s.entry.ino);
        let _ = self.ask.send(Ask::List {
            id: self.id.get(),
            ino,
        });
        self.set_text(PATH, &self.title(&self.path.borrow()));
        if !self.copying() {
            self.status("Loading...");
        }
        self.buttons();
    }

    fn title(&self, path: &[Step]) -> String {
        let drive = self
            .current
            .borrow()
            .as_ref()
            .map_or(String::new(), |f| clean(&f.name));
        path.iter()
            .fold(drive, |s, p| s + "  \u{203a}  " + &clean(&p.entry.name))
    }

    fn up(&self) {
        if self.results.get() || self.path.borrow_mut().pop().is_some() {
            self.go();
        }
    }

    fn set_rows(&self, rows: Vec<Row>) {
        *self.rows.borrow_mut() = rows;
        self.sort_rows();
        self.send(
            LIST,
            LVM_SETITEMSTATE,
            usize::MAX,
            &self.no_selection() as *const _ as isize,
        );
        self.refresh_list();
        self.send(LIST, LVM_ENSUREVISIBLE, 0, 0);
    }

    fn no_selection(&self) -> LVITEMW {
        let mut it: LVITEMW = unsafe { zeroed() };
        it.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
        it
    }

    fn refresh_list(&self) {
        let n = self.rows.borrow().len();
        self.send(LIST, LVM_SETITEMCOUNT, n, LVSICF_NOSCROLL as isize);
        unsafe { InvalidateRect(self.item(LIST), null(), 1) };
    }

    fn sort_rows(&self) {
        let (col, down) = self.sort.get();
        let rows = std::mem::take(&mut *self.rows.borrow_mut());
        // Windows' own order, where "2" comes before "10".
        let mut keyed: Vec<_> = rows
            .into_iter()
            .map(|r| (wide(&r.step.entry.name), r))
            .collect();
        keyed.sort_by(|a, b| unsafe { StrCmpLogicalW(a.0.as_ptr(), b.0.as_ptr()) }.cmp(&0));
        if col == 0 && down {
            keyed.reverse();
        }
        let mut rows: Vec<Row> = keyed.into_iter().map(|k| k.1).collect();
        let types: HashMap<u64, String> = if col == 2 {
            rows.iter()
                .map(|r| (r.step.entry.ino, self.kind(r).1))
                .collect()
        } else {
            HashMap::new()
        };
        rows.sort_by(|a, b| {
            let o = match col {
                1 => a.mtime.cmp(&b.mtime),
                2 => types
                    .get(&a.step.entry.ino)
                    .cmp(&types.get(&b.step.entry.ino)),
                3 => a.size.cmp(&b.size),
                4 => self
                    .title(a.folder.as_deref().map_or(&[], |v| v))
                    .cmp(&self.title(b.folder.as_deref().map_or(&[], |v| v))),
                _ => std::cmp::Ordering::Equal,
            };
            let o = if down && col != 0 { o.reverse() } else { o };
            // Folders stay on top, as in File Explorer.
            (a.step.entry.kind != Kind::Dir)
                .cmp(&(b.step.entry.kind != Kind::Dir))
                .then(o)
        });
        *self.rows.borrow_mut() = rows;
        let head = self.send(LIST, LVM_GETHEADER, 0, 0) as HWND;
        for i in 0..5 {
            let mut h: HDITEMW = unsafe { zeroed() };
            h.mask = HDI_FORMAT;
            let p = &mut h as *mut _ as isize;
            if unsafe { SendMessageW(head, HDM_GETITEMW, i, p) } != 0 {
                h.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
                if i as i32 == col {
                    h.fmt |= if down { HDF_SORTDOWN } else { HDF_SORTUP };
                }
                unsafe { SendMessageW(head, HDM_SETITEMW, i, &h as *const _ as isize) };
            }
        }
    }

    /// Windows' own icon number and type name for a row.
    fn kind(&self, r: &Row) -> (i32, String) {
        let e = &r.step.entry;
        let (key, attr) = match e.kind {
            Kind::Dir => ("\\".to_string(), FILE_ATTRIBUTE_DIRECTORY),
            _ => {
                let ext = e
                    .name
                    .rsplit_once('.')
                    .filter(|p| !p.0.is_empty())
                    .map_or("", |p| p.1);
                let ok = ext.len() <= 16 && ext.chars().all(char::is_alphanumeric);
                (
                    if ok {
                        ext.to_lowercase()
                    } else {
                        String::new()
                    },
                    FILE_ATTRIBUTE_NORMAL,
                )
            }
        };
        if let Some(v) = self.icons.borrow().get(&key) {
            return self.named(e, v.clone());
        }
        let name = if e.kind == Kind::Dir {
            "folder".into()
        } else {
            format!("x.{key}")
        };
        let v = unsafe {
            let mut i: SHFILEINFOW = zeroed();
            let flags =
                SHGFI_USEFILEATTRIBUTES | SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_TYPENAME;
            SHGetFileInfoW(
                wide(&name).as_ptr(),
                attr,
                &mut i,
                size_of::<SHFILEINFOW>() as u32,
                flags,
            );
            (i.iIcon, text(&{ i.szTypeName }))
        };
        self.icons.borrow_mut().insert(key, v.clone());
        self.named(e, v)
    }

    fn named(&self, e: &Entry, v: (i32, String)) -> (i32, String) {
        match e.kind {
            Kind::Symlink => (v.0, "Link (not copied)".into()),
            Kind::Other => (v.0, "Special file (not copied)".into()),
            _ => v,
        }
    }

    fn cell(&self, it: &mut LVITEMW) {
        let row = self.rows.borrow().get(it.iItem as usize).cloned();
        let Some(r) = row else { return };
        if it.mask & LVIF_IMAGE != 0 {
            it.iImage = self.kind(&r).0;
        }
        if it.mask & LVIF_TEXT != 0 {
            let s = match it.iSubItem {
                0 => clean(&r.step.entry.name),
                1 => date(r.mtime),
                2 if r.error => "Damaged".into(),
                2 => self.kind(&r).1,
                3 if r.step.entry.kind == Kind::File && !r.error => size(r.size),
                4 => r.folder.as_ref().map_or(String::new(), |f| self.title(f)),
                _ => String::new(),
            };
            // The list reads this before it asks for the next cell.
            let mut b = self.text.borrow_mut();
            *b = wide(&s);
            it.pszText = b.as_mut_ptr();
        }
    }

    fn selected(&self) -> Vec<Row> {
        let mut out = Vec::new();
        let mut i = -1isize;
        loop {
            i = self.send(LIST, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            if i < 0 {
                return out;
            }
            if let Some(r) = self.rows.borrow().get(i as usize) {
                out.push(r.clone());
            }
        }
    }

    fn activate(&self) {
        let Some(r) = self.selected().into_iter().next() else {
            return;
        };
        let base = r
            .folder
            .as_ref()
            .map_or_else(|| self.path.borrow().clone(), |f| (**f).clone());
        match r.step.entry.kind {
            Kind::Dir => {
                let mut p = base;
                p.push(r.step);
                *self.path.borrow_mut() = p;
                self.go();
            }
            Kind::File => {
                let Letter::On(c) = self.letter.get() else {
                    self.status("To open files directly, choose \"Connect to File Explorer\" first. Or copy the file.");
                    return;
                };
                let mut p = format!("{c}:");
                for s in base.iter().chain([&r.step]) {
                    p = p + "\\" + &s.win;
                }
                self.explorer(&p);
            }
            _ => self.status("Links and special files cannot be opened here."),
        }
    }

    /// Hands a path to File Explorer. Going through Explorer means the file opens
    /// without this program's administrator rights.
    fn explorer(&self, path: &str) {
        let args = wide(&format!("\"{path}\""));
        unsafe {
            ShellExecuteW(
                self.hwnd,
                w!("open"),
                w!("explorer.exe"),
                args.as_ptr(),
                null(),
                SW_SHOWNORMAL,
            )
        };
    }

    fn stop_search(&self) {
        self.search_stop.borrow().store(true, Relaxed);
        self.searching.set(false);
    }

    fn search(&self) {
        if self.searching.get() {
            self.search_stop.borrow().store(true, Relaxed);
            return;
        }
        let want = self.get_text(FIND).trim().to_string();
        let Some(target) = self.current.borrow().as_ref().map(|f| f.target.clone()) else {
            return;
        };
        if want.is_empty() {
            if self.results.get() {
                self.go();
            }
            return;
        }
        self.stop_search();
        let stop = Arc::new(AtomicBool::new(false));
        *self.search_stop.borrow_mut() = stop.clone();
        self.id.set(self.id.get() + 1);
        self.searching.set(true);
        if !self.results.replace(true) {
            self.add_column(4, "In folder", self.dpi(260));
        }
        self.set_rows(vec![]);
        let path = self.path.borrow().clone();
        self.set_text(PATH, &format!("\"{want}\" in {}", self.title(&path)));
        self.buttons();
        search(self.reply.clone(), self.id.get(), target, path, want, stop);
    }

    fn copy(&self) {
        if self.copying() {
            return;
        }
        let picked = self.selected();
        let Some(target) = self.current.borrow().as_ref().map(|f| f.target.clone()) else {
            return;
        };
        let path = self.path.borrow().clone();
        let mac = |p: &[Step]| {
            p.iter()
                .map(|s| format!("/{}", s.entry.name))
                .collect::<String>()
        };
        let (items, parent) = if picked.is_empty() {
            match path.split_last() {
                None => (
                    vec![Entry {
                        name: String::new(),
                        ino: ROOT,
                        kind: Kind::Dir,
                    }],
                    String::new(),
                ),
                Some((here, above)) => (vec![here.entry.clone()], mac(above)),
            }
        } else {
            let from = picked[0].folder.as_ref().map_or(path, |f| (**f).clone());
            (
                picked.into_iter().map(|r| r.step.entry).collect(),
                mac(&from),
            )
        };
        let Some(dest) = self.pick_folder() else {
            return;
        };
        if let Letter::On(c) = self.letter.get() {
            if dest
                .to_string_lossy()
                .to_uppercase()
                .starts_with(&format!("{c}:"))
            {
                self.message("That folder is on the Mac drive, which is read-only. Choose a folder on this PC.", MB_ICONINFORMATION);
                return;
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        *self.copy_stop.borrow_mut() = Some(stop.clone());
        *self.copy_dest.borrow_mut() = dest.clone();
        self.show(BAR, true);
        self.show(CANCEL, true);
        self.enable(CANCEL, true);
        self.send(BAR, PBM_SETPOS, 0, 0);
        self.status("Counting files...");
        self.layout();
        self.buttons();
        let hwnd = self.hwnd as isize;
        let at = wide(&dest.to_string_lossy());
        let enough = move |need: u64| unsafe {
            let mut free = 0u64;
            if GetDiskFreeSpaceExW(at.as_ptr(), &mut free, null_mut(), null_mut()) == 0
                || free >= need
            {
                return true;
            }
            let s = format!(
                "This needs about {}, but only {} is free there.\n\nCopy as much as fits anyway? \
                 Files you already copied there earlier are skipped, so you may need less.",
                size(need),
                size(free)
            );
            MessageBoxW(
                hwnd as HWND,
                wide(&s).as_ptr(),
                w!("APFS Reader"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            ) == IDYES
        };
        copy(
            self.reply.clone(),
            CopyJob {
                target,
                items,
                parent,
                dest,
            },
            stop,
            enough,
        );
    }

    fn pick_folder(&self) -> Option<PathBuf> {
        unsafe {
            let mut b: BROWSEINFOW = zeroed();
            b.hwndOwner = self.hwnd;
            b.lpszTitle = w!("Choose where to copy to on this PC");
            b.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let id = SHBrowseForFolderW(&b);
            if id.is_null() {
                return None;
            }
            let mut p = [0u16; 4096];
            let ok = SHGetPathFromIDListEx(id, p.as_mut_ptr(), p.len() as u32, 0);
            CoTaskMemFree(id as _);
            (ok != 0).then(|| PathBuf::from(text(&p)))
        }
    }

    fn copied(&self, res: anyhow::Result<Report>) {
        *self.copy_stop.borrow_mut() = None;
        self.show(BAR, false);
        self.show(CANCEL, false);
        self.layout();
        self.buttons();
        if self.closing.get() {
            return;
        }
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                self.status("The copy did not finish.");
                self.message(&format!("The copy did not finish.\n\n{e:#}"), MB_ICONERROR);
                return;
            }
        };
        let dest = self.copy_dest.borrow().clone();
        let mut s = format!(
            "Copied {} ({}).",
            plural(r.files, "file", "files"),
            size(r.bytes)
        );
        if r.already > 0 {
            s += &format!(
                " {} already there.",
                plural(r.already, "file was", "files were")
            );
        }
        match r.stopped.as_deref() {
            Some("cancelled") => {
                s = format!("Cancelled. {s} Copy again to the same folder to continue.")
            }
            Some(why) => s = format!("Stopped because {why}. {s}"),
            None => {}
        }
        self.status(&s);
        let cancelled = r.stopped.as_deref() == Some("cancelled");
        if r.failed.is_empty()
            && (cancelled || (r.renamed.is_empty() && r.skipped.is_empty() && r.stopped.is_none()))
        {
            return;
        }
        let report = save_report(&r, &dest);
        for (n, one, many) in [
            (
                r.failed.len(),
                "file could not be copied",
                "files could not be copied",
            ),
            (
                r.renamed.len(),
                "name was changed to suit Windows",
                "names were changed to suit Windows",
            ),
            (
                r.skipped.len(),
                "link was not copied",
                "links or special files were not copied",
            ),
        ] {
            if n > 0 {
                s += &format!("\n\u{2022} {}", plural(n as u64, one, many));
            }
        }
        match report {
            Some(Ok(p)) => s += &format!("\n\nThe full list is in:\n{}", p.display()),
            Some(Err(e)) => s += &format!("\n\nThe full list could not be saved: {e}"),
            None => {}
        }
        self.message(
            &s,
            if r.failed.is_empty() {
                MB_ICONINFORMATION
            } else {
                MB_ICONWARNING
            },
        );
    }

    fn connect(&self) {
        match self.letter.get() {
            Letter::On(_) => self.disconnect(),
            Letter::Changing => {}
            Letter::Off => {
                let Some(f) = self.current.borrow().clone() else {
                    return;
                };
                self.letter.set(Letter::Changing);
                *self.mount.borrow_mut() = Some(connect(self.reply.clone(), &f));
            }
        }
        self.buttons();
    }

    fn disconnect(&self) {
        if self.mount.borrow_mut().take().is_some() {
            self.letter.set(Letter::Changing);
        }
    }

    fn handle(&self, e: Event) {
        match e {
            Event::Scanned(r) => self.scanned(r),
            Event::Listed { id, rows } if id == self.id.get() => {
                let msg = match rows {
                    Ok(rows) => {
                        let dirs = rows
                            .iter()
                            .filter(|r| r.step.entry.kind == Kind::Dir)
                            .count() as u64;
                        let files = rows.len() as u64 - dirs;
                        self.set_rows(rows);
                        format!(
                            "{}, {}",
                            plural(dirs, "folder", "folders"),
                            plural(files, "file", "files")
                        )
                    }
                    Err(e) => format!("Could not read this folder: {e:#}"),
                };
                if !self.copying() {
                    self.status(&msg);
                }
                self.buttons();
            }
            Event::Hits { id, rows, folders } if id == self.id.get() => {
                if !rows.is_empty() {
                    self.rows.borrow_mut().extend(rows);
                    self.refresh_list();
                }
                if !self.copying() {
                    let n = self.rows.borrow().len() as u64;
                    self.status(&format!(
                        "Searching... {} found in {}",
                        count(n),
                        plural(folders, "folder", "folders")
                    ));
                }
            }
            Event::SearchDone {
                id,
                folders,
                unreadable,
                limit,
            } if id == self.id.get() => {
                let stopped = self.search_stop.borrow().load(Relaxed);
                self.searching.set(false);
                self.sort_rows();
                self.refresh_list();
                let n = self.rows.borrow().len() as u64;
                let mut s = format!(
                    "{} found in {}",
                    count(n),
                    plural(folders, "folder", "folders")
                );
                if limit {
                    s += " (showing the first ones only; try a longer name)";
                } else if stopped {
                    s += " (stopped early)";
                }
                if unreadable > 0 {
                    s += &format!(
                        ", {} could not be read",
                        plural(unreadable, "folder", "folders")
                    );
                }
                if !self.copying() {
                    self.status(&s);
                }
                self.buttons();
            }
            Event::Counting { files } => {
                self.status(&format!("Counting files... {}", count(files)))
            }
            Event::Copying {
                done,
                total,
                rate,
                name,
            } => {
                let part = (done as f64 / total.max(1) as f64 * 1000.0).min(1000.0);
                self.send(BAR, PBM_SETPOS, part as usize, 0);
                let name = name.rsplit('/').next().unwrap_or("");
                self.status(&format!(
                    "{} of {}  ({}/s)  {}",
                    size(done),
                    size(total),
                    size(rate),
                    clean(name)
                ));
            }
            Event::Copied(r) => self.copied(r),
            Event::Mounted { letter, shared } => {
                // It may have been cancelled while it was still connecting.
                if self.mount.borrow().is_some() {
                    self.letter.set(Letter::On(letter));
                    if !self.copying() {
                        self.status(&format!("Connected as drive {letter}: (read-only). Closing this window disconnects it."));
                    }
                    if shared {
                        self.explorer(&format!("{letter}:\\"));
                    }
                }
                self.buttons();
            }
            Event::MountFailed(e) => {
                self.mount.borrow_mut().take();
                self.letter.set(Letter::Off);
                self.buttons();
                if !self.closing.get() {
                    self.message(
                        &format!("The drive could not be connected.\n\n{e}"),
                        MB_ICONERROR,
                    );
                }
            }
            Event::Unmounted => {
                self.letter.set(Letter::Off);
                if !self.copying() {
                    self.status("Disconnected.");
                }
                self.buttons();
            }
            _ => {} // An answer to something that is no longer on screen.
        }
        if self.closing.get() {
            self.try_close();
        }
    }

    fn close(&self) {
        if self.closing.get() {
            return;
        }
        if self.copying()
            && self.message(
                "Files are still being copied. Stop and close?",
                MB_YESNO | MB_ICONQUESTION,
            ) != IDYES
        {
            return;
        }
        self.closing.set(true);
        self.stop_search();
        if let Some(s) = &*self.copy_stop.borrow() {
            s.store(true, Relaxed);
        }
        self.disconnect();
        // Do not hang around for ever if the disk has stopped answering.
        unsafe { SetTimer(self.hwnd, CLOSE_TIMER, 8000, None) };
        self.try_close();
    }

    fn try_close(&self) {
        if !self.copying() && self.letter.get() == Letter::Off {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    fn command(&self, id: i32, code: u32) {
        match id {
            DRIVES if code == CBN_SELCHANGE => {
                let i = self.send(DRIVES, CB_GETCURSEL, 0, 0);
                let same = {
                    let (d, c) = (self.drives.borrow(), self.current.borrow());
                    d.get(i as usize).map(|f| &f.target) == c.as_ref().map(|f| &f.target)
                };
                if !same {
                    self.choose(usize::try_from(i).ok());
                }
            }
            REFRESH => {
                self.scan();
                if self
                    .current
                    .borrow()
                    .as_ref()
                    .is_some_and(|f| f.problem.is_none())
                {
                    self.go();
                } else {
                    self.status("Looking for Mac drives...");
                }
            }
            CONNECT => self.connect(),
            UP => self.up(),
            SEARCH => self.search(),
            COPY => self.copy(),
            CANCEL => {
                if let Some(s) = &*self.copy_stop.borrow() {
                    s.store(true, Relaxed);
                }
                self.enable(CANCEL, false);
            }
            ABOUT => {
                let s = format!(
                    "APFS Reader {}\n\nReads Mac (APFS) drives on Windows. It never writes to them.\n\n\
                     The drive letter:\n{NOTICE}",
                    env!("CARGO_PKG_VERSION")
                );
                self.message(&s, MB_ICONINFORMATION);
            }
            _ => {}
        }
    }

    /// Keys the standard dialog handling would otherwise swallow.
    fn key(&self, m: &MSG) -> bool {
        if m.message != WM_KEYDOWN {
            return false;
        }
        let at = |id| m.hwnd == self.item(id);
        match m.wParam as u16 {
            VK_F5 => self.command(REFRESH, 0),
            VK_RETURN if at(LIST) => self.activate(),
            VK_RETURN if at(FIND) => self.search(),
            VK_BACK if at(LIST) => self.up(),
            0x41 if at(LIST) && unsafe { GetKeyState(VK_CONTROL as i32) } < 0 => {
                let mut it = self.no_selection();
                it.state = LVIS_SELECTED;
                it.stateMask = LVIS_SELECTED;
                self.send(LIST, LVM_SETITEMSTATE, usize::MAX, &it as *const _ as isize);
            }
            _ => return false,
        }
        true
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(ui) = UI.get() else {
        return DefWindowProcW(hwnd, msg, w, l);
    };
    match msg {
        WM_SIZE => ui.layout(),
        WM_GETMINMAXINFO => {
            let m = &mut *(l as *mut MINMAXINFO);
            m.ptMinTrackSize = POINT {
                x: ui.dpi(780),
                y: ui.dpi(420),
            };
        }
        WM_DPICHANGED => {
            let r = &*(l as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            ui.set_font();
            ui.layout();
        }
        WM_COMMAND => ui.command((w & 0xFFFF) as i32, (w >> 16) as u32),
        WM_NOTIFY => {
            let n = &*(l as *const NMHDR);
            if n.idFrom == LIST as usize {
                match n.code {
                    LVN_GETDISPINFOW => ui.cell(&mut (*(l as *mut NMLVDISPINFOW)).item),
                    LVN_COLUMNCLICK => {
                        let c = (*(l as *const NMLISTVIEW)).iSubItem;
                        let (old, down) = ui.sort.get();
                        ui.sort.set((c, c == old && !down));
                        let rows = std::mem::take(&mut *ui.rows.borrow_mut());
                        ui.set_rows(rows);
                        ui.buttons();
                    }
                    LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                        ui.buttons();
                    }
                    NM_DBLCLK => ui.activate(),
                    _ => {}
                }
            }
        }
        WM_CTLCOLORSTATIC => {
            SetBkMode(w as HDC, TRANSPARENT as i32);
            return GetSysColorBrush(if l == ui.item(PATH) as isize {
                COLOR_WINDOW
            } else {
                COLOR_BTNFACE
            }) as LRESULT;
        }
        WM_JOB => {
            while let Ok(e) = ui.events.try_recv() {
                ui.handle(e);
            }
        }
        // Sent in bursts whenever a device comes or goes.
        WM_DEVICECHANGE => {
            SetTimer(hwnd, RESCAN_TIMER, 1500, None);
            return 1;
        }
        WM_TIMER if w == RESCAN_TIMER => {
            KillTimer(hwnd, RESCAN_TIMER);
            ui.scan();
        }
        WM_TIMER if w == CLOSE_TIMER => {
            DestroyWindow(hwnd);
        }
        WM_ACTIVATE if w & 0xFFFF != 0 => {
            SetFocus(ui.item(LIST));
        }
        WM_CLOSE => ui.close(),
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

pub fn run() {
    // SAFETY: ordinary window setup, all on this one thread. `Ui` is leaked, so
    // the reference that the window procedure uses stays valid.
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("APFSReaderRunning"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let other = FindWindowW(CLASS, null());
            if !other.is_null() {
                ShowWindow(other, SW_RESTORE);
                SetForegroundWindow(other);
            }
            CloseHandle(mutex);
            return;
        }
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);
        let inst = GetModuleHandleW(null());
        let mut wc: WNDCLASSEXW = zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = inst;
        wc.hIcon = LoadIconW(inst, 1 as _);
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hbrBackground = GetSysColorBrush(COLOR_BTNFACE);
        wc.lpszClassName = CLASS;
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("APFS Reader"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            960,
            620,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        let (tx, events) = mpsc::channel();
        let reply = Reply::new(hwnd, tx);
        // For testing: APFSReader.exe --image FILE
        let mut args = std::env::args_os().skip(1);
        let only = args
            .next()
            .filter(|a| a == "--image")
            .and(args.next())
            .map(|p| Place::Image(p.into()));
        let ui: &'static Ui = Box::leak(Box::new(Ui {
            hwnd,
            font: Cell::new(null_mut()),
            only,
            ask: browser(reply.clone()),
            reply,
            events,
            drives: RefCell::default(),
            current: RefCell::default(),
            path: RefCell::default(),
            rows: RefCell::default(),
            sort: Cell::new((0, false)),
            id: Cell::new(0),
            searching: Cell::new(false),
            results: Cell::new(false),
            search_stop: RefCell::default(),
            copy_stop: RefCell::default(),
            copy_dest: RefCell::default(),
            letter: Cell::new(Letter::Off),
            mount: RefCell::default(),
            icons: RefCell::default(),
            text: RefCell::default(),
            closing: Cell::new(false),
        }));
        UI.set(Some(ui));
        ui.create_controls();
        let (w, h) = (ui.dpi(960), ui.dpi(620));
        SetWindowPos(hwnd, null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
        ui.layout();
        ShowWindow(hwnd, SW_SHOWDEFAULT);
        ui.status("Looking for Mac drives...");
        ui.scan();
        let mut m: MSG = zeroed();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            if ui.key(&m) || IsDialogMessageW(hwnd, &m) != 0 {
                continue;
            }
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
