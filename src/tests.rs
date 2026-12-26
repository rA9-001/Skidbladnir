//! Packs files and reads them back with libarchive, which checks every CRC-32 on the way.

use core::ptr::{null, null_mut};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::archive::{self, library};
use crate::deflate::join_crc;
use crate::text::{self, Text};
use crate::tree::Tree;
use crate::{compress, next_word};

fn wide(text: &str) -> Text {
    let units: Vec<u16> = text.encode_utf16().collect();
    text!("~", units)
}

fn string(text: &[u16]) -> String {
    String::from_utf16(text).unwrap()
}

/// Neither random nor regular, so that all kinds of deflate blocks occur.
fn noise(length: usize, mut seed: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity(length);
    while data.len() < length {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        match seed >> 30 {
            0 => data.extend_from_slice(&seed.to_le_bytes()),
            1 => data.extend_from_slice(b"the same words over and over "),
            2 => data.extend(std::iter::repeat_n(seed as u8, (seed >> 20) as usize & 511)),
            _ => data.push(b'a' + (seed >> 24) as u8 % 16),
        }
    }
    data.truncate(length);
    data
}

fn read(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let library = library();
    let path = wide(path.to_str().unwrap());
    let mut files = BTreeMap::new();
    unsafe {
        let archive = (library.read_new)();
        (library.read_support_format_all)(archive);
        (library.read_support_filter_all)(archive);
        assert_eq!(
            (library.read_open_filename_w)(archive, path.z(), 1 << 16),
            0
        );
        let mut entry = null_mut();
        while (library.read_next_header)(archive, &mut entry) == 0 {
            let name = string(text::from_ptr((library.entry_pathname_w)(entry)));
            let mut content = Vec::new();
            loop {
                let (mut data, mut size, mut offset) = (null(), 0, 0);
                match (library.read_data_block)(archive, &mut data, &mut size, &mut offset) {
                    0 => {}
                    archive::EOF => break,
                    _ => panic!("{name}: {}", string(&archive::error(archive))),
                }
                assert_eq!(offset as usize, content.len());
                if size > 0 {
                    content.extend_from_slice(std::slice::from_raw_parts(data.cast(), size));
                }
            }
            files.insert(name, content);
        }
        (library.read_free)(archive);
    }
    files
}

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("compresser-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn what_is_packed_comes_back() {
    assert!(archive::load().is_ok());
    let root = folder("round-trip");
    let piece = 4 << 20;
    let files = [
        ("empty", Vec::new()),
        ("one", b"x".to_vec()),
        ("größe € 日本.txt", noise(5000, 1)),
        ("incompressible", {
            let mut seed = 1u64;
            let mut next = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            };
            (0..100_000).map(|_| next()).collect()
        }),
        ("exactly one piece", noise(piece, 2)),
        ("one piece and a byte", noise(piece + 1, 3)),
        ("two pieces", noise(piece * 2, 4)),
        ("many pieces", noise(piece * 7 + 12345, 5)),
        ("zeros", vec![0; piece * 3 + 7]),
    ];
    let inner = root.join("data").join("sub");
    std::fs::create_dir_all(&inner).unwrap();
    let mut expected = BTreeMap::new();
    expected.insert("data/".to_string(), Vec::new());
    expected.insert("data/sub/".to_string(), Vec::new());
    for (name, content) in files {
        std::fs::write(inner.join(name), &content).unwrap();
        expected.insert(format!("data/sub/{name}"), content);
    }

    let mut tree = Tree {
        root: text::long(&wide(root.to_str().unwrap())),
        items: Vec::new(),
    };
    tree.add(&wide("data"));
    assert_eq!(tree.items.len(), expected.len());
    let zip = root.join("data.zip");
    let result = compress::write_zip(&tree, &wide(zip.to_str().unwrap()));
    assert!(result.is_ok());

    let found = read(&zip);
    assert!(found.keys().eq(expected.keys()), "{:?}", found.keys());
    for (name, content) in &expected {
        assert!(found[name] == *content, "{name} differs");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn deletes_only_what_is_listed() {
    let root = folder("delete");
    std::fs::create_dir_all(root.join("gone/deeper")).unwrap();
    std::fs::write(root.join("gone/deeper/file"), "x").unwrap();
    std::fs::write(root.join("stays"), "x").unwrap();
    let mut tree = Tree {
        root: text::long(&wide(root.to_str().unwrap())),
        items: Vec::new(),
    };
    tree.add(&wide("gone"));
    tree.delete();
    assert!(!root.join("gone").exists() && root.join("stays").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn joins_checksums() {
    // The CRC-32 of "123456789", "1234" and "56789".
    assert_eq!(join_crc(0x9be3e0a3, 0x131da070, 5), 0xcbf43926);
    assert_eq!(join_crc(0, 0xcbf43926, 9), 0xcbf43926);
    assert_eq!(join_crc(0xcbf43926, 0, 0), 0xcbf43926);
}

#[test]
fn takes_paths_apart() {
    let parts = |path: &str| {
        let path = wide(path);
        let (folder, name) = text::split(&path);
        (string(folder), string(name), string(text::stem(name)))
    };
    let is = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(parts("C:\\a b\\c.d.txt"), is("C:\\a b", "c.d.txt", "c.d"));
    assert_eq!(
        parts("C:\\.gitignore"),
        is("C:", ".gitignore", ".gitignore")
    );
    assert_eq!(string(&text::long(&wide("C:\\a"))), "\\\\?\\C:\\a");
    assert_eq!(
        string(&text::long(&wide("\\\\nas\\a"))),
        "\\\\?\\UNC\\nas\\a"
    );
    assert_eq!(string(&text::long(&wide("\\\\?\\C:\\a"))), "\\\\?\\C:\\a");
    assert_eq!(
        string(&text!("~ (~)~", wide("a~b"), text::number(120), wide(""))),
        "a~b (120)"
    );
}

#[test]
fn splits_the_command_line() {
    let line = wide("\"C:\\Program Files\\x.exe\"  compress \"C:\\a b\\\" C:\\c \"\"");
    let mut rest = &line[..];
    let mut words = Vec::new();
    while let Some(word) = next_word(&mut rest) {
        words.push(string(word));
    }
    assert_eq!(
        words,
        [
            "C:\\Program Files\\x.exe",
            "compress",
            "C:\\a b\\",
            "C:\\c",
            ""
        ]
    );
}
