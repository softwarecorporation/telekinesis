fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Avoid loading unused transitive frameworks before main, even for short CLI calls.
        println!("cargo:rustc-link-arg-bin=tk=-Wl,-dead_strip_dylibs");
    }
}
