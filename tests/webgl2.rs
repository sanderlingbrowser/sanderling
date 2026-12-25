//! Checks what 3D pages use of WebGL 2. The page has the checks. Needs the feature `webgl`.
#![cfg(feature = "webgl")]

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn draws_with_webgl_2() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/webgl2.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    let title = result.title.unwrap_or_default();
    // Drivers on Windows may not be able to share textures, as in virtual machines.
    if cfg!(windows) && title == "no WebGL 2" {
        return;
    }
    assert_eq!(title, "all right");
}
