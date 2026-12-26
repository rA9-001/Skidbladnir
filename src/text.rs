//! UTF-16 text and paths, the way Windows wants them.

use core::ops::{Deref, DerefMut};
use core::ptr::{NonNull, null, null_mut};

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Globalization::{CP_ACP, CompareStringOrdinal, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, GetFullPathNameW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc, HeapFree};

pub const BACKSLASH: u16 = b'\\' as u16;

/// A single pointer to the characters, which end with a zero, as Windows expects it. Their
/// number is in front of them.
pub struct Text(NonNull<u16>);

unsafe impl Send for Text {}
unsafe impl Sync for Text {}

/// Puts texts in the places of the `~` in an ASCII template.
macro_rules! text {
    ($template:expr $(, $part:expr)*) => {
        $crate::text::join($template, &[$(&$part[..]),*])
    };
}

#[inline(never)]
pub fn join(template: &str, parts: &[&[u16]]) -> Text {
    let most = parts
        .iter()
        .fold(template.len(), |length, part| length + part.len());
    let mut text = Text::with_length(most);
    let mut parts = parts.iter();
    let mut length = 0;
    for byte in template.bytes() {
        let character = [byte as u16];
        let part = if byte == b'~' {
            parts.next().copied()
        } else {
            None
        };
        for &character in part.unwrap_or(&character) {
            unsafe { *text.0.as_ptr().add(length) = character };
            length += 1;
        }
    }
    text.truncate(length);
    text
}

const LENGTH: usize = size_of::<usize>();

impl Text {
    /// Text full of zeros.
    #[inline(never)]
    fn with_length(length: usize) -> Self {
        unsafe {
            let size = LENGTH + (length + 1) * 2;
            let start = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, size);
            *start.cast::<usize>() = length;
            Text(NonNull::new_unchecked(start.byte_add(LENGTH).cast()))
        }
    }

    /// Room for a Windows function to write to. `fill` returns how much it wrote.
    #[inline(never)]
    pub fn from_call(size: usize, fill: &dyn Fn(*mut u16, u32) -> u32) -> Self {
        let mut text = Text::with_length(size);
        text.truncate(fill(text.0.as_ptr(), size as u32) as usize);
        text
    }

    /// Text from a C string in the system's code page.
    pub fn from_ansi(text: *const u8) -> Self {
        Text::from_call(2048, &|to, size| unsafe {
            (MultiByteToWideChar(CP_ACP, 0, text, -1, to, size as i32) as u32).saturating_sub(1)
        })
    }

    /// What Windows says about the call that just failed.
    #[inline(never)]
    pub fn last_error() -> Self {
        let options = FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS;
        let error = unsafe { GetLastError() };
        Text::from_call(512, &|to, size| unsafe {
            // Without the line break at the end.
            FormatMessageW(options, null(), error, 0, to, size, null()).saturating_sub(2)
        })
    }

    /// Only for a smaller length.
    pub fn truncate(&mut self, length: usize) {
        unsafe {
            *self.0.as_ptr().byte_sub(LENGTH).cast::<usize>() = length;
            *self.0.as_ptr().add(length) = 0;
        }
    }

    /// For functions that take a zero at the end instead of a length.
    pub fn z(&self) -> *const u16 {
        self.0.as_ptr()
    }
}

impl Deref for Text {
    type Target = [u16];
    fn deref(&self) -> &[u16] {
        unsafe { core::slice::from_raw_parts(self.z(), *self.z().byte_sub(LENGTH).cast()) }
    }
}

impl DerefMut for Text {
    fn deref_mut(&mut self) -> &mut [u16] {
        unsafe { core::slice::from_raw_parts_mut(self.0.as_ptr(), self.len()) }
    }
}

impl Drop for Text {
    #[inline(never)]
    fn drop(&mut self) {
        unsafe { HeapFree(GetProcessHeap(), 0, self.z().byte_sub(LENGTH).cast()) };
    }
}

/// The text up to its terminating zero.
pub unsafe fn from_ptr<'a>(text: *const u16) -> &'a [u16] {
    let mut length = 0;
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        core::slice::from_raw_parts(text, length)
    }
}

pub fn same(a: &[u16], b: &[u16]) -> bool {
    unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) == 2 }
}

/// Whether it is this ASCII text, in lower or upper case.
#[inline(never)]
pub fn is(text: &[u16], ascii: &str) -> bool {
    text.len() == ascii.len()
        && text
            .iter()
            .zip(ascii.bytes())
            .all(|(&a, b)| a | 32 == b as u16 | 32)
}

/// Splits a text at the last occurrence of a character, which is in neither part.
#[inline(never)]
pub fn split_last(text: &[u16], at: u16) -> Option<(&[u16], &[u16])> {
    let mut parts = text.rsplitn(2, |&character| character == at);
    let end = parts.next()?;
    Some((parts.next()?, end))
}

/// Splits a path into its folder, without a backslash at the end, and its name.
pub fn split(path: &[u16]) -> (&[u16], &[u16]) {
    split_last(path, BACKSLASH).unwrap_or((&[], path))
}

/// The name without its last extension, or all of it if nothing else remained.
pub fn stem(name: &[u16]) -> &[u16] {
    match split_last(name, b'.' as u16) {
        Some((stem @ [_, ..], _)) => stem,
        _ => name,
    }
}

/// The absolute path, without a backslash at the end.
pub fn full(path: &[u16]) -> Text {
    let path = text!("~", path);
    let size = unsafe { GetFullPathNameW(path.z(), 0, null_mut(), null_mut()) };
    let mut full = Text::from_call(size as usize, &|to, size| unsafe {
        GetFullPathNameW(path.z(), size, to, null_mut())
    });
    if let [start @ .., BACKSLASH] = &full[..] {
        full.truncate(start.len());
    }
    full
}

/// The form of an absolute path that may be longer than 260 characters.
#[inline(never)]
pub fn long(path: &[u16]) -> Text {
    const QUESTION: u16 = b'?' as u16;
    match path {
        [BACKSLASH, BACKSLASH, QUESTION, ..] => text!("~", path),
        [BACKSLASH, rest @ ..] => text!("\\\\?\\UNC~", rest),
        _ => text!("\\\\?\\~", path),
    }
}

#[derive(PartialEq)]
pub enum Kind {
    Nothing,
    File,
    Folder,
}

/// What there is at a path.
#[inline(never)]
pub fn kind(path: &[u16]) -> Kind {
    match unsafe { GetFileAttributesW(long(path).z()) } {
        u32::MAX => Kind::Nothing,
        attributes if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 => Kind::Folder,
        _ => Kind::File,
    }
}

pub fn number(number: usize) -> Text {
    let mut digits = [0; 20];
    let mut rest = number;
    let mut length = 0;
    for digit in digits.iter_mut().rev() {
        *digit = b'0' as u16 + (rest % 10) as u16;
        length += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    text!("~", digits[20 - length..])
}

/// `path` with `end`, or `path (2)` with `end` and so on if that is taken.
pub fn unused(path: &[u16], end: &[u16]) -> Text {
    let mut result = text!("~~", path, end);
    let mut count = 2;
    while kind(&result) != Kind::Nothing {
        result = text!("~ (~)~", path, number(count), end);
        count += 1;
    }
    result
}
