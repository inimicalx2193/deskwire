//! Gives the programs their icon. Windows reads it from a resource section,
//! normally made by a resource compiler, which the Rust GNU toolchain lacks.
//! This writes the same section as an object file for the linker.

use std::{env, fs, path::Path};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;

fn main() {
    let ico = "../icon/deskwire.ico";
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ico}");
    let b = fs::read(ico).expect("the icon file");
    let count = u16::from_le_bytes([b[4], b[5]]) as usize;

    // A group lists the pictures like the file does, but by id, not offset.
    let mut group = b[..6].to_vec();
    let mut pictures = Vec::new();
    for i in 0..count {
        let e = &b[6 + i * 16..][..16];
        let at = |o: usize| u32::from_le_bytes(e[o..o + 4].try_into().unwrap()) as usize;
        let id = i as u32 + 1;
        group.extend(&e[..12]);
        group.extend((id as u16).to_le_bytes());
        pictures.push((id, b[at(12)..][..at(8)].to_vec()));
    }
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("icon.o");
    fs::write(&out, object(&[(RT_ICON, pictures), (RT_GROUP_ICON, vec![(1, group)])])).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn put(out: &mut Vec<u8>, values: &[u32]) {
    values.iter().for_each(|v| out.extend(v.to_le_bytes()));
}

fn object(types: &[(u32, Vec<(u32, Vec<u8>)>)]) -> Vec<u8> {
    // Three levels of folders (type, id, language), then where each item is,
    // then the items. A folder has a 16-byte head and 8 bytes per entry.
    let items: Vec<_> = types.iter().flat_map(|t| &t.1).collect();
    let folder = |n: usize| 16 + 8 * n;
    let ids_at = folder(types.len());
    let langs_at = ids_at + types.iter().map(|t| folder(t.1.len())).sum::<usize>();
    let entries_at = langs_at + folder(1) * items.len();
    const FOLDER: u32 = 1 << 31;
    let head = |out: &mut Vec<u8>, n: usize| put(out, &[0, 0, 0, (n as u32) << 16]);

    let mut d = Vec::new();
    head(&mut d, types.len());
    let mut at = ids_at;
    for (kind, list) in types {
        put(&mut d, &[*kind, at as u32 | FOLDER]);
        at += folder(list.len());
    }
    let mut n = 0;
    for (_, list) in types {
        head(&mut d, list.len());
        for (id, _) in list {
            put(&mut d, &[*id, (langs_at + folder(1) * n) as u32 | FOLDER]);
            n += 1;
        }
    }
    for i in 0..items.len() {
        head(&mut d, 1);
        put(&mut d, &[0x409, (entries_at + 16 * i) as u32]);
    }
    let mut at = (entries_at + 16 * items.len()).next_multiple_of(8);
    for (_, bytes) in &items {
        put(&mut d, &[at as u32, bytes.len() as u32, 0, 0]);
        at += bytes.len().next_multiple_of(8);
    }
    d.resize(d.len().next_multiple_of(8), 0);
    for (_, bytes) in &items {
        d.extend(bytes);
        d.resize(d.len().next_multiple_of(8), 0);
    }

    // The linker adds the section's final address to each item's position.
    let relocations = 60 + d.len();
    let symbols = relocations + 10 * items.len();
    let mut o = Vec::new();
    put(&mut o, &[0x0001_8664, 0, symbols as u32, 1, 0]);
    o.extend(b".rsrc\0\0\0");
    put(&mut o, &[0, 0, d.len() as u32, 60, relocations as u32, 0, items.len() as u32, 0x4040_0040]);
    o.extend(d);
    for i in 0..items.len() {
        put(&mut o, &[(entries_at + 16 * i) as u32, 0]);
        o.extend(3u16.to_le_bytes());
    }
    o.extend(b".rsrc\0\0\0");
    put(&mut o, &[0]);
    o.extend([1, 0, 0, 0, 3, 0]);
    put(&mut o, &[4]);
    o
}
