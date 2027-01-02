fn main() {
    println!("cargo:rerun-if-changed=res");
    // Without the line breaks and the indentation.
    let manifest: String = include_str!("res/compresser.manifest")
        .lines()
        .map(str::trim)
        .collect();
    winresource::WindowsResource::new()
        .set("ProductName", "Compresser")
        .set("FileDescription", "Compresser")
        .set_icon_with_id("res/skidbladnir.ico", "1")
        .set_manifest(&manifest)
        .append_rc_content(include_str!("res/dialogs.rc"))
        .compile()
        .expect("could not compile the Windows resources");
    // Nothing in the file that is not needed to run it.
    println!("cargo:rustc-link-arg-bins=/DEBUG:NONE");
    println!("cargo:rustc-link-arg-bins=/EMITPOGOPHASEINFO");
    println!("cargo:rustc-link-arg-bins=/MERGE:.pdata=.rdata");
}
