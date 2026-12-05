//! Встраивание значка приложения в exe.
//!
//! Раньше при отсутствии `rc.exe` сборка молча продолжалась без значка — отсюда
//! «иногда в собранной версии нет иконки». Теперь компилятор ресурсов ищется сам
//! (PATH → Windows Kits), а если его нет — сборка останавливается с понятным текстом.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `rc.exe` из PATH (vcvars64 или обычная консоль разработчика).
fn rc_in_path() -> Option<PathBuf> {
    match Command::new("rc.exe").arg("/nologo").arg("/?").output() {
        Ok(_) => Some(PathBuf::from("rc.exe")),
        Err(_) => None,
    }
}

/// `rc.exe` из Windows SDK: самый новый из `Windows Kits\10\bin\<версия>\<арх>`.
fn rc_in_kits() -> Option<PathBuf> {
    let root = std::env::var_os("ProgramFiles(x86)")?;
    let bin = Path::new(&root).join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for v in versions.iter().rev() {
        for arch in ["x64", "x86", "arm64"] {
            let rc = v.join(arch).join("rc.exe");
            if rc.is_file() {
                return Some(rc);
            }
        }
    }
    None
}

fn embed_windows_icon(out: &str) -> String {
    let res = format!("{out}\\app.res");
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if env == "gnu" {
        match Command::new("windres")
            .args(["-i", "app.rc", "-o", &res, "--output-format=coff"])
            .status()
        {
            Ok(s) if s.success() => {}
            Ok(s) => panic!("windres не собрал app.rc ({s}); сборка без значка запрещена"),
            Err(e) => panic!("windres не найден ({e}); сборка без значка запрещена"),
        }
    } else {
        let rc = rc_in_path().or_else(rc_in_kits).unwrap_or_else(|| {
            panic!(
                "Не найден rc.exe (Windows SDK). Запустите build-win.bat или установите \
                 Windows SDK: без него exe собирался бы без значка."
            )
        });
        match Command::new(&rc)
            .args(["/nologo", "/fo", &res, "app.rc"])
            .status()
        {
            Ok(s) if s.success() => {}
            Ok(s) => panic!("{rc:?} не собрал app.rc ({s}); сборка без значка запрещена"),
            Err(e) => panic!("{rc:?} не запустился ({e}); сборка без значка запрещена"),
        }
    }
    res
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    assert!(
        Path::new("app.ico").is_file(),
        "app.ico пропал: без него нет ни значка exe, ни значка окна"
    );

    #[cfg(windows)]
    {
        let out = std::env::var("OUT_DIR").expect("OUT_DIR");
        let res = embed_windows_icon(&out);
        println!("cargo:rustc-link-arg={res}");
    }
}
