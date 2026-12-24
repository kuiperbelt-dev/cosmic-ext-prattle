fn main() {
    // libespeak-ng1 is on every Ubuntu desktop; the plain .so name only comes with the -dev package.
    println!("cargo:rerun-if-env-changed=ESPEAK_LIB");
    let lib = std::env::var("ESPEAK_LIB").unwrap_or_else(|_| {
        let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        format!("/usr/lib/{arch}-linux-gnu/libespeak-ng.so.1")
    });
    println!("cargo:rustc-link-arg={lib}");
}
