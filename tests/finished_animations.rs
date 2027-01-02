//! Checks that animations of stylesheets that are over do not start again, or end again, only because
//! the page changes some other style.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn finished_animations_stay_finished() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/finished_animations.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("animations stay finished"));
}
