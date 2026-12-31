//! Embeds the application icon into the Windows executable.
//!
//! `windres` normally compiles an `.rc` script, but that needs a working C preprocessor, which
//! the Rust GNU toolchain's minimal binutils does not reliably provide. Instead this script
//! converts `assets/icon.ico` into the documented binary `.res` format itself and only asks
//! `windres` to turn that into a COFF object (`-J res -O coff`, no preprocessing involved).

use std::path::PathBuf;
use std::process::Command;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const LANG_EN_US: u16 = 0x0409;
const MEMORY_FLAGS: u16 = 0x1030;

fn find_windres() -> Option<PathBuf> {
    for name in ["windres", "windres.exe", "x86_64-w64-mingw32-windres", "x86_64-w64-mingw32-windres.exe"] {
        if Command::new(name).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(PathBuf::from(name));
        }
    }
    // Not on PATH: look inside the active toolchain's self-contained binutils directory.
    let output = Command::new("rustc").args(["--print", "sysroot"]).output().ok()?;
    let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    for entry in std::fs::read_dir(sysroot.join("lib").join("rustlib")).ok()?.flatten() {
        let dir = entry.path().join("bin").join("self-contained");
        for name in ["windres.exe", "windres"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn push_padded(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// One RESOURCEHEADER + data block. `HeaderSize` includes the two leading DWORDs.
fn push_resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes()); // 8 + 4(type) + 4(name) + 16(info)
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&MEMORY_FLAGS.to_le_bytes());
    out.extend_from_slice(&LANG_EN_US.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    push_padded(out, data);
}

/// Builds a `.res` file holding the icon images and their group, as Windows expects.
fn build_res(ico: &[u8]) -> Vec<u8> {
    assert!(ico.len() >= 6 && u16_at(ico, 0) == 0 && u16_at(ico, 2) == 1, "assets/icon.ico is not a valid icon");
    let count = u16_at(ico, 4) as usize;

    let mut images: Vec<(u8, u8, u8, u8, u16, u16, &[u8])> = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let size = u32_at(ico, base + 8) as usize;
        let offset = u32_at(ico, base + 12) as usize;
        images.push((
            ico[base],
            ico[base + 1],
            ico[base + 2],
            ico[base + 3],
            u16_at(ico, base + 4),
            u16_at(ico, base + 6),
            &ico[offset..offset + size],
        ));
    }

    // Every .res file starts with a null entry: DataSize = 0, HeaderSize = 0x20.
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0x20u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);

    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    group.extend_from_slice(&(count as u16).to_le_bytes());

    for (i, (w, h, colors, reserved, planes, bits, data)) in images.iter().enumerate() {
        let id = (i + 1) as u16;
        push_resource(&mut out, RT_ICON, id, data);
        group.push(*w);
        group.push(*h);
        group.push(*colors);
        group.push(*reserved);
        group.extend_from_slice(&planes.to_le_bytes());
        group.extend_from_slice(&bits.to_le_bytes());
        group.extend_from_slice(&(data.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_resource(&mut out, RT_GROUP_ICON, 1, &group);
    out
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The .res -> COFF conversion below uses windres; MSVC builds keep the default icon.
        return;
    }

    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres not found; the executable will use the default icon");
        return;
    };

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = std::fs::read(manifest.join("assets").join("icon.ico")).expect("reading assets/icon.ico");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("vividcar-icon.res");
    let obj_path = out_dir.join("vividcar-icon.obj");
    std::fs::write(&res_path, build_res(&ico)).expect("writing the resource file");

    let target = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "pe-i386",
        Ok("aarch64") => "pe-aarch64",
        _ => "pe-x86-64",
    };

    let status = Command::new(&windres)
        .args(["-J", "res", "-O", "coff", "-F", target, "-i"])
        .arg(&res_path)
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("running windres");
    if !status.success() {
        panic!("windres failed to convert the icon resource");
    }

    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}
