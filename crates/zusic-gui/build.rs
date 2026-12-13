use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/zusic.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_src = manifest_dir.join("../../assets/zusic.ico");
    if !icon_src.exists() {
        panic!("Missing icon asset at {}", icon_src.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // Try winres directly only when both OUT_DIR and icon path are pure ASCII.
    let out_is_ascii = out_dir.to_string_lossy().is_ascii();
    let icon_is_ascii = icon_src.to_string_lossy().is_ascii();

    if target_env != "gnu" || (out_is_ascii && icon_is_ascii) {
        let staged_icon = out_dir.join("zusic.ico");
        fs::copy(&icon_src, &staged_icon).expect("copy icon to OUT_DIR");
        let mut res = winres::WindowsResource::new();
        res.set_icon(staged_icon.to_str().expect("UTF-8 icon path"));
        res.set("ProductName", "Zusic");
        res.set("FileDescription", "Zusic Desktop");
        res.set("InternalName", "Zusic");
        res.set("OriginalFilename", "Zusic.exe");
        res.set("LegalCopyright", "Copyright (c) Zusic Contributors");
        res.compile().expect("winres compile failed");
        return;
    }

    // On x86_64-pc-windows-gnu with non-ASCII workspace paths (e.g. `音乐app`),
    // MinGW `windres.exe` / `gcc -E` fails when given non-ASCII paths.
    // Stage `.ico` and `.rc` into an ASCII-safe temp directory, invoke `windres.exe`
    // with relative filenames, copy the compiled COFF object into OUT_DIR,
    // and link it directly via `cargo:rustc-link-arg`.
    let stage_dir = pick_ascii_stage_dir();
    fs::create_dir_all(&stage_dir).expect("create ASCII staging dir");

    let staged_icon = stage_dir.join("zusic.ico");
    let staged_rc = stage_dir.join("zusic.rc");
    let staged_obj = stage_dir.join("zusic_res.o");

    fs::copy(&icon_src, &staged_icon).expect("copy icon to ASCII staging dir");

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.7.0".to_string());
    let mut parts = pkg_version
        .split('.')
        .map(|s| s.parse::<u16>().unwrap_or(0));
    let ver_major = parts.next().unwrap_or(0);
    let ver_minor = parts.next().unwrap_or(7);
    let ver_patch = parts.next().unwrap_or(0);
    let file_version_comma = format!("{ver_major},{ver_minor},{ver_patch},0");

    let rc_content = format!(
        r#"1 ICON "zusic.ico"

1 VERSIONINFO
FILEVERSION {file_version_comma}
PRODUCTVERSION {file_version_comma}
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
      VALUE "FileDescription", "Zusic Desktop\0"
      VALUE "FileVersion", "{pkg_version}\0"
      VALUE "InternalName", "Zusic\0"
      VALUE "OriginalFilename", "Zusic.exe\0"
      VALUE "ProductName", "Zusic\0"
      VALUE "ProductVersion", "{pkg_version}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    fs::write(&staged_rc, rc_content).expect("write staging .rc file");

    let windres = find_windres();
    let status = Command::new(&windres)
        .current_dir(&stage_dir)
        .args([
            "-i",
            "zusic.rc",
            "-o",
            "zusic_res.o",
            "-O",
            "coff",
            "-F",
            "pe-x86-64",
        ])
        .status()
        .unwrap_or_else(|e| panic!("Failed to invoke `{windres}`: {e}"));

    if !status.success() {
        let _ = fs::remove_dir_all(&stage_dir);
        panic!("`{windres}` exited with status {status}");
    }

    let out_obj = out_dir.join("zusic_res.o");
    fs::copy(&staged_obj, &out_obj).expect("copy compiled resource object to OUT_DIR");
    let _ = fs::remove_dir_all(&stage_dir);

    println!("cargo:rustc-link-arg={}", out_obj.display());
}

fn pick_ascii_stage_dir() -> PathBuf {
    let suffix = format!("zusic_gui_rc_{}", std::process::id());
    let temp = env::temp_dir();
    if temp.to_string_lossy().is_ascii() {
        return temp.join(suffix);
    }
    let fallback = Path::new(r"C:\Windows\Temp");
    if fallback.exists() {
        return fallback.join(suffix);
    }
    temp.join(suffix)
}

fn find_windres() -> String {
    for candidate in ["x86_64-w64-mingw32-windres", "windres"] {
        if Command::new(candidate).arg("--version").output().is_ok() {
            return candidate.to_string();
        }
    }
    "windres".to_string()
}
