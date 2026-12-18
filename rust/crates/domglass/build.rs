//! Puts assets/domglass.ico into the exe as its icon (group 1, the one Explorer and the taskbar show). The Windows SDK's rc.exe
//! is not needed: a .res holding icons is a short binary format, written here and handed to link.exe as one more input.
//! The icon itself is drawn by tools/icon-gen.py.

use std::path::PathBuf;

fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// One .res entry with a numeric type and name: a 32-byte header, then the data padded to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(id.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(flags.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // language: neutral
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn res_from_ico(ico: &[u8]) -> Vec<u8> {
    assert!(ico.len() >= 6 && u16le(ico, 0) == 0 && u16le(ico, 2) == 1, "not an .ico");
    let n = u16le(ico, 4) as usize;
    assert!(n > 0 && ico.len() >= 6 + 16 * n, "the .ico directory is cut");
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]); // the empty entry every .res starts with
    let mut group = Vec::with_capacity(6 + 14 * n);
    group.extend([0, 0, 1, 0]);
    group.extend((n as u16).to_le_bytes());
    for i in 0..n {
        let d = &ico[6 + 16 * i..6 + 16 * (i + 1)];
        let (size, at) = (u32le(d, 8) as usize, u32le(d, 12) as usize);
        assert!(at + size <= ico.len(), "icon {i} points past the end of the .ico");
        let id = (i + 1) as u16;
        entry(&mut res, 3, id, 0x1010, &ico[at..at + size]); // RT_ICON, moveable | discardable
        group.extend(&d[..12]); // width, height, colors, reserved, planes, bit count, bytes
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, 14, 1, 0x1030, &group); // RT_GROUP_ICON 1
    res
}

fn main() {
    let ico_path = PathBuf::from("assets/domglass.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return; // the .res goes to link.exe; other linkers would need it converted
    }
    let ico = std::fs::read(&ico_path).expect("assets/domglass.ico (python tools/icon-gen.py draws it)");
    let res = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("domglass.res");
    std::fs::write(&res, res_from_ico(&ico)).unwrap();
    println!("cargo:rustc-link-arg-bins={}", res.display());
}
