//! libarchive, which Windows ships as `System32\archiveint.dll`.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr::null_mut;

use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::w;

use crate::text::Text;

pub type Archive = *mut c_void;
pub type Entry = *mut c_void;
pub type Write = unsafe extern "C" fn(Archive, *mut c_void, *const u8, usize) -> isize;
/// Returns the next password to try, or null.
pub type Password = unsafe extern "C" fn(Archive, *mut c_void) -> *const u8;
type Unused = Option<unsafe extern "C" fn(Archive, *mut c_void) -> c_int>;

pub const EOF: c_int = 1;
pub const WARN: c_int = -20;
pub const FATAL: c_int = -30;

pub const REGULAR: u32 = 0x8000;
pub const DIRECTORY: u32 = 0x4000;

pub const FORMAT_ZIP: c_int = 0x50000;
/// No archive, just data.
pub const FORMAT_RAW: c_int = 0x90000;

/// Keep times, never write through links, and refuse `..` and drive letters.
pub const SAFE: c_int = 0x4 | 0x100 | 0x200 | 0x10000;

macro_rules! library {
    ($($name:ident($($type:ty),*) $(-> $result:ty)?;)*) => {
        #[repr(C)]
        pub struct Library {
            $(pub $name: unsafe extern "C" fn($($type),*) $(-> $result)?,)*
        }
        const NAMES: &str = concat!($(stringify!($name), "\0",)*);
    };
}

library! {
    read_new() -> Archive;
    read_support_format_all(Archive) -> c_int;
    read_support_format_raw(Archive) -> c_int;
    read_support_filter_all(Archive) -> c_int;
    read_set_passphrase_callback(Archive, *mut c_void, Password) -> c_int;
    read_open_filename_w(Archive, *const u16, usize) -> c_int;
    read_next_header(Archive, *mut Entry) -> c_int;
    read_data_block(Archive, *mut *const c_void, *mut usize, *mut i64) -> c_int;
    read_free(Archive) -> c_int;
    filter_bytes(Archive, c_int) -> i64;
    filter_count(Archive) -> c_int;
    format(Archive) -> c_int;
    error_string(Archive) -> *const u8;

    write_disk_new() -> Archive;
    write_disk_set_options(Archive, c_int) -> c_int;
    write_data_block(Archive, *const c_void, usize, i64) -> isize;
    write_finish_entry(Archive) -> c_int;

    write_new() -> Archive;
    write_add_filter_gzip(Archive) -> c_int;
    write_set_format_raw(Archive) -> c_int;
    write_set_options(Archive, *const c_char) -> c_int;
    write_set_bytes_per_block(Archive, c_int) -> c_int;
    write_open(Archive, *mut c_void, Unused, Write, Unused) -> c_int;
    write_header(Archive, Entry) -> c_int;
    write_data(Archive, *const u8, usize) -> isize;
    write_close(Archive) -> c_int;
    write_free(Archive) -> c_int;

    entry_new() -> Entry;
    entry_free(Entry);
    entry_set_filetype(Entry, u32);
    entry_filetype(Entry) -> u16;
    entry_pathname_w(Entry) -> *const u16;
    entry_pathname(Entry) -> *const u8;
    entry_copy_pathname_w(Entry, *const u16);
    entry_hardlink_w(Entry) -> *const u16;
}

const COUNT: usize = size_of::<Library>() / size_of::<usize>();

struct Loaded(UnsafeCell<MaybeUninit<Library>>);
unsafe impl Sync for Loaded {}
static LOADED: Loaded = Loaded(UnsafeCell::new(MaybeUninit::uninit()));

/// Has to succeed before anything else here is used.
pub fn load() -> Result<(), Text> {
    unsafe {
        let library = LoadLibraryExW(
            w!("archiveint.dll"),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        let functions = LOADED.0.get().cast::<[usize; COUNT]>();
        let mut full = *b"archive_                               \0";
        for (function, name) in (*functions).iter_mut().zip(NAMES.split_inclusive('\0')) {
            for (to, from) in full[8..].iter_mut().zip(name.bytes()) {
                *to = from;
            }
            match GetProcAddress(library, full.as_ptr()) {
                Some(found) => *function = found as usize,
                None => {
                    return Err(text!(
                        "Windows' archive library (archiveint.dll) was not found or is too old.\n\
                         Windows 10 version 1803 or newer is required."
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn library() -> &'static Library {
    unsafe { (*LOADED.0.get()).assume_init_ref() }
}

pub fn error(archive: Archive) -> Text {
    Text::from_ansi(unsafe { (library().error_string)(archive) })
}

/// Turns a result that is worse than a warning into an error.
pub fn check(archive: Archive, result: c_int) -> Result<(), Text> {
    if result < WARN {
        return Err(error(archive));
    }
    Ok(())
}
