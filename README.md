# APFS Reader

Browse Mac (APFS) drives on Windows, copy files from them, or open them in File
Explorer. It is read-only: it opens the drive without write access and has no code that writes to it.

**Status: early.** Tested on disk images, including ones made by macOS. Please
keep a backup of anything you can't replace.

Download the installer from <https://corevisionai.space/apfs-reader/>.

## The app

Run the installer, then open **APFS Reader** from the Start menu. Windows asks
for permission because reading a disk directly needs administrator rights.

- Double-click folders to browse, and use the box at the top right to search.
- Select files or folders and choose **Copy**. With nothing selected, it copies
  the folder you are in. Copy to the same place again to continue after stopping.
- **Connect to File Explorer** gives the drive a letter, so any program can open
  its files. Closing the app disconnects it.

If Windows offers to format or initialize the drive, always choose **Cancel**.

The rest of this file is about the command-line version, `apfsread.exe`, which
is installed in the same folder.

## Command line

Plug in the drive. If Windows offers to format or initialize it, choose
**Cancel**. Then right-click Start, choose **Terminal (Admin)**, go to the
folder holding `apfsread.exe`, and run:

```
.\apfsread drives                        what can be found
.\apfsread list /                        top-level folder
.\apfsread list /Photos                  one folder
.\apfsread copy /Photos D:\FromMac       copy a folder
.\apfsread copy / D:\FromMac             copy everything
.\apfsread mount                         show it in File Explorer (see below)
.\apfsread checksums /Photos             SHA-256 of each file, read off the drive
```

Put quotes around paths that contain spaces. If a copy is interrupted, run the
same command again: finished files are skipped.

Useful options: `--disk N`, `--volume NAME`, `--image FILE` (a raw disk image),
and `--overwrite`.

## Drive letter

`mount` shows the drive in File Explorer as a read-only drive letter, M: if it
is free. Add a letter to choose another: `.\apfsread mount R:`. Keep the window
open while you use the drive, and press Ctrl+C there before unplugging it.

This needs WinFsp, a free driver, installed once from https://winfsp.dev/rel/.
Everything else works without it.

WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos
https://github.com/winfsp/winfsp

## Good to know

- Names Windows does not allow are changed, and every change is listed.
- Links are listed but not copied, and do not appear on the drive letter. Mac-only extras (tags, Finder comments,
  resource forks) are not copied either.
- Files that cannot be read are listed at the end, and the rest still copy.

## Not supported

Encrypted volumes, Fusion Drives, sealed macOS system volumes, LZBITMAP-compressed
files, snapshots, and compressed `.dmg` files. Each of the first four gives a
clear message rather than wrong data.

## Check a copy against a Mac

`apfsread checksums /Photos > sums.txt`, then on the Mac, inside that folder:
`shasum -a 256 -c sums.txt`. In Windows PowerShell 5 redirecting saves UTF-16,
so run it from Command Prompt instead.

## Build

Install Rust from rustup.rs, then `cargo build --release` on Windows. To build the
installer, put the official WinFsp .msi and its License.txt beside `installer/setup.nsi` as described
at the top of that file, and run NSIS on it.

MIT licensed.
