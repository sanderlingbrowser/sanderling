//! Lets the tests start themselves in the sandbox of Windows, as the browser's own build.rs does for
//! the browser.

/// The same as there.
const WINDOW_SYSTEM: [&str; 31] = [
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
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-tests=delayimp.lib");
        for library in WINDOW_SYSTEM {
            let end = if library.contains('.') { "" } else { ".dll" };
            println!("cargo:rustc-link-arg-tests=/DELAYLOAD:{library}{end}");
        }
    }
}
