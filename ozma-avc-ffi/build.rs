// SPDX-License-Identifier: AGPL-3.0-only
fn main() {
    if std::env::var_os("CARGO_FEATURE_NATIVE").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=decoder.c");
    println!("cargo:rerun-if-changed=encoder.c");
    println!("cargo:rerun-if-env-changed=OZMA_AV_INCLUDE");
    let mut build = cc::Build::new();
    if let Some(path) = std::env::var_os("OZMA_AV_INCLUDE") {
        build.include(path);
    }
    build.files(["decoder.c", "encoder.c"]).compile("ozma_avc");
    println!("cargo:rustc-link-lib=dylib=avcodec");
    println!("cargo:rustc-link-lib=dylib=avutil");
}
