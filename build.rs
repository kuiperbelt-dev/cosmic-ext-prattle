fn main() {
    // `cargo:rustc-link-arg` of a library crate does not reach the programs that use it.
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let lib = std::env::var("ESPEAK_LIB").unwrap_or_else(|_| format!("/usr/lib/{arch}-linux-gnu/libespeak-ng.so.1"));
    println!("cargo:rerun-if-env-changed=ESPEAK_LIB");
    println!("cargo:rustc-link-arg={lib}");
}
