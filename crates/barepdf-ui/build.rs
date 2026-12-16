fn main() -> Result<(), Box<dyn std::error::Error>> {
    slint_build::compile("ui/app_window.slint")?;
    Ok(())
}
