//! Checks that transitions start, turn around, end and stay away as they should, also where a style says `transition: all`.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn transitions_start_and_end() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/transitions.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("transitions ready"));
}
