//! Lets the tests on Windows load OpenGL late, as the browser does, see its own `build.rs`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-tests=delayimp.lib");
        println!("cargo:rustc-link-arg-tests=/DELAYLOAD:opengl32.dll");
        // Not every test uses it, which is fine.
        println!("cargo:rustc-link-arg-tests=/IGNORE:4199");
    }
}
