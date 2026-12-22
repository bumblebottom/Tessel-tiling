fn main() {
    println!("cargo:rustc-link-search=framework=/System/Library/PrivateFrameworks");
    println!("cargo:rerun-if-changed=src/shim.m");
    cc::Build::new()
        .file("src/shim.m")
        .flag("-fobjc-arc")
        .flag("-fmodules")
        .compile("tesselshim");
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=Carbon");
    println!("cargo:rustc-link-lib=framework=Security");
}
