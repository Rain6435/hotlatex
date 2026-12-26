use std::env;
use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=cbindgen.toml");
    println!("cargo:rerun-if-env-changed=HLX_GENERATE_HEADER");

    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let out_header = out_dir.join("hotlatex.h");

    let config = cbindgen::Config::from_file(crate_dir.join("cbindgen.toml"))?;
    let bindings = cbindgen::Builder::new()
        .with_crate(&crate_dir)
        .with_config(config)
        .generate()?;
    bindings.write_to_file(&out_header);

    let workspace_root = crate_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("failed to resolve workspace root from CARGO_MANIFEST_DIR")?;
    let checked_in_header = workspace_root.join("include").join("hotlatex.h");
    let force_generate = env::var("HLX_GENERATE_HEADER").ok().as_deref() == Some("1");

    if force_generate || !checked_in_header.exists() {
        let generated = fs::read(&out_header)?;
        if let Some(parent) = checked_in_header.parent() {
            fs::create_dir_all(parent)?;
        }
        let needs_write = match fs::read(&checked_in_header) {
            Ok(existing) => existing != generated,
            Err(_) => true,
        };
        if needs_write {
            fs::write(&checked_in_header, generated)?;
        }
    }

    Ok(())
}
