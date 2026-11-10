use std::env;
use std::path::PathBuf;

fn main() {
    // libnode.so ships per ABI in engine/nodejs-mobile/bin/<abi>/.
    let target = env::var("TARGET").expect("TARGET");
    let abi = if target.starts_with("aarch64-linux-android") {
        "arm64-v8a"
    } else if target.starts_with("x86_64-linux-android") {
        "x86_64"
    } else if target.starts_with("armv7-linux-androideabi") {
        "armeabi-v7a"
    } else {
        panic!("unsupported Android ABI for the Node runtime: {target}");
    };

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let libnode_dir = manifest
        .parent()
        .expect("crate is inside the repo")
        .join("engine")
        .join("nodejs-mobile")
        .join("bin")
        .join(abi);

    assert!(
        libnode_dir.is_dir(),
        "missing nodejs-mobile runtime at {} — run engine/fetch-nodejs-mobile.mjs",
        libnode_dir.display()
    );

    println!("cargo:rustc-link-search=native={}", libnode_dir.display());
    println!("cargo:rustc-link-lib=dylib=node");
    println!("cargo:rerun-if-changed={}", libnode_dir.display());
}
