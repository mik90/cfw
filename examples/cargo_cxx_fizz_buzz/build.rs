// The bridge is optional so the default workspace build needs no C++ toolchain.
#[cfg(not(feature = "cxx"))]
fn main() {}

#[cfg(feature = "cxx")]
fn main() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=src/callbacks.rs");
    println!("cargo:rerun-if-changed=src/fizz_buzz.cpp");
    println!("cargo:rerun-if-changed=src/fizz_buzz.hpp");

    let crate_name = std::env::var("CARGO_PKG_NAME").unwrap();
    let bridge_path = "gen/bridge.rs";
    let bridge_include = format!("{crate_name}/{bridge_path}.h");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let shim_path = out_dir
        .join("cxxbridge/include")
        .join(&crate_name)
        .join("gen/bridge.h");
    callback_cxx_codegen::generate_bridge_file(
        "src/callbacks.rs",
        bridge_path,
        shim_path,
        &bridge_include,
    )
    .unwrap();

    cxx_build::bridge(bridge_path)
        .file("src/fizz_buzz.cpp")
        .std("c++17")
        .compile("cxx_fizz_buzz");
}
