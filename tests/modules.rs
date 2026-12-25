//! Checks that modules which compile on other threads run in order and report their errors.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn modules_run_in_order() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/modules.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("modules ready"));
}
