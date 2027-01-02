use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(tail_calls)");
    println!("cargo::rustc-check-cfg=cfg(preserve_none)");
    println!("cargo::rerun-if-env-changed=RUSTC");
    // J8_TAIL_CALLS=0 builds the loop dispatch on nightly too (to compare the two)
    println!("cargo::rerun-if-env-changed=J8_TAIL_CALLS");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| String::from("rustc"));
    let version = Command::new(rustc).arg("--version").output().map_or_default(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if version.contains("-nightly") && std::env::var("J8_TAIL_CALLS").as_deref() != Ok("0") {
        println!("cargo::rustc-cfg=tail_calls");
        // LLVM 23 for Windows on ARM: a function with this convention that has something to drop when it unwinds writes its mark for that (-2) over its
        // own return address, and ends the process when it returns.
        let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
        if target("OS") != "windows" || target("ARCH") != "aarch64" {
            println!("cargo::rustc-cfg=preserve_none");
        }
    }
}
