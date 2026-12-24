fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    println!("cargo:rustc-link-arg-bin=tk=-Wl,-dead_strip_dylibs");

    // Lazy framework fixups require macOS 27. Never raise the deployment target
    // of a portable build just because the build machine has a newer SDK.
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let minimum = std::env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_default();
    if !matches!(minimum.split('.').next().unwrap().parse::<u32>(), Ok(27..)) {
        return;
    }
    if cfg!(feature = "computer-use") {
        println!("cargo:rustc-link-arg-bin=tk=-Wl,-lazy_framework,ApplicationServices,-lazy_framework,CoreGraphics");
    }
    if cfg!(feature = "search") {
        println!("cargo:rustc-link-arg-bin=tk=-Wl,-lazy_framework,Security");
    }
    if cfg!(any(feature = "computer-use", feature = "search")) {
        println!("cargo:rustc-link-arg-bin=tk=-Wl,-lazy_framework,CoreFoundation");
    }
}
