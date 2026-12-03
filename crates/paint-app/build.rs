use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.ico");

    #[cfg(windows)]
    {
        let out = std::env::var("OUT_DIR").expect("OUT_DIR");
        let res = format!("{out}\\app.res");
        let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        let (program, args): (&str, Vec<&str>) = if env == "gnu" {
            ("windres", vec!["-i", "app.rc", "-o", &res, "--output-format=coff"])
        } else {
            ("rc.exe", vec!["/nologo", "/fo", &res, "app.rc"])
        };
        match Command::new(program).args(args).status() {
            Ok(s) if s.success() => println!("cargo:rustc-link-arg={res}"),
            Ok(s) => eprintln!("{program} failed: {s}; exe icon not embedded"),
            Err(e) => eprintln!("{program} not found: {e}; exe icon not embedded"),
        }
    }
}
