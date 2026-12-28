fn main() {
    println!("cargo::rerun-if-env-changed=PATH");
    // openh264 silently falls back to code that is several times slower.
    if std::process::Command::new("nasm").arg("-v").output().is_err() {
        println!("cargo::warning=nasm is missing, so video decoding will be slow. Install it, run `cargo clean -p openh264-sys2 -p phoka --release`, build again.");
    }
    // Building happens on Linux for both, so ask for the target.
    if std::env::var("CARGO_CFG_UNIX").is_ok() {
        println!("cargo::rerun-if-changed=src/vaapi.c");
        cc::Build::new().file("src/vaapi.c").compile("phoka_vaapi");
        println!("cargo::rustc-link-lib=avcodec");
        println!("cargo::rustc-link-lib=avutil");
    }
    // Icon and name for Explorer, Task Manager and the startup apps list.
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo::rerun-if-changed=phoka.rc");
        println!("cargo::rerun-if-changed=icon.ico");
        let out = std::env::var("OUT_DIR").unwrap() + "/phoka-res.o";
        let done = std::process::Command::new("x86_64-w64-mingw32-windres").args(["phoka.rc", "-O", "coff", "-o", &out]).status();
        assert!(done.is_ok_and(|s| s.success()), "windres failed (part of mingw-w64-binutils)");
        println!("cargo::rustc-link-arg-bins={out}");
    }
}
