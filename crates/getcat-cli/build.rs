//! Aligns the Windows PE main-thread stack reserve with macOS and Linux (8 MiB).
//!
//! MSVC defaults the main thread to 1 MiB, whereas sandboxed QuickJS scripts alone budget
//! 512 KiB of native stack alongside Tokio/TLS/HTTP frames. Windows only reserves virtual
//! address space and commits physical pages on demand, so idle RSS is unaffected.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg-bins=/STACK:8388608"),
            Ok("gnu") => println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608"),
            _ => {}
        }
    }
}
