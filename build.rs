fn main() {
    println!("cargo:rerun-if-changed=native");

    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .opt_level(3)
        .file("native/bpp9000.cpp")
        .file("native/avx2.cpp")
        .file("native/avx512.cpp")
        .file("native/abi.cpp")
        .compile("glyph_pool_native");

    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("linux") || target.contains("freebsd") {
        // Keep release binaries portable across older distros (HiveOS) by
        // statically linking the C++ runtime; glibc remains the ABI floor.
        println!("cargo:rustc-link-lib=stdc++");
        println!("cargo:rustc-link-arg=-static-libstdc++");
        println!("cargo:rustc-link-arg=-static-libgcc");
    } else if target.contains("apple") {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else if target.contains("windows") {
        // Keep the Windows zip self-contained; do not require a MinGW DLL on
        // the miner's PATH.
        println!("cargo:rustc-link-arg=-static-libgcc");
        println!("cargo:rustc-link-arg=-static-libstdc++");
    }
}
