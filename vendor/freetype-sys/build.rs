use std::env;

/// The original asks for the version it brings along. Ubuntu 22.04 has 2.11.1, which has all
/// functions in here that the program uses, or it would not link.
const OLDEST: &str = "24.1.18";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target = env::var("TARGET").unwrap();
    if !target.contains("android") && !target.contains("ohos") {
        pkg_config::Config::new()
            .atleast_version(OLDEST)
            .probe("freetype2")
            .expect("the development files of FreeType are needed, such as libfreetype-dev");
    }
}
