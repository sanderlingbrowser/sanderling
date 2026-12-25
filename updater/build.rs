//! Gives the Windows programs their icon and properties. The manifest asks for the dialogs of
//! today's Windows, and says that no administrator is needed.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../packaging/sanderling.ico");
    println!("cargo:rerun-if-env-changed=SANDERLING_PACKAGE");
    println!("cargo:rerun-if-env-changed=SANDERLING_PACKAGE_VERSION");
    println!("cargo:rustc-check-cfg=cfg(has_package)");
    // The version that the setup program installs. Without it, that program says so.
    if let Ok(package) = std::env::var("SANDERLING_PACKAGE") {
        println!("cargo:rerun-if-changed={package}");
        println!("cargo:rustc-cfg=has_package");
    }
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        windows_resources();
    }
    // Windows looks for DLLs next to a program first. The setup program runs in the folder for
    // downloads, where any page can put files, so it takes them from the system only.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}

fn windows_resources() {
    winresource::WindowsResource::new()
        .set_icon("../packaging/sanderling.ico")
        .set("ProductName", "Sanderling")
        .set("FileDescription", "Sanderling")
        .set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#,
        )
        .compile()
        .expect("could not add the icon");
}
