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

fn main() {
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
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("packaging/sanderling.ico")
        .set("ProductName", "Sanderling")
        .set("FileDescription", "Sanderling")
        .compile()
        .expect("could not add the icon");
}
