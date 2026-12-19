// The bridge is optional so the default workspace build needs no C++ toolchain.
#[cfg(not(feature = "cxx"))]
fn main() {}

#[cfg(feature = "cxx")]
fn main() {
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=src/context.cpp");
    println!("cargo:rerun-if-changed=src/context_decl.hpp");
    println!("cargo:rerun-if-changed=src/names.cpp");
    println!("cargo:rerun-if-changed=src/names_decl.hpp");
    cxx_build::bridge("src/lib.rs")
        .file("src/context.cpp")
        .file("src/names.cpp")
        .std("c++17")
        .compile("callback_cxx");
}
