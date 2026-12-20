// The bridge is optional so the default workspace build needs no C++ toolchain.
#[cfg(not(feature = "cxx"))]
fn main() {}

#[cfg(feature = "cxx")]
fn main() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=callbacks.rs");
    println!("cargo:rerun-if-changed=input_span_test.cpp");
    println!("cargo:rerun-if-changed=input_span_test.hpp");
    println!("cargo:rerun-if-changed=required_span_test.cpp");
    println!("cargo:rerun-if-changed=required_span_test.hpp");
    println!("cargo:rerun-if-changed=repeated_probe_test.cpp");
    println!("cargo:rerun-if-changed=repeated_probe_test.hpp");
    println!("cargo:rerun-if-changed=iox2_probe_test.cpp");
    println!("cargo:rerun-if-changed=iox2_observer_test.cpp");
    println!("cargo:rerun-if-changed=iox2_repeated_probe_test.cpp");
    println!("cargo:rerun-if-changed=iox2_required_probe_test.cpp");
    println!("cargo:rerun-if-changed=iox2_span_probe_test.cpp");
    println!("cargo:rerun-if-changed=iox2_probe_test.hpp");

    let crate_name = std::env::var("CARGO_PKG_NAME").unwrap();
    let bridge_path = "input_span_probe_gen/input_span_probe_cxx_bridge.rs";
    let bridge_include = format!("{crate_name}/{bridge_path}.h");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let include_root = out_dir.join("cxxbridge/include").join(&crate_name);
    let shim_path = include_root.join("input_span_probe_gen/input_span_probe_cxx_bridge.h");
    callback_cxx_codegen::generate_bridge_file(
        "callbacks.rs",
        bridge_path,
        &shim_path,
        &bridge_include,
    )
    .unwrap();
    for relative in [
        "required_span_probe_gen/required_span_probe_cxx_bridge.h",
        "repeated_probe_gen/repeated_probe_cxx_bridge.h",
        "iox2_probe_gen/iox2_probe_cxx_bridge.h",
        "iox2_observer_gen/iox2_observer_cxx_bridge.h",
        "iox2_repeated_probe_gen/iox2_repeated_probe_cxx_bridge.h",
        "iox2_required_probe_gen/iox2_required_probe_cxx_bridge.h",
        "iox2_span_probe_gen/iox2_span_probe_cxx_bridge.h",
    ] {
        let shim = include_root.join(relative);
        std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
        std::fs::copy(&shim_path, &shim).unwrap();
    }

    cxx_build::bridge(bridge_path)
        .file("input_span_test.cpp")
        .file("required_span_test.cpp")
        .file("repeated_probe_test.cpp")
        .file("iox2_probe_test.cpp")
        .file("iox2_observer_test.cpp")
        .file("iox2_repeated_probe_test.cpp")
        .file("iox2_required_probe_test.cpp")
        .file("iox2_span_probe_test.cpp")
        .std("c++17")
        .include("../..")
        .compile("callback_cxx_tests");
}
