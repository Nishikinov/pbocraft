fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR set by cargo");
    let res_path = format!("{out_dir}/app.res");
    let status = std::process::Command::new("windres")
        .arg("app.rc")
        .arg(&res_path)
        .status()
        .expect("failed to run windres (needed for the Windows icon resource)");
    assert!(status.success(), "windres failed to compile app.rc");
    println!("cargo:rustc-link-arg={res_path}");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
