//! The window system is switched off in the sandbox, so what belongs to it must not be loaded when
//! the program starts, only when it is first used.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo::rustc-link-arg-tests=delayimp.lib");
        for library in ["gdi32", "shell32", "user32"] {
            println!("cargo::rustc-link-arg-tests=/DELAYLOAD:{library}.dll");
        }
    }
}
