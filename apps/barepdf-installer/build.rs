fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=ui/installer_window.slint");
    println!("cargo:rerun-if-changed=assets/mark-dark.svg");
    println!("cargo:rerun-if-changed=assets/mark-light.svg");
    slint_build::compile("ui/installer_window.slint")?;

    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=build.rs");
        println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

        let manifest_dir = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR")
                .ok_or_else(|| std::io::Error::other("CARGO_MANIFEST_DIR missing"))?,
        );
        let ico_path = manifest_dir.join("../../assets/app.ico");
        if !ico_path.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "Required application icon is missing at expected path: {}",
                    ico_path.display()
                ),
            )
            .into());
        }
        println!("cargo:rerun-if-changed={}", ico_path.display());

        let mut res = winresource::WindowsResource::new();
        let ico_path = ico_path
            .to_str()
            .ok_or_else(|| std::io::Error::other("Icon path is not UTF-8"))?;
        res.set_icon(ico_path);
        res.set("ProductName", "BarePDF Installer");
        res.set("FileDescription", "BarePDF Setup");
        res.set_manifest(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 & 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#,
        );
        res.compile()?;
    }

    Ok(())
}
