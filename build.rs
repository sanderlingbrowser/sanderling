//! Gives the Windows program its icon, and the name and version that its properties show. Also lets
//! it start in the sandbox for pages.

/// In the sandbox, Windows does not load what belongs to the window system. These libraries need
/// it or would load it, so the program only loads them when it first uses them.
const NOT_FOR_PAGES: [&str; 31] = [
    "api-ms-win-core-winrt-error-l1-1-0",
    "api-ms-win-core-winrt-l1-1-0",
    "combase",
    "comctl32",
    "comdlg32",
    "d2d1",
    "d3d11",
    "d3d12",
    "d3d9",
    "d3dcompiler_47",
    "dcomp",
    "dwmapi",
    "dwrite",
    "dxgi",
    "gdi32",
    "hid",
    "imm32",
    "mf",
    "mfplat",
    "mfreadwrite",
    "ole32",
    "oleaut32",
    "opengl32",
    "propsys",
    "setupapi",
    "shell32",
    "shlwapi",
    "user32",
    "uxtheme",
    "winmm",
    "winspool.drv",
];

/// Tells this build from others, for what one build leaves on the disk and no other may run: machine
/// code. The same sources and options give the same number, so that builds can be repeated.
fn source_mark() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    fn add(path: &std::path::Path, to: &mut DefaultHasher) {
        if path.is_dir() {
            let files = std::fs::read_dir(path).expect("could not list the sources");
            let mut files: Vec<_> = files.map(|file| file.expect("a source").path()).collect();
            files.sort();
            files.iter().for_each(|file| add(file, to));
        } else if let Ok(bytes) = std::fs::read(path) {
            (path.to_string_lossy().replace('\\', "/"), bytes).hash(to);
        }
    }
    let mut hash = DefaultHasher::new();
    for source in ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml", "engine", "js", "src", "vendor", "memory"] {
        println!("cargo:rerun-if-changed={source}");
        add(source.as_ref(), &mut hash);
    }
    for option in ["TARGET", "PROFILE", "OPT_LEVEL", "DEBUG", "CARGO_ENCODED_RUSTFLAGS", "SANDERLING_RELEASE"] {
        println!("cargo:rerun-if-env-changed={option}");
        (option, std::env::var(option).ok()).hash(&mut hash);
    }
    format!("{:016x}", hash.finish())
}

/// A version that people download says what is new in it, see src/whats_new/README.md. Better here
/// than after an hour of building.
fn check_news() {
    let version = std::env::var("SANDERLING_RELEASE").unwrap_or_default();
    let is_test = std::env::var_os("CARGO_FEATURE_TEST_UPDATES").is_some();
    if version.is_empty() || version.starts_with("0.0.0") || is_test {
        return;
    }
    let notes = std::fs::read_to_string("src/whats_new/notes.json").expect("the notes are there");
    if !notes.contains(&format!("\"version\": \"{version}\"")) {
        panic!("src/whats_new/notes.json says nothing about {version}, see the README.md beside it");
    }
}

fn main() {
    check_news();
    println!("cargo:rustc-env=SANDERLING_SOURCE_MARK={}", source_mark());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/sanderling.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        for library in NOT_FOR_PAGES {
            let end = if library.contains('.') { "" } else { ".dll" };
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}{end}");
        }
        // Not every list of libraries has all of them, which is fine.
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    }
    // Keeps one copy of functions that came out the same, as Microsoft's linker does by itself.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|system| system == "linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,--icf=all");
    }
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("packaging/sanderling.ico")
        .set("ProductName", "Sanderling")
        .set("FileDescription", "Sanderling")
        .compile()
        .expect("could not add the icon");
}
