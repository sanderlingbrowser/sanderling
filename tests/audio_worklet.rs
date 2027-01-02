//! Checks audio worklets: sound through code of a page on a thread of its own.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn pages_work_on_sound_with_worklets() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/audio_worklet.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("worklets ready"));
}
