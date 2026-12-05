// The bridge is optional so the default workspace build needs no C++ toolchain.
#[cfg(not(feature = "cxx"))]
fn main() {}

#[cfg(feature = "cxx")]
fn main() {
    println!("cargo:rerun-if-changed=src/callbacks.rs");
    println!("cargo:rerun-if-changed=src/input_span.cpp");
    println!("cargo:rerun-if-changed=src/input_span.hpp");

    callback_cxx_codegen::generate_bridge_file(
        "src/callbacks.rs",
        "input_span_probe_gen/input_span_probe_cxx_bridge.rs",
    )
    .unwrap();

    cxx_build::bridge("input_span_probe_gen/input_span_probe_cxx_bridge.rs")
        .file("src/input_span.cpp")
        .std("c++17")
        .compile("callback_cxx_tests");
}
