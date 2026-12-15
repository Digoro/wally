fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    // Run with the caller's normal rights; the app offers "restart as administrator" on demand.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='asInvoker' uiAccess='false'");
    // Load all imported DLLs from System32 only (no exe-folder / CWD DLL planting).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    // Embed the application icon (resource id 1).
    println!("cargo:rerun-if-changed=wally.rc");
    println!("cargo:rerun-if-changed=assets/wally.ico");
    embed_resource::compile("wally.rc", embed_resource::NONE).manifest_optional().unwrap();
}
