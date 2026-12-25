//! Checks that pages can compile and run WebAssembly, and that a page's content security policy can forbid it.

use std::path::Path;

use sanderling::bench;
use url::Url;

fn title_of(page: &str) -> Option<String> {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages").join(page);
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    bench::measure(browser, url.as_str()).unwrap().title
}

#[test]
fn webassembly_runs() {
    assert_eq!(title_of("webassembly.html").as_deref(), Some("webassembly ready"));
}

#[test]
fn webassembly_can_be_forbidden() {
    assert_eq!(title_of("webassembly_forbidden.html").as_deref(), Some("webassembly forbidden"));
}
