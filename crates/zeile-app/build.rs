fn main() {
    println!("cargo:rerun-if-changed=native/launch.m");
    println!("cargo:rerun-if-changed=native/menu.m");
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("native/launch.m")
            .file("native/menu.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("zeile_native");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }
}
