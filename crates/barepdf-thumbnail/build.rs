fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=build.rs");
        println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
        println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_ENV");

        let manifest_dir = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR")
                .ok_or_else(|| std::io::Error::other("CARGO_MANIFEST_DIR missing"))?,
        );
        let def_path = manifest_dir.join("exports.def");
        if !def_path.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "Required module definition file missing: {}",
                    def_path.display()
                ),
            )
            .into());
        }
        let def_path_str = def_path.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Module definition path is not valid UTF-8: {}",
                    def_path.display()
                ),
            )
        })?;
        println!("cargo:rerun-if-changed={def_path_str}");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-cdylib-link-arg=/DEF:{def_path_str}");
        }

        let mut res = winresource::WindowsResource::new();
        res.set("OriginalFilename", "BarePDF.Thumbnail.dll");
        res.set("InternalName", "barepdf_thumbnail");
        res.compile()?;
    }

    Ok(())
}
