//! Unpacks everything that libarchive can read.

use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Environment::SetCurrentDirectoryW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::archive::{self, Archive, check, error, library};
use crate::compress::processors;
use crate::text::{self, Kind, Text};
use crate::tree::{Item, Tree};
use crate::ui::{self, Locked};

/// More threads than this do not create files any faster.
const MOST: usize = 8;

/// `photos.tar.gz` goes to `photos`.
fn folder_name(name: &[u16]) -> Text {
    let stem = text::stem(name);
    let shorter = text::stem(stem);
    if text::is(&stem[shorter.len()..], ".tar") {
        text!("~", shorter)
    } else if stem.len() < name.len() {
        text!("~", stem)
    } else {
        text!("~_files", name)
    }
}

#[inline(never)]
pub fn extract(archive: &[u16], to_folder: bool) -> bool {
    let (parent, name) = text::split(archive);
    let mut tree = Tree {
        root: text::long(parent),
        items: Vec::new(),
    };
    tree.add(name);
    let Some(Item {
        size,
        folder: false,
        ..
    }) = tree.items.pop()
    else {
        return ui::fail(text!("File not found:\n~", archive));
    };
    let path = text::long(archive);

    let mut folder = text!("~", parent);
    if to_folder {
        folder = text::unused(&text!("~\\~", parent, folder_name(name)), &[]);
        if unsafe { CreateDirectoryW(text::long(&folder).z(), null()) } == 0 {
            return ui::fail(Text::last_error());
        }
    }
    // libarchive writes relative to the current directory.
    let enter = |folder: &[u16]| unsafe { SetCurrentDirectoryW(text!("~\\", folder).z()) };
    enter(&folder);

    let work = &mut || {
        ui::TOTAL.store(size, Relaxed);
        let job = Job {
            path: &path,
            name,
            next: AtomicUsize::new(0),
            links: AtomicBool::new(false),
            passwords: Locked::new(Vec::new()),
            overwrite: Locked::new(None),
            result: Locked::new(Ok(())),
            disks: Locked::new(Vec::new()),
        };
        // Not worth it for small archives.
        let threads = processors().min(MOST).min(1 + (size >> 16) as usize);
        if threads > 1 && job.is_zip() {
            // Every thread reads the archive by itself, and unpacks the entries it gets first.
            ui::parallel(threads, &|| job.unpack(Pass::Shared));
            job.disks.with(Vec::clear);
            // Links come last, so that no other thread can end up writing through one.
            if job.links.load(Relaxed) {
                job.unpack(Pass::Links);
            }
        } else {
            job.unpack(Pass::Everything);
        }
        job.disks.with(Vec::clear);
        job.result.with(|result| core::mem::replace(result, Ok(())))
    };
    let title = text!("Extracting ~", name);
    let good = ui::run(title, "Extracted with warnings:", work);
    if !good && to_folder {
        enter(parent);
        tree.add(text::split(&folder).1);
        tree.delete();
    }
    good
}

/// Which entries to look at.
#[derive(Clone, Copy, PartialEq)]
enum Pass {
    Everything,
    /// Together with other threads, which leaves out links.
    Shared,
    Links,
}

struct Job<'a> {
    path: &'a Text,
    name: &'a [u16],
    /// The next entry that no thread has taken yet.
    next: AtomicUsize,
    /// There are entries that are neither files nor folders.
    links: AtomicBool,
    /// All that the user entered.
    passwords: Locked<Vec<Vec<u8>>>,
    /// What the user answered, once for the whole archive.
    overwrite: Locked<Option<bool>>,
    result: Locked<Result<(), Text>>,
    /// What has been written with. Closing these sets the times of the folders, so it has to
    /// wait until every thread is done.
    disks: Locked<Vec<Handle>>,
}

/// An archive that is read, or that writes to the current directory.
struct Handle(Archive, unsafe extern "C" fn(Archive) -> c_int);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) };
    }
}

/// How many of the passwords a reader has tried.
struct Tried<'a>(&'a Job<'a>, usize);

/// Called by libarchive until the password is right.
unsafe extern "C" fn next_password(_: Archive, tried: *mut c_void) -> *const u8 {
    let Tried(job, tried) = unsafe { &mut *tried.cast::<Tried>() };
    ui::ask(|| {
        job.passwords.with(|passwords| {
            if *tried == passwords.len() && !ui::stopped() {
                let title = match *tried {
                    0 => "Password for ~:",
                    _ => "Wrong password. Password for ~:",
                };
                match ui::password(text!(title, job.name)) {
                    Some(password) => passwords.push(password),
                    None => ui::stop(),
                }
            }
            *tried += 1;
            passwords.get(*tried - 1).map_or(null(), Vec::as_ptr)
        })
    })
}

impl Job<'_> {
    fn open(&self, tried: &mut Tried) -> Result<Handle, Text> {
        let library = library();
        unsafe {
            let archive = (library.read_new)();
            let reader = Handle(archive, library.read_free);
            (library.read_support_format_all)(archive);
            (library.read_support_format_raw)(archive);
            (library.read_support_filter_all)(archive);
            let tried = (&raw mut *tried).cast();
            (library.read_set_passphrase_callback)(archive, tried, next_password);
            check(
                archive,
                (library.read_open_filename_w)(archive, self.path.z(), 64 << 10),
            )?;
            Ok(reader)
        }
    }

    fn is_zip(&self) -> bool {
        self.open(&mut Tried(self, 0)).is_ok_and(|reader| unsafe {
            (library().read_next_header)(reader.0, &mut null_mut());
            (library().format)(reader.0) == archive::FORMAT_ZIP
        })
    }

    fn unpack(&self, pass: Pass) {
        let disk = unsafe {
            let disk = (library().write_disk_new)();
            (library().write_disk_set_options)(disk, archive::SAFE);
            disk
        };
        self.disks
            .with(|disks| disks.push(Handle(disk, library().write_free)));
        let result = self.unpack_to(disk, pass);
        // After Cancel, errors are only a consequence of it.
        if result.is_err() && !ui::stopped() {
            self.result.with(|first| {
                if first.is_ok() {
                    *first = result;
                }
            });
            ui::stop();
        }
    }

    fn unpack_to(&self, disk: Archive, pass: Pass) -> Result<(), Text> {
        let library = library();
        let mut tried = Tried(self, 0);
        let reader = self.open(&mut tried)?;
        let archive = reader.0;
        let take = || self.next.fetch_add(1, Relaxed);
        let mut mine = if pass == Pass::Shared { take() } else { 0 };

        for index in 0.. {
            if ui::stopped() {
                break;
            }
            let mut entry = null_mut();
            let result = unsafe { (library.read_next_header)(archive, &mut entry) };
            if result == archive::EOF {
                break;
            }
            if result <= archive::FATAL {
                return Err(error(archive));
            }
            if pass == Pass::Shared {
                if index != mine {
                    continue;
                }
                mine = take();
            }
            if result < archive::WARN {
                ui::warn(self.name, error(archive));
                continue;
            }

            let kind = unsafe { (library.entry_filetype)(entry) } as u32;
            let link = kind != archive::REGULAR && kind != archive::DIRECTORY;
            if link && pass == Pass::Shared {
                self.links.store(true, Relaxed);
                continue;
            }
            if !link && pass == Pass::Links {
                continue;
            }

            let name = unsafe {
                if (library.format)(archive) == archive::FORMAT_RAW {
                    // Something like `text.txt.gz`. Otherwise it is not compressed either.
                    if (library.filter_count)(archive) < 2 {
                        return Err(text!("Not an archive"));
                    }
                    (library.entry_copy_pathname_w)(entry, text!("~", text::stem(self.name)).z());
                }
                let name = (library.entry_pathname_w)(entry);
                if name.is_null() {
                    Text::from_ansi((library.entry_pathname)(entry))
                } else {
                    text!("~", text::from_ptr(name))
                }
            };
            if name.is_empty() {
                ui::warn(self.name, text!("Unreadable name"));
                continue;
            }
            // On Windows, libarchive overlooks paths that start with a single slash.
            let absolute = |path: &u16| *path == b'/' as u16 || *path == b'\\' as u16;
            if absolute(&name[0])
                || unsafe { (library.entry_hardlink_w)(entry).as_ref() }.is_some_and(absolute)
            {
                ui::warn(&name, text!("Path is absolute"));
                continue;
            }
            ui::working_on(&name);
            if kind != archive::DIRECTORY && !self.may_write(&name) {
                continue;
            }

            let failed = |archive| text!("~: ~", name, error(archive));
            let (mut data, mut size, mut offset) = (null(), 0, 0);
            let mut read = || unsafe {
                let result = (library.read_data_block)(archive, &mut data, &mut size, &mut offset);
                if result < archive::WARN {
                    return Err(failed(archive));
                }
                Ok((result != archive::EOF).then_some((data, size, offset)))
            };
            // Nothing is created or overwritten before the password is known to be right.
            let mut block = read()?;

            let result = unsafe { (library.write_header)(disk, entry) };
            if result <= archive::WARN {
                ui::warn(&name, error(disk));
            }
            if result < archive::WARN {
                continue;
            }
            while let Some((data, size, offset)) = block
                && !ui::stopped()
            {
                unsafe {
                    if (library.write_data_block)(disk, data, size, offset) < archive::WARN as isize
                    {
                        return Err(failed(disk));
                    }
                    let read = (library.filter_bytes)(archive, -1);
                    ui::DONE.fetch_max(read as u64, Relaxed);
                }
                block = read()?;
            }
            if unsafe { (library.write_finish_entry)(disk) } < archive::WARN {
                return Err(failed(disk));
            }
        }
        Ok(())
    }

    /// Whether the file is new, or the user wants to overwrite what is there.
    fn may_write(&self, name: &[u16]) -> bool {
        // This also turns slashes into backslashes.
        if text::kind(&text::full(name)) != Kind::File {
            return !ui::stopped();
        }
        ui::ask(|| {
            self.overwrite.with(|overwrite| {
                if overwrite.is_none() && !ui::stopped() {
                    let question = text!(
                        "Some files already exist, e.g.:\n~\n\n\
                         Yes = Overwrite all    No = Skip existing    Cancel = Stop",
                        name
                    );
                    match ui::message(question, MB_YESNOCANCEL | MB_ICONWARNING) {
                        IDCANCEL => ui::stop(),
                        answer => *overwrite = Some(answer == IDYES),
                    }
                }
                *overwrite == Some(true)
            })
        })
    }
}
