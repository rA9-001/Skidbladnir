//! Packs files and folders into a zip file, on all processor cores.
//!
//! Every file, and every piece of a big one, is compressed by itself by libarchive's gzip
//! filter, which leaves deflate data and its CRC-32. This is what a zip file is made of, so all
//! that remains is to write the pieces after each other, with the headers around them.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::Ordering::Relaxed;

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, SYSTEMTIME,
};
use windows_sys::Win32::Globalization::{CP_UTF8, WideCharToMultiByte};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::SystemInformation::GetSystemInfo;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows_sys::Win32::System::WindowsProgramming::FileTimeToDosDateTime;

use crate::archive::{self, Archive, check, library};
use crate::deflate::{Tables, join_crc, open_end};
use crate::text::{self, Kind, Text};
use crate::tree::{Item, Tree};
use crate::ui::{self, Locked};

/// Bigger files are cut into pieces of this size.
const PIECE: u64 = 4 << 20;
/// How much is read at once.
const BUFFER: usize = 256 << 10;
/// Files from this size on get room for 64-bit sizes; there is some reserve below 4 GB, because
/// data that cannot be compressed grows a little.
const WIDE: u64 = 0xf000_0000;

const DEFLATE: u16 = 8;

pub fn processors() -> usize {
    unsafe {
        let mut info = core::mem::zeroed();
        GetSystemInfo(&mut info);
        info.dwNumberOfProcessors as usize
    }
}

/// Makes one zip file per folder that the paths are in. Usually this is one.
pub fn compress(paths: &[Text]) -> bool {
    let mut good = true;
    for (index, path) in paths.iter().enumerate() {
        let (before, rest) = paths.split_at(index);
        if !any_in(text::split(path).0, before) {
            good &= pack(path, rest);
        }
    }
    good
}

/// Whether one of the paths is in this folder.
#[inline(never)]
fn any_in(folder: &[u16], paths: &[Text]) -> bool {
    paths
        .iter()
        .any(|path| text::same(text::split(path).0, folder))
}

/// Packs the first of the paths, and all others that are in the same folder.
#[inline(never)]
fn pack(first: &Text, paths: &[Text]) -> bool {
    let (folder, name) = text::split(first);
    let base = if any_in(folder, paths.get(1..).unwrap_or_default()) {
        match text::split(folder).1 {
            [] => text!("~\\Archive", folder),
            name => text!("~\\~", folder, name),
        }
    } else if text::kind(first) == Kind::Folder {
        text!("~", first)
    } else {
        text!("~\\~", folder, text::stem(name))
    };
    let output = text::unused(&base, &text!(".zip"));

    ui::run(
        text!("Compressing to ~", text::split(&output).1),
        "Some items could not be added:",
        &mut || {
            let mut tree = Tree {
                root: text::long(folder),
                items: Vec::new(),
            };
            for path in paths {
                let (parent, name) = text::split(path);
                if text::same(parent, folder) {
                    tree.add(name);
                }
            }
            write_zip(&tree, &text::long(&output))
        },
    )
}

/// A file, a folder, or a piece of a big file.
struct Piece<'a> {
    item: &'a Item,
    offset: u64,
    last: bool,
    /// How many pieces have to be written before this one.
    turn: usize,
}

/// What to compress next.
#[derive(Default)]
struct Next {
    item: usize,
    offset: u64,
    /// Whether all big files have been taken. They come first.
    small: bool,
    big_pieces: usize,
}

impl Next {
    fn take<'a>(&mut self, items: &'a [Item]) -> Option<Piece<'a>> {
        loop {
            let Some(item) = items.get(self.item) else {
                if self.small {
                    return None;
                }
                (self.small, self.item) = (true, 0);
                continue;
            };
            if (item.size > PIECE) == self.small {
                self.item += 1;
                continue;
            }
            // The small ones wait for all of the big ones, but not for each other.
            let (offset, turn) = (self.offset, self.big_pieces);
            self.big_pieces += !self.small as usize;
            self.offset += PIECE;
            let last = self.offset >= item.size;
            if last {
                self.offset = 0;
                self.item += 1;
            }
            return Some(Piece {
                item,
                offset,
                last,
                turn,
            });
        }
    }
}

/// The zip file while it is being written.
struct Zip {
    file: HANDLE,
    position: u64,
    /// The table of contents, which comes last.
    directory: Vec<u8>,
    entries: u64,
    /// How many pieces have been written.
    pieces: usize,
    /// The file that these belong to. `None` if one of them could not be read.
    entry: Option<Box<Entry>>,
    result: Result<(), Text>,
}

impl Zip {
    fn write_at(&self, position: u64, data: &[u8]) -> Result<(), Text> {
        unsafe {
            let mut place: OVERLAPPED = core::mem::zeroed();
            place.Anonymous.Anonymous.Offset = position as u32;
            place.Anonymous.Anonymous.OffsetHigh = (position >> 32) as u32;
            let size = data.len() as u32;
            match WriteFile(self.file, data.as_ptr(), size, null_mut(), &mut place) {
                0 => Err(Text::last_error()),
                _ => Ok(()),
            }
        }
    }

    fn append(&mut self, data: &[u8]) -> Result<(), Text> {
        self.write_at(self.position, data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    #[inline(never)]
    fn add(&mut self, piece: &Piece, part: Result<Box<Entry>, Text>) -> Result<(), Text> {
        let first = piece.offset == 0;
        let file = self.entry.take().filter(|_| !first);
        if !first && file.is_none() {
            return Ok(());
        }
        let mut entry = match part {
            Ok(entry) => entry,
            Err(error) => {
                ui::warn(&piece.item.name, error);
                if let Some(file) = file {
                    // What is already there of the file will be overwritten.
                    self.position = file.offset;
                }
                return Ok(());
            }
        };
        entry.offset = self.position;
        if let Some(file) = file {
            entry.crc = join_crc(file.crc, entry.crc, entry.size);
            entry.size += file.size;
            entry.packed += file.packed;
            entry.offset = file.offset;
        }
        self.append(&entry.data)?;
        if piece.last {
            if !first {
                // Only now are the sizes and the CRC-32 known.
                self.write_at(entry.offset, &entry.header(false))?;
            }
            self.directory.append(&mut entry.header(true));
            self.entries += 1;
        }
        self.entry = Some(entry);
        Ok(())
    }

    /// Writes the table of contents.
    fn finish(&mut self) -> Result<(), Text> {
        let mut data = core::mem::take(&mut self.directory);
        let (size, offset) = (data.len() as u64, self.position);
        if self.entries >= 0xffff || offset + size >= WIDE {
            data.extend_from_slice(bytes_of(&BigEnd {
                signature: 0x0606_4b50,
                rest: 44,
                versions: [45; 2],
                disks: [0; 2],
                entries: [self.entries; 2],
                size,
                offset,
                locator: 0x0706_4b50,
                disk: 0,
                position: offset + size,
                all_disks: 1,
            }));
        }
        data.extend_from_slice(bytes_of(&End {
            signature: 0x0605_4b50,
            disks: [0; 2],
            entries: [self.entries.min(0xffff) as u16; 2],
            size: size as u32,
            offset: offset.min(u32::MAX as u64) as u32,
            comment: 0,
        }));
        self.append(&data)?;
        // There may be a rest behind the end, of a file that could not be read completely.
        unsafe { SetEndOfFile(self.file) };
        Ok(())
    }
}

pub fn write_zip(tree: &Tree, path: &Text) -> Result<(), Text> {
    let items = &tree.items;
    let nothing = || Err(text!("There is nothing to compress."));
    if items.is_empty() {
        return nothing();
    }
    let size: u64 = items.iter().map(|item| item.size).sum();
    ui::TOTAL.store(size, Relaxed);

    let file = unsafe {
        CreateFileW(
            path.z(),
            GENERIC_WRITE,
            0,
            null(),
            CREATE_NEW,
            0,
            null_mut(),
        )
    };
    if file == INVALID_HANDLE_VALUE {
        return Err(Text::last_error());
    }
    let next = Locked::new(Next::default());
    let zip = Locked::new(Zip {
        file,
        position: 0,
        directory: Vec::new(),
        entries: 0,
        pieces: 0,
        entry: None,
        result: Ok(()),
    });
    let threads = processors().min(items.len() + (size / PIECE) as usize);
    ui::parallel(threads, &|| {
        // The rest of the system goes first, so that it stays usable meanwhile.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        let mut buffer = alloc::vec![0; BUFFER];
        let mut tables = unsafe { Box::<Tables>::new_zeroed().assume_init() };
        while let Some(piece) = next.with(|next| next.take(items)) {
            ui::working_on(&piece.item.name);
            let part = compress_piece(&tree.path(piece.item), &piece, &mut buffer, &mut tables);
            zip.when(
                |zip| zip.pieces >= piece.turn,
                |zip| {
                    if ui::stopped() {
                        return;
                    }
                    zip.result = zip.add(&piece, part);
                    zip.pieces += 1;
                    if zip.result.is_err() {
                        ui::stop();
                    }
                },
            );
            if ui::stopped() {
                break;
            }
        }
    });
    let result = zip.with(|zip| {
        core::mem::replace(&mut zip.result, Ok(()))?;
        if zip.entries == 0 && !ui::stopped() {
            return nothing();
        }
        zip.finish()
    });
    unsafe {
        CloseHandle(file);
        if ui::stopped() || result.is_err() {
            DeleteFileW(path.z());
        }
    }
    result
}

/// Collects what libarchive writes, without the header of the gzip format.
struct Sink {
    started: bool,
    data: Vec<u8>,
}

unsafe extern "C" fn collect(_: Archive, sink: *mut c_void, data: *const u8, size: usize) -> isize {
    let (sink, mut data) = unsafe {
        (
            &mut *sink.cast::<Sink>(),
            core::slice::from_raw_parts(data, size),
        )
    };
    if !sink.started {
        // Ten bytes, unless the flags in the fourth one announce more.
        match data {
            [_, _, _, 0, _, _, _, _, _, _, rest @ ..] => data = rest,
            _ => return -1,
        }
        sink.started = true;
    }
    sink.data.extend_from_slice(data);
    size as isize
}

#[inline(never)]
fn compress_piece(
    path: &Text,
    piece: &Piece,
    buffer: &mut [u8],
    tables: &mut Tables,
) -> Result<Box<Entry>, Text> {
    let library = library();
    let mut entry = Entry::new(piece.item);
    let first = piece.offset == 0;
    if piece.item.folder {
        entry.data = entry.header(false);
        return Ok(entry);
    }

    let mut sink = Sink {
        started: false,
        data: Vec::new(),
    };
    unsafe {
        let file = CreateFileW(
            path.z(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            null_mut(),
        );
        if file == INVALID_HANDLE_VALUE {
            return Err(Text::last_error());
        }
        SetFilePointerEx(file, piece.offset as i64, null_mut(), FILE_BEGIN);

        let archive = (library.write_new)();
        let raw = (library.entry_new)();
        (library.write_add_filter_gzip)(archive);
        (library.write_set_format_raw)(archive);
        // The smallest that every program which reads zip files can open.
        (library.write_set_options)(archive, c"gzip:compression-level=9".as_ptr());
        (library.write_set_bytes_per_block)(archive, 0);
        (library.write_open)(archive, (&raw mut sink).cast(), None, collect, None);
        (library.entry_set_filetype)(raw, archive::REGULAR);
        // This fails if anything before it did.
        let mut result = check(archive, (library.write_header)(archive, raw));
        // The last piece takes whatever there is, in case the file has grown.
        while result.is_ok() && !ui::stopped() && (piece.last || entry.size < PIECE) {
            // Usually a full buffer. A file that is being written may come in smaller parts,
            // which go one after the other, so that a small file is in the buffer as a whole.
            let at = entry.size as usize % BUFFER;
            let part = buffer.as_mut_ptr().add(at);
            let mut read = 0;
            if ReadFile(file, part, (BUFFER - at) as u32, &mut read, null_mut()) == 0 {
                result = Err(Text::last_error());
            }
            if read == 0 {
                break;
            }
            let written = (library.write_data)(archive, part, read as usize);
            result = check(archive, written as c_int);
            entry.size += read as u64;
            ui::DONE.fetch_add(read as u64, Relaxed);
        }
        if result.is_ok() {
            result = check(archive, (library.write_close)(archive));
        }
        (library.entry_free)(raw);
        (library.write_free)(archive);
        CloseHandle(file);
        result?;
    }

    // The gzip format ends with the CRC-32 and the size.
    let mut data = sink.data;
    let mut good = false;
    if let Some((_, end)) = data.split_last_chunk::<8>() {
        let end = u64::from_le_bytes(*end);
        entry.crc = end as u32;
        good = end >> 32 == entry.size as u32 as u64;
    }
    entry.method = DEFLATE;
    if !piece.last {
        good = good && open_end(&mut data, tables).is_some();
    } else if first && entry.size < BUFFER as u64 && entry.size + 8 <= data.len() as u64 {
        // Did not get smaller, and is still in the buffer.
        entry.method = 0;
        data.clear();
        data.extend_from_slice(buffer.get(..entry.size as usize).unwrap_or_default());
    } else {
        data.truncate(data.len() - 8);
    }
    if !good {
        return Err(text!("Windows' archive library returned unexpected data."));
    }
    entry.packed = data.len() as u64;
    if first {
        entry.data = entry.header(false);
    }
    entry.data.append(&mut data);
    Ok(entry)
}

/// The structures below are written as they are in memory. Windows is little-endian, as zip is.
fn bytes_of<T>(value: &T) -> &[u8] {
    unsafe { core::slice::from_raw_parts((&raw const *value).cast(), size_of::<T>()) }
}

/// The end of a zip file.
#[repr(C, packed)]
struct End {
    signature: u32,
    disks: [u16; 2],
    entries: [u16; 2],
    size: u32,
    offset: u32,
    comment: u16,
}

/// Comes before it if something does not fit into it.
#[repr(C, packed)]
struct BigEnd {
    signature: u32,
    rest: u64,
    versions: [u16; 2],
    disks: [u32; 2],
    entries: [u64; 2],
    size: u64,
    offset: u64,
    locator: u32,
    disk: u32,
    position: u64,
    all_disks: u32,
}

/// What the header of a file and its entry in the table of contents have in common.
#[repr(C, packed)]
struct Fields {
    version: u16,
    flags: u16,
    method: u16,
    dos_time: u32,
    crc: u32,
    packed: u32,
    size: u32,
    name: u16,
    extra: u16,
}

/// Only in the table of contents.
#[repr(C, packed)]
struct Rest {
    comment: u16,
    disk: u16,
    internal: u16,
    attributes: u32,
    offset: u32,
}

/// Follows the name: the exact time in UTC, and then the sizes if they need 64 bits.
#[repr(C, packed)]
struct Extra {
    time: u16,
    time_size: u16,
    time_flags: u8,
    unix_time: u32,
    wide: u16,
    wide_size: u16,
    size: u64,
    packed: u64,
    offset: u64,
}

/// A file or folder in the zip file.
struct Entry {
    name: Vec<u8>,
    folder: bool,
    /// Has room for 64-bit sizes.
    wide: bool,
    method: u16,
    dos_time: u32,
    unix_time: u32,
    crc: u32,
    packed: u64,
    size: u64,
    offset: u64,
    /// What a piece adds to the zip file. The first one starts with the header.
    data: Vec<u8>,
}

impl Entry {
    #[inline(never)]
    fn new(item: &Item) -> Box<Self> {
        let mut name = alloc::vec![0; item.name.len() * 3 + 1];
        unsafe {
            let (from, count) = (item.name.as_ptr(), item.name.len() as i32);
            let (to, size) = (name.as_mut_ptr(), name.len() as i32);
            let length = WideCharToMultiByte(CP_UTF8, 0, from, count, to, size, null(), null_mut());
            name.truncate(length as usize);
        }
        for byte in &mut name {
            if *byte == b'\\' {
                *byte = b'/';
            }
        }
        if item.folder {
            name.push(b'/');
        }
        let (dos_time, unix_time) = times(&item.time);
        Box::new(Entry {
            name,
            folder: item.folder,
            wide: item.size >= WIDE,
            method: 0,
            dos_time,
            unix_time,
            crc: 0,
            packed: 0,
            size: 0,
            offset: 0,
            data: Vec::new(),
        })
    }

    /// The header of the file, or its entry in the table of contents.
    fn header(&self, central: bool) -> Vec<u8> {
        let (start, numbers, wide): (&[u8], usize, bool) = if central {
            let most = self.size.max(self.packed).max(self.offset);
            (b"PK\x01\x02\x2d\x03", 3, most >= u32::MAX as u64)
        } else {
            (b"PK\x03\x04", 2, self.wide)
        };
        let limit = |value| if wide { u32::MAX } else { value as u32 };
        let extra = if wide { 13 + numbers * 8 } else { 9 };

        let mut to = Vec::new();
        to.extend_from_slice(start);
        to.extend_from_slice(bytes_of(&Fields {
            version: if wide { 45 } else { 20 },
            // The name is UTF-8.
            flags: if self.name.is_ascii() { 0 } else { 0x800 },
            method: self.method,
            dos_time: self.dos_time,
            crc: self.crc,
            packed: limit(self.packed),
            size: limit(self.size),
            name: self.name.len() as u16,
            extra: extra as u16,
        }));
        if central {
            to.extend_from_slice(bytes_of(&Rest {
                comment: 0,
                disk: 0,
                internal: 0,
                // Permissions for Linux and macOS, and the folder attribute for Windows.
                attributes: if self.folder {
                    0o40755 << 16 | 0x10
                } else {
                    0o100644 << 16
                },
                offset: limit(self.offset),
            }));
        }
        to.extend_from_slice(&self.name);
        let all = Extra {
            time: 0x5455,
            time_size: 5,
            time_flags: 1,
            unix_time: self.unix_time,
            wide: 1,
            wide_size: numbers as u16 * 8,
            size: self.size,
            packed: self.packed,
            offset: self.offset,
        };
        to.extend(bytes_of(&all).iter().take(extra));
        to
    }
}

/// A file time in local time as MS-DOS has it, and in seconds since 1970.
fn times(time: &FILETIME) -> (u32, u32) {
    let ticks = (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64;
    let unix = (ticks / 10_000_000).saturating_sub(11_644_473_600);
    // 1980 if it is from before.
    let (mut date, mut clock) = (0x21, 0);
    unsafe {
        let mut utc: SYSTEMTIME = core::mem::zeroed();
        let mut local: SYSTEMTIME = core::mem::zeroed();
        let mut time_there: FILETIME = core::mem::zeroed();
        FileTimeToSystemTime(time, &mut utc);
        SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local);
        SystemTimeToFileTime(&local, &mut time_there);
        FileTimeToDosDateTime(&time_there, &mut date, &mut clock);
    }
    (
        (date as u32) << 16 | clock as u32,
        unix.min(i32::MAX as u64) as u32,
    )
}
