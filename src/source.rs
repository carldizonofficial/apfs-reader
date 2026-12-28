//! Where bytes come from: a physical disk or an image file.
//! Everything is opened read-only. Nothing in this program writes to a source.

use anyhow::{bail, Context, Result};
use std::fs::File;
use std::path::Path;

/// Raw Windows disks only accept sector-aligned reads. 4096 suits both
/// 512-byte and 4K-sector drives.
const ALIGN: u64 = 4096;

pub struct Source {
    file: File,
    pub size: u64,
    pub label: String,
}

impl Source {
    pub fn open_image(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let size = file.metadata()?.len();
        Ok(Self {
            file,
            size,
            label: path.display().to_string(),
        })
    }

    #[cfg(windows)]
    pub fn open_disk(n: u32) -> Result<Self> {
        let path = format!(r"\\.\PhysicalDrive{n}");
        // File::open requests GENERIC_READ only, so Windows itself refuses writes.
        let file = File::open(&path).map_err(|e| match e.raw_os_error() {
            Some(5) => anyhow::Error::new(e).context(
                "Windows refused access to the disk. Right-click Terminal, choose \
                 \"Run as administrator\", and try again",
            ),
            _ => anyhow::Error::new(e).context(format!("cannot open disk {n}")),
        })?;
        let size =
            win::disk_size(&file).with_context(|| format!("cannot get the size of disk {n}"))?;
        let model = win::disk_model(&file).unwrap_or_default();
        Ok(Self {
            file,
            size,
            label: format!("disk {n} {model}").trim().to_string(),
        })
    }

    #[cfg(not(windows))]
    pub fn open_disk(_: u32) -> Result<Self> {
        bail!("reading physical disks is only supported on Windows; use --image")
    }

    fn raw_read(&self, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_read(&self.file, buf, off);
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::read_at(&self.file, buf, off);
    }

    fn fill(&self, mut buf: &mut [u8], mut off: u64) -> Result<usize> {
        let mut total = 0;
        while !buf.is_empty() {
            match self.raw_read(buf, off) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    off += n as u64;
                    buf = &mut buf[n..];
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e).with_context(|| format!("disk read failed at byte {off}")),
            }
        }
        Ok(total)
    }

    pub fn read_at(&self, buf: &mut [u8], off: u64) -> Result<()> {
        let len = buf.len() as u64;
        let end = off.checked_add(len).context("offset overflow")?;
        if end > self.size {
            bail!(
                "read past the end of the disk (byte {off}, disk is {} bytes)",
                self.size
            );
        }
        if off % ALIGN == 0 && len % ALIGN == 0 {
            if self.fill(buf, off)? != buf.len() {
                bail!("short read at byte {off}");
            }
            return Ok(());
        }
        let start = off - off % ALIGN;
        let stop = end.div_ceil(ALIGN) * ALIGN;
        // A disk's last chunk may be shorter than ALIGN but is always whole sectors.
        let mut tmp = vec![0u8; (stop.min(self.size) - start) as usize];
        let got = self.fill(&mut tmp, start)?;
        let skip = (off - start) as usize;
        if got < skip + buf.len() {
            bail!("short read at byte {off}");
        }
        buf.copy_from_slice(&tmp[skip..skip + buf.len()]);
        Ok(())
    }

    pub fn read_vec(&self, off: u64, len: usize) -> Result<Vec<u8>> {
        let mut v = vec![0; len];
        self.read_at(&mut v, off)?;
        Ok(v)
    }
}

#[cfg(windows)]
mod win {
    use std::{fs::File, io, os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;

    fn ioctl(f: &File, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0u32;
        // SAFETY: the pointers and lengths describe live slices, and the handle
        // is open for the length of this synchronous call.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as _,
                code,
                if input.is_empty() {
                    ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    pub fn disk_size(f: &File) -> io::Result<u64> {
        let mut b = [0u8; 8];
        ioctl(f, IOCTL_DISK_GET_LENGTH_INFO, &[], &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    pub fn disk_model(f: &File) -> Option<String> {
        let mut b = [0u8; 1024];
        // STORAGE_PROPERTY_QUERY { StorageDeviceProperty, PropertyStandardQuery }
        let n = ioctl(f, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], &mut b).ok()?;
        let text = |at: usize| -> Option<String> {
            let off = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
            if off == 0 || off >= n {
                return None;
            }
            let s = b[off..n].split(|c| *c == 0).next()?;
            Some(String::from_utf8_lossy(s).trim().to_string())
        };
        // VendorIdOffset is at 12, ProductIdOffset at 16.
        let s = [text(12), text(16)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        Some(s.trim().to_string())
    }
}
