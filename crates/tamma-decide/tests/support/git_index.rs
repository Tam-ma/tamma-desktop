//! Git index files built byte by byte, at the sizes the index check allows and past them.
#![allow(dead_code)]
#![allow(clippy::unwrap_used)]

/// The matcher's caps (`MAX_INDEX_BYTES`, `MAX_INDEX_ENTRIES`), written out here so that a
/// change to either is seen.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 200_000;

const CHECKSUM: usize = 20;

/// `n` ordinary source paths, about as long and as deep as a large repository's.
pub fn names(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "packages/area-{:03}/src/components/feature-{:04}/file_{i:06}.ts",
                i / 1000,
                i / 20
            )
        })
        .collect()
}

fn header(version: u32, entries: usize) -> Vec<u8> {
    let mut d = b"DIRC".to_vec();
    d.extend_from_slice(&version.to_be_bytes());
    d.extend_from_slice(&u32::try_from(entries).unwrap().to_be_bytes());
    d
}

/// An entry's fixed part: a regular file, with nothing else set.
fn fixed_part(name_len: usize) -> [u8; 62] {
    let mut e = [0u8; 62];
    e[24..28].copy_from_slice(&0o100_644_u32.to_be_bytes());
    let flags = u16::try_from(name_len.min(0xFFF)).unwrap();
    e[60..62].copy_from_slice(&flags.to_be_bytes());
    e
}

fn v2_entries(names: &[String]) -> Vec<u8> {
    let mut d = header(2, names.len());
    for name in names {
        let start = d.len();
        d.extend_from_slice(&fixed_part(name.len()));
        d.extend_from_slice(name.as_bytes());
        d.push(0);
        while (d.len() - start) % 8 != 0 {
            d.push(0);
        }
    }
    d
}

/// A version 2 index of these names.
pub fn index_v2(names: &[String]) -> Vec<u8> {
    let mut d = v2_entries(names);
    d.extend_from_slice(&[0; CHECKSUM]);
    d
}

/// A version 2 index of these names, `size` bytes long: a `TREE` extension fills it.
pub fn index_v2_of_size(names: &[String], size: usize) -> Vec<u8> {
    let mut d = v2_entries(names);
    let fill = size - d.len() - 8 - CHECKSUM;
    d.extend_from_slice(b"TREE");
    d.extend_from_slice(&u32::try_from(fill).unwrap().to_be_bytes());
    d.resize(size, 0);
    d
}

/// A version 4 index of `entries` entries that all spell `name`: the first in full, each other
/// as "the name before, unchanged".
pub fn index_v4(name: &str, entries: usize) -> Vec<u8> {
    let mut d = header(4, entries);
    for i in 0..entries {
        d.extend_from_slice(&fixed_part(name.len()));
        d.push(0);
        if i == 0 {
            d.extend_from_slice(name.as_bytes());
        }
        d.push(0);
    }
    d.extend_from_slice(&[0; CHECKSUM]);
    d
}
