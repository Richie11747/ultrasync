//! Icon, version and settings of the programs.
fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    println!("cargo:rerun-if-changed=app.manifest");
    winresource::WindowsResource::new()
        .set_icon_with_id("icon.ico", "1")
        .set("ProductName", "UltraSync")
        .set("FileDescription", "UltraSync")
        .set_manifest_file("app.manifest")
        .compile()
        .expect("resources of the programs");
}
