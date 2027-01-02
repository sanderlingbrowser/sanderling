//! Checks how boxes come and go: `@starting-style`, `transition: display ... allow-discrete` and
//! `overlay`, which menus and dialogs use. Also that scripts keep the last word on animations of
//! stylesheets, and what they see of imported stylesheets.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn boxes_come_and_go_smoothly() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/entry_exit.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("entry and exit ready"));
}
