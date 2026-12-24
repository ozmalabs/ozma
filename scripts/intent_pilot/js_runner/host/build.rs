use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn run(command: &mut Command, what: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("failed to start {what}: {error}"));
    if !status.success() {
        panic!("{what} failed with {status}");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=csrc/bridge.cc");
    println!("cargo:rerun-if-env-changed=OZMA_LIBNODE");
    println!("cargo:rerun-if-env-changed=OZMA_NODE_INCLUDE");
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=AR");

    let default_libnode = PathBuf::from(
        "/tmp/opencode/ozma-js-feasibility/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127",
    );
    let libnode = env::var_os("OZMA_LIBNODE")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_libnode.clone());
    if !libnode.is_absolute() {
        panic!("OZMA_LIBNODE must be an absolute path, got {}", libnode.display());
    }
    if !libnode.is_file() {
        panic!(
            "libnode.so.127 not found at {} (set OZMA_LIBNODE to the absolute path of libnode.so.127)",
            libnode.display()
        );
    }

    let libnode = fs::canonicalize(&libnode).unwrap_or(libnode);
    let libdir = libnode
        .parent()
        .unwrap_or_else(|| panic!("OZMA_LIBNODE has no parent: {}", libnode.display()))
        .to_path_buf();

    let include = match env::var_os("OZMA_NODE_INCLUDE") {
        Some(value) => PathBuf::from(value),
        None => libdir.join("include"),
    };
    if !include.join("node.h").is_file() {
        panic!(
            "Node headers not found: {} (set OZMA_NODE_INCLUDE or keep include/ beside libnode.so.127)",
            include.join("node.h").display()
        );
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let object = out_dir.join("ozma_node_bridge.o");
    let archive = out_dir.join("libozma_node_bridge.a");

    let cxx = env::var_os("CXX").unwrap_or_else(|| "g++".into());
    run(
        Command::new(&cxx)
            .arg("-std=c++17")
            .arg("-O2")
            .arg("-fPIC")
            .arg("-I")
            .arg(&include)
            .arg("-c")
            .arg("csrc/bridge.cc")
            .arg("-o")
            .arg(&object),
        "C++ bridge compilation",
    );

    let ar = env::var_os("AR").unwrap_or_else(|| "ar".into());
    run(
        Command::new(&ar)
            .arg("crs")
            .arg(&archive)
            .arg(&object),
        "C++ bridge archive",
    );

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=ozma_node_bridge");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-arg=-Wl,--no-as-needed");
    println!("cargo:rustc-link-arg={}", libnode.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", libdir.display());
}
