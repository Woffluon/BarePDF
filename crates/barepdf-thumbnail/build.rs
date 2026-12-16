fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
        println!("cargo:rerun-if-changed=exports.def");

        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")?;
        let def_path = std::path::Path::new(&manifest_dir).join("exports.def");
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());

        let mut res = winres::WindowsResource::new();
        res.set("OriginalFilename", "BarePDF.Thumbnail.dll");
        res.set("InternalName", "barepdf_thumbnail");
        res.compile()?;
    }

    Ok(())
}
