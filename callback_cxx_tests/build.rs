// The bridge is optional so the default workspace build needs no C++ toolchain.
#[cfg(not(feature = "cxx"))]
fn main() {}

#[cfg(feature = "cxx")]
fn main() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=src/callbacks.rs");
    println!("cargo:rerun-if-changed=src/input_span.cpp");
    println!("cargo:rerun-if-changed=src/input_span.hpp");
    println!("cargo:rerun-if-changed=src/required_span.cpp");
    println!("cargo:rerun-if-changed=src/required_span.hpp");
    println!("cargo:rerun-if-changed=src/repeated_probe.cpp");
    println!("cargo:rerun-if-changed=src/repeated_probe.hpp");
    println!("cargo:rerun-if-changed=src/iox2_probe.cpp");
    println!("cargo:rerun-if-changed=src/iox2_observer.cpp");
    println!("cargo:rerun-if-changed=src/iox2_repeated_probe.cpp");
    println!("cargo:rerun-if-changed=src/iox2_probe.hpp");

    let crate_name = std::env::var("CARGO_PKG_NAME").unwrap();
    let bridge_path = "input_span_probe_gen/input_span_probe_cxx_bridge.rs";
    let bridge_include = format!("{crate_name}/{bridge_path}.h");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let include_root = out_dir.join("cxxbridge/include").join(&crate_name);
    let shim_path = include_root.join("input_span_probe_gen/input_span_probe_cxx_bridge.h");
    callback_cxx_codegen::generate_bridge_file(
        "src/callbacks.rs",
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
    ] {
        let shim = include_root.join(relative);
        std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
        std::fs::copy(&shim_path, &shim).unwrap();
    }

    cxx_build::bridge(bridge_path)
        .file("src/input_span.cpp")
        .file("src/required_span.cpp")
        .file("src/repeated_probe.cpp")
        .file("src/iox2_probe.cpp")
        .file("src/iox2_observer.cpp")
        .file("src/iox2_repeated_probe.cpp")
        .std("c++17")
        .compile("callback_cxx_tests");
}
