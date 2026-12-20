use std::env;
use std::fs;
use std::path::PathBuf;

/// Compiles `assets/app.ico` into a standard 32-bit Windows `.res` resource file (`RT_ICON` 1..=N
/// + `RT_GROUP_ICON` ID 1) and links it into `Linverno.exe` with zero external tool/crate deps.
/// GPUI's `gpui-pre-windows` automatically loads `RT_GROUP_ICON` ID 1 for `WNDCLASSW.hIcon`,
/// while Windows Explorer / Taskbar / Alt+Tab load all embedded multi-resolution frames (16–256 px).
fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("assets").join("app.ico");
    let Ok(ico) = fs::read(&ico_path) else {
        return;
    };
    if ico.len() < 6 {
        return;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return;
    }

    let mut res = Vec::with_capacity(ico.len() + 512);
    // 1. Standard 32-byte empty RES header identifying 32-bit resource format
    push_res_entry(&mut res, 0, 0, &[], 0, 0);

    // 2. Build RT_GROUP_ICON (type 14, ID 1) & emit each RT_ICON (type 3, ID 1..=count)
    let mut grp = Vec::with_capacity(6 + count * 14);
    grp.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    grp.extend_from_slice(&1u16.to_le_bytes()); // idType = ICON
    grp.extend_from_slice(&(count as u16).to_le_bytes()); // idCount

    for i in 0..count {
        let entry_off = 6 + i * 16;
        let bytes_in_res = u32::from_le_bytes([
            ico[entry_off + 8],
            ico[entry_off + 9],
            ico[entry_off + 10],
            ico[entry_off + 11],
        ]) as usize;
        let img_off = u32::from_le_bytes([
            ico[entry_off + 12],
            ico[entry_off + 13],
            ico[entry_off + 14],
            ico[entry_off + 15],
        ]) as usize;
        if img_off + bytes_in_res > ico.len() {
            return;
        }
        let icon_id = (i + 1) as u16;
        // GRPICONDIRENTRY: first 12 bytes of ICONDIRENTRY + 2-byte nID
        grp.extend_from_slice(&ico[entry_off..entry_off + 12]);
        grp.extend_from_slice(&icon_id.to_le_bytes());

        // RT_ICON = 3
        push_res_entry(
            &mut res,
            3,
            icon_id,
            &ico[img_off..img_off + bytes_in_res],
            0x1030,
            0x0409,
        );
    }

    // RT_GROUP_ICON = 14, ID = 1 (exact ID loaded by gpui-pre-windows `LoadImageW(..., PCWSTR(1))`)
    push_res_entry(&mut res, 14, 1, &grp, 0x1030, 0x0409);

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("linverno_icon.res");
    fs::write(&res_path, &res).expect("write linverno_icon.res");

    // Link .res only into binary targets (not test harnesses that might collide, or bins cleanly)
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn push_res_entry(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    data: &[u8],
    mem_flags: u16,
    lang_id: u16,
) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&lang_id.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
