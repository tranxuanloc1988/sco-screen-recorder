//! F6: embed a Windows VERSIONINFO resource into recorder-gui.exe.
//!
//! The .rc file is generated into OUT_DIR from Cargo package metadata so
//! the resource can never drift from `Cargo.toml`'s `version`.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    // FILEVERSION/PRODUCTVERSION need four u16s: "1.0.0" -> 1,0,0,0;
    // pre-release/build metadata digits append as the 4th field
    // ("0.6.0-alpha.1" -> 0,6,0,1).
    let mut nums = version
        .split(['.', '-', '+'])
        .filter_map(|s| s.parse::<u16>().ok());
    let v = [
        nums.next().unwrap_or(0),
        nums.next().unwrap_or(0),
        nums.next().unwrap_or(0),
        nums.next().unwrap_or(0),
    ];

    // Branded app icon: resource id 1 (first/lowest group icon wins the
    // EXE slot — taskbar, alt-tab, taskmgr, shortcuts). Path is absolute;
    // forward slashes keep the rc string free of escape ambiguity.
    let ico = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("sco.ico")
        .to_string_lossy()
        .replace('\\', "/");
    println!("cargo:rerun-if-changed={ico}");

    let rc = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "SCO\0"
            VALUE "FileDescription", "SCO Screen Recorder V3\0"
            VALUE "FileVersion", "{ver}\0"
            VALUE "InternalName", "recorder-gui\0"
            VALUE "OriginalFilename", "recorder-gui.exe\0"
            VALUE "ProductName", "SCO Screen Recorder V3\0"
            VALUE "ProductVersion", "{ver}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        a = v[0],
        b = v[1],
        c = v[2],
        d = v[3],
        ver = version
    );

    let rc_path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("version.rc");
    fs::write(&rc_path, rc).expect("write version.rc");

    println!("cargo:rerun-if-changed=build.rs");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_optional()
        .expect("embed VERSIONINFO resource");
}
