#[cfg(target_os = "windows")]
fn main() {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/windows");
    let manifest = assets.join("Panes.exe.manifest");
    let icon = assets.join("Panes.ico");

    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rerun-if-changed={}", icon.display());

    winresource::WindowsResource::new()
        .set_icon(
            icon.to_str()
                .expect("Windows icon path must be valid UTF-8"),
        )
        .set_manifest_file(
            manifest
                .to_str()
                .expect("Windows manifest path must be valid UTF-8"),
        )
        .compile()
        .expect("failed to compile Windows executable resources");
}

#[cfg(not(target_os = "windows"))]
fn main() {}
