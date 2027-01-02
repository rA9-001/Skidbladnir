# Compresser

Adds three entries to the right-click menu of Windows: one that packs files and folders into a ZIP,
and two that unpack ZIPs and most other archives. One 41 KB executable, written in Rust, no runtime,
no other files.

## Install

Get [`Compresser.exe`](https://github.com/rA9-001/Skidbladnir/releases/latest/download/Compresser.exe),
double-click it, and choose **Yes**. It runs on 64-bit Windows 10 (1803 or newer) and Windows 11.

This also replaces an older version. To uninstall, double-click it again and choose **No**.

SmartScreen warns about the download because the exe is not code-signed: *More info → Run anyway*,
or [build it yourself](#building).

Only your own user account is changed, so no administrator rights are needed. The exe copies itself
to `%LOCALAPPDATA%\Programs\Compresser`; the download can be deleted. `Compresser.exe /install` and
`Compresser.exe /uninstall` do the same without asking.

## Use

On Windows 11, the entries are under **Show more options**, or Shift + right-click.

| Right-click on | Entry | Result |
| --- | --- | --- |
| Files and folders, any number of them | **Compress to ZIP** | One `.zip` next to them |
| An archive | **Extract here** | Unpacks into the same folder, and asks before it overwrites files |
| An archive | **Extract to folder** | Unpacks into a new folder with the name of the archive |

Archives are zip, rar, 7z, tar, gz, bz2, xz, zst, lzma, cab, iso, cpio, xar, lzh, jar and apk.

- ZIPs are packed with Deflate at level 9, which everything that opens ZIPs can read.
- File names in any language, paths of any length, and files over 4 GB work.
- Whatever takes longer than a moment shows its progress and can be cancelled. Nothing half-done
  stays behind, except after **Extract here**.
- For an encrypted ZIP, it asks for the password.
- Files from an archive cannot end up outside of the folder they are unpacked to.

## What it costs

Measured on Windows 11 with an i9-10850K:

| | Compress | Extract | Memory |
| --- | --- | --- | --- |
| A few small files | 0.02 s | 0.03 s | 13 MB |
| 5,000 files, 47 MB | 0.34 s | 1.3 s | 30 MB |
| One file, 220 MB | 2.8 s | 0.28 s | 48 MB |

How it gets there:

- **It uses what Windows has.** Packing and unpacking is done by libarchive, which Windows ships as
  `archiveint.dll` and also uses for Explorer and `tar`.
- **It uses all cores.** Files are packed at the same time, and big ones in pieces of 4 MB that are
  joined to a single stream. This makes the ZIP of a big file about 0.1 % larger. ZIPs are also
  unpacked by several threads; other archives can only be read from start to end.
- **It starts once.** Explorer hands over the whole selection at a time, not one process per file.
- **It carries nothing.** No Rust standard library and no C runtime, only DLLs that ship with
  Windows. Nothing runs in the background.

## Limitations

- Encrypted RAR and 7z archives cannot be opened, because libarchive cannot decrypt them.
- The entries cannot be in the short menu of Windows 11. That takes a signed app package.

## Building

With [Rust](https://rustup.rs) and the C++ build tools of Visual Studio:

```
cargo build --release
```

The result is `target\release\Compresser.exe`.
