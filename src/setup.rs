//! Adds the entries to the right-click menu, and removes them.

use alloc::vec::Vec;
use core::ptr::{null, null_mut};

use windows_sys::Win32::Storage::FileSystem::{
    CopyFileW, CreateDirectoryW, DeleteFileW, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
    RemoveDirectoryW,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RegDeleteTreeW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::shell::CLASS_TEXT;
use crate::text::{Text, same};
use crate::ui::{fail, message};

const EXTENSIONS: [&str; 22] = [
    "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst", "tzst",
    "lzma", "cab", "iso", "cpio", "xar", "lzh", "lha", "jar", "apk",
];

pub fn ask() -> bool {
    let answer = message(
        text!(
            "Compresser adds right-click menu entries:\n\n\
             \x20 - Compress to ZIP (files and folders)\n\
             \x20 - Extract here / Extract to folder (zip, rar, 7z, tar, gz, xz, iso, cab...)\n\n\
             Yes = Install    No = Uninstall    Cancel = Do nothing"
        ),
        MB_YESNOCANCEL | MB_ICONQUESTION,
    );
    match answer {
        IDYES => install(),
        IDNO => uninstall(),
        _ => true,
    }
}

/// Replaces the `%variables%` in a path.
fn expand(path: &str) -> Text {
    let path = text!(path);
    Text::from_call(1024, &|to, size| unsafe {
        ExpandEnvironmentStringsW(path.z(), to, size).saturating_sub(1)
    })
}

const PROGRAMS: &str = "%LOCALAPPDATA%\\Programs";
const FOLDER: &str = "%LOCALAPPDATA%\\Programs\\Compresser";
const EXE: &str = "%LOCALAPPDATA%\\Programs\\Compresser\\Compresser.exe";

fn running() -> Text {
    Text::from_call(1024, &|to, size| unsafe {
        GetModuleFileNameW(null_mut(), to, size)
    })
}

/// All keys of the program: the one for COM, two for compressing, and then "Extract here" and
/// "Extract to folder" in turns.
fn keys() -> Vec<Text> {
    let mut keys = Vec::new();
    for key in [
        "Software\\Classes\\CLSID\\~",
        "Software\\Classes\\*\\shell\\Compresser.Zip",
        "Software\\Classes\\Directory\\shell\\Compresser.Zip",
    ] {
        keys.push(text!(key, text!(CLASS_TEXT)));
    }
    for extension in EXTENSIONS {
        for verb in ["Here", "Folder"] {
            keys.push(text!(
                "Software\\Classes\\SystemFileAssociations\\.~\\shell\\Compresser.Extract~",
                text!(extension),
                text!(verb)
            ));
        }
    }
    keys
}

/// Sets a value, with the path of the program in the place of the `~`.
#[inline(never)]
fn set(key: &Text, below: &str, name: &str, value: &str, exe: &Text) -> bool {
    let key = text!("~~", key, text!(below));
    let kind = if value.starts_with('%') {
        REG_EXPAND_SZ
    } else {
        REG_SZ
    };
    let (name, value) = (text!(name), text!(value, exe));
    let size = (value.len() as u32 + 1) * 2;
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.z(),
            name.z(),
            kind,
            value.z().cast(),
            size,
        ) == 0
    }
}

struct Verb {
    label: &'static str,
    model: &'static str,
    /// What starts the program: a subkey, the name of a value in it, and the value.
    below: &'static str,
    name: &'static str,
    value: &'static str,
}

static COMPRESS: Verb = Verb {
    label: "Compress to ZIP",
    // Explorer starts the program once for everything that is selected.
    model: "Player",
    below: "\\DropTarget",
    name: "CLSID",
    value: CLASS_TEXT,
};
static EXTRACT_HERE: Verb = Verb {
    label: "Extract here",
    model: "Document",
    below: "\\command",
    name: "",
    value: "\"~\" extract-here \"%1\"",
};
static EXTRACT_FOLDER: Verb = Verb {
    label: "Extract to folder",
    model: "Document",
    below: "\\command",
    name: "",
    value: "\"~\" extract-folder \"%1\"",
};

pub fn install() -> bool {
    let (exe, own) = (expand(EXE), running());
    if !same(&own, &exe) {
        // The menu keeps working when the download is moved or deleted.
        unsafe {
            CreateDirectoryW(expand(PROGRAMS).z(), null());
            CreateDirectoryW(expand(FOLDER).z(), null());
            if CopyFileW(own.z(), exe.z(), 0) == 0 {
                return fail(text!("~:\n~", exe, Text::last_error()));
            }
        }
    }

    remove_keys();
    let mut good = true;
    for (index, key) in keys().iter().enumerate() {
        let verb = match index {
            0 => {
                good &= set(key, "\\LocalServer32", "", "\"~\"", &exe);
                continue;
            }
            1 | 2 => &COMPRESS,
            _ if index % 2 == 1 => &EXTRACT_HERE,
            _ => &EXTRACT_FOLDER,
        };
        good &= set(key, "", "MUIVerb", verb.label, &exe)
            & set(
                key,
                "",
                "Icon",
                "%SystemRoot%\\System32\\zipfldr.dll,0",
                &exe,
            )
            & set(key, "", "MultiSelectModel", verb.model, &exe)
            & set(key, verb.below, verb.name, verb.value, &exe);
    }
    if !good {
        return fail(text!(
            "The menu entries could not be written to the registry."
        ));
    }
    let text = "Installed.\n\nRight-click any file or folder to use it.\n\
        (On Windows 11 the entries are under \"Show more options\", or Shift+Right-click.)";
    message(text!(text), MB_ICONINFORMATION);
    true
}

pub fn uninstall() -> bool {
    remove_keys();
    let exe = expand(EXE);
    unsafe {
        if same(&running(), &exe) {
            // A running program cannot be deleted, but moved to where Windows cleans up.
            MoveFileExW(
                exe.z(),
                expand("%TEMP%\\Compresser.exe").z(),
                MOVEFILE_REPLACE_EXISTING,
            );
        } else {
            DeleteFileW(exe.z());
        }
        RemoveDirectoryW(expand(FOLDER).z());
    }
    message(text!("Uninstalled."), MB_ICONINFORMATION);
    true
}

fn remove_keys() {
    for key in keys() {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.z()) };
    }
}
