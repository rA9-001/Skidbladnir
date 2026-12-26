//! Lists files and folders.

use alloc::vec::Vec;
use core::ptr::null;

use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::*;

use crate::text::{Text, from_ptr};
use crate::ui;

/// Set in the tag of everything that stands for another place, such as links and junctions.
const SURROGATE: u32 = 0x2000_0000;

pub struct Item {
    /// Relative to the root of the tree.
    pub name: Text,
    pub folder: bool,
    link: bool,
    pub size: u64,
    pub time: FILETIME,
}

pub struct Tree {
    /// A long path.
    pub root: Text,
    pub items: Vec<Item>,
}

impl Tree {
    pub fn path(&self, item: &Item) -> Text {
        text!("~\\~", self.root, item.name)
    }

    /// Adds a file or a folder with everything in it. Folders come before their contents.
    pub fn add(&mut self, name: &[u16]) {
        let mut next = self.items.len();
        self.list(text!(""), name);
        while let Some(item) = self.items.get(next)
            && !ui::stopped()
        {
            if item.folder && !item.link {
                self.list(text!("~\\", item.name), &[b'*' as u16]);
            }
            next += 1;
        }
    }

    fn list(&mut self, folder: Text, pattern: &[u16]) {
        let path = text!("~\\~~", self.root, folder, pattern);
        unsafe {
            let mut found: WIN32_FIND_DATAW = core::mem::zeroed();
            let search = FindFirstFileExW(
                path.z(),
                FindExInfoBasic,
                (&raw mut found).cast(),
                FindExSearchNameMatch,
                null(),
                FIND_FIRST_EX_LARGE_FETCH,
            );
            if search == INVALID_HANDLE_VALUE {
                ui::warn(&text!("~~", folder, pattern), Text::last_error());
                return;
            }
            loop {
                let name = from_ptr(found.cFileName.as_ptr());
                if name != [b'.' as u16] && name != [b'.' as u16; 2] {
                    let is = |attribute| found.dwFileAttributes & attribute != 0;
                    self.items.push(Item {
                        name: text!("~~", folder, name),
                        folder: is(FILE_ATTRIBUTE_DIRECTORY),
                        link: is(FILE_ATTRIBUTE_REPARSE_POINT)
                            && found.dwReserved0 & SURROGATE != 0,
                        size: (found.nFileSizeHigh as u64) << 32 | found.nFileSizeLow as u64,
                        time: found.ftLastWriteTime,
                    });
                }
                if FindNextFileW(search, &mut found) == 0 {
                    break;
                }
            }
            FindClose(search);
        }
    }

    /// Deletes everything that is listed. Links go, what they point to stays.
    pub fn delete(&self) {
        for item in self.items.iter().rev() {
            let path = self.path(item);
            unsafe {
                if item.folder {
                    RemoveDirectoryW(path.z());
                } else {
                    SetFileAttributesW(path.z(), FILE_ATTRIBUTE_NORMAL);
                    DeleteFileW(path.z());
                }
            }
        }
    }
}
