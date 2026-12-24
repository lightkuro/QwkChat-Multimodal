fn main() {
    // the author's own extras need files that aren't in the repository: say so, rather than "couldn't read private/…"
    for (feature, file) in [("THEATER", "private/theater.rs"), ("IMAGE_APPS", "private/image_apps.rs"), ("LINK_CLIPS", "private/clips.rs")] {
        if std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some() && !std::path::Path::new(file).exists() {
            panic!("the feature {} needs {file}, which isn't part of the public source: build without it", feature.to_lowercase().replace('_', "-"));
        }
    }

    // (ui/menus holds this app's look for Slint's right-click menus)
    let menus = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("ui").join("menus");
    println!("cargo:rerun-if-changed=ui/menus/menu.slint");
    slint_build::compile_with_config("ui/app.slint", slint_build::CompilerConfiguration::new().with_include_paths(vec![menus])).expect("Slint build failed");

    // Exe icon (resource id 1, also used for the window), version info, and a manifest for sharp rendering at any scale.
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/app.ico")
        .set("FileDescription", "QwkChat")
        .set("ProductName", "QwkChat")
        .set("OriginalFilename", "QwkChat.exe")
        .set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application>
  </compatibility>
</assembly>"#,
        );
    res.compile().expect("resource compile failed");
}
