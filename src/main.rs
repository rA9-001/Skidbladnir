//! Compresser: a tiny right-click zip compressor and extractor for Windows.
//!
//! ```text
//! Compresser.exe                          asks whether to install or uninstall
//! Compresser.exe /install
//! Compresser.exe /uninstall
//! Compresser.exe compress <path>...
//! Compresser.exe extract-here <archive>
//! Compresser.exe extract-folder <archive>
//! Compresser.exe -Embedding               started by Explorer, for "Compress to ZIP"
//! ```

// There is no standard library and no C runtime, only system DLLs.
#![cfg_attr(not(test), no_std, no_main)]
#![windows_subsystem = "windows"]

extern crate alloc;

#[macro_use]
mod text;

mod archive;
mod compress;
mod deflate;
mod extract;
#[cfg(not(test))]
mod runtime;
mod setup;
mod shell;
#[cfg(test)]
mod tests;
mod tree;
mod ui;

use windows_sys::Win32::System::Environment::GetCommandLineW;

use alloc::vec::Vec;

use ui::fail;

/// The next word of a command line. Paths are in quotation marks, which they cannot contain.
fn next_word<'a>(line: &mut &'a [u16]) -> Option<&'a [u16]> {
    while let [first, rest @ ..] = *line {
        let end = if *first == b'"' as u16 { b'"' } else { b' ' } as u16;
        let quoted = end != b' ' as u16;
        if *first == end && !quoted {
            *line = rest;
            continue;
        }
        let start = if quoted { rest } else { *line };
        let length = start.iter().position(|&c| c == end).unwrap_or(start.len());
        *line = start.get(length + 1..).unwrap_or_default();
        return Some(&start[..length]);
    }
    None
}

fn run() -> u32 {
    let mut line = unsafe { text::from_ptr(GetCommandLineW()) };
    next_word(&mut line);
    let command = next_word(&mut line);
    let is = |text: &str| command.is_some_and(|command| text::is(command, text));
    let mut path = || next_word(&mut line).map(text::full);

    let good = if command.is_none() {
        setup::ask()
    } else if is("/install") {
        setup::install()
    } else if is("/uninstall") {
        setup::uninstall()
    } else if let Err(error) = archive::load() {
        fail(error)
    } else if is("-Embedding") {
        compress::compress(&shell::receive())
    } else if is("compress") {
        compress::compress(&core::iter::from_fn(path).collect::<Vec<_>>())
    } else if let Some(path) = path().filter(|_| is("extract-here") || is("extract-folder")) {
        extract::extract(&path, is("extract-folder"))
    } else {
        fail(text!("Unknown command, or no path."))
    };
    !good as u32
}

#[cfg(test)]
fn main() {
    run();
}
