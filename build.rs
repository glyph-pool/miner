use std::path::{Path, PathBuf};
use std::process::Command;

fn cxx_for_target(target: &str) -> String {
    let key = format!("CXX_{}", target.replace('-', "_"));
    std::env::var(&key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("CXX")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "c++".to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=native");
    // The release workflow sets GLYPH_POOL_VERSION from the release tag. Bake
    // it into the crate so `--version` (clap's CARGO_PKG_VERSION) reports the
    // released version without editing Cargo.toml or committing a version bump.
    println!("cargo:rerun-if-env-changed=GLYPH_POOL_VERSION");
    if let Ok(version) = std::env::var("GLYPH_POOL_VERSION") {
        let version = version.trim();
        if !version.is_empty() {
            println!("cargo:rustc-env=GLYPH_POOL_VERSION={version}");
            println!("cargo:rustc-env=CARGO_PKG_VERSION={version}");
        }
    }
    println!("cargo:rerun-if-env-changed=GLYPH_CUDA_NVCC");
    println!("cargo:rerun-if-env-changed=GLYPH_CUDA_CCBIN");
    println!("cargo:rerun-if-env-changed=GLYPH_CUDA_ARCHS");
    println!("cargo:rerun-if-env-changed=CUDA_PATH");
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    println!("cargo:rerun-if-env-changed=CXX");

    cc::Build::new()
        .cpp(true)
        // Do not emit cc's default dynamic C++ stdlib directive. The link
        // section below selects the static libstdc++ archive explicitly (and
        // libc++ on Apple), so a Windows cross-build cannot keep an implicit
        // libstdc++-6.dll import.
        .cpp_link_stdlib(None)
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
        let cxx = cxx_for_target(&target);
        let archive = Command::new(&cxx)
            .arg("-print-file-name=libstdc++.a")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|path| path.ends_with("libstdc++.a"));
        if let Some(archive) = archive {
            if let Some(dir) = Path::new(&archive).parent() {
                println!("cargo:rustc-link-search=native={}", dir.display());
            }
            println!("cargo:rustc-link-lib=static=stdc++");
            println!("cargo:rustc-link-arg=-static-libgcc");
        } else {
            println!("cargo:rustc-link-lib=dylib=stdc++");
            println!("cargo:rustc-link-arg=-static-libstdc++");
            println!("cargo:rustc-link-arg=-static-libgcc");
        }
    } else if target.contains("apple") {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else if target.contains("windows") {
        // Keep the Windows executable self-contained; do not require a MinGW
        // DLL on the miner's PATH. Link the static libstdc++ archive directly
        // because an explicit -lstdc++ from the C++ objects keeps the DLL
        // import even with -static-libstdc++.
        let cxx = cxx_for_target(&target);
        let archive = Command::new(&cxx)
            .arg("-print-file-name=libstdc++.a")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|path| path.ends_with("libstdc++.a") && Path::new(path).exists());
        if let Some(archive) = archive {
            if let Some(dir) = Path::new(&archive).parent() {
                println!("cargo:rustc-link-search=native={}", dir.display());
            }
            println!("cargo:rustc-link-lib=static=stdc++");
            println!("cargo:rustc-link-arg=-static-libstdc++");
        } else {
            println!("cargo:rustc-link-lib=dylib=stdc++");
            println!("cargo:rustc-link-arg=-static-libstdc++");
        }
        println!("cargo:rustc-link-arg=-static-libgcc");
    }

    if std::env::var_os("CARGO_FEATURE_CUDA").is_some() {
        build_cuda(&target);
    }
}

/// Compile the device-only kernel to PTX and embed it. Nothing links against
/// libcuda/libcudart: the binary resolves the driver API at runtime, so the
/// same artifact starts on hosts without any NVIDIA software.
fn build_cuda(target: &str) {
    println!("cargo:rerun-if-changed=native/gpu/params.h");
    println!("cargo:rerun-if-changed=native/gpu/walk.cu");

    let nvcc = find_nvcc().unwrap_or_else(|| {
        panic!(
            "the `cuda` feature needs nvcc: set GLYPH_CUDA_NVCC to its path, or CUDA_PATH/CUDA_HOME, \
             or put nvcc on PATH. CPU-only builds do not enable this feature."
        )
    });
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let archs = std::env::var("GLYPH_CUDA_ARCHS")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "52,86".to_string());

    // nvcc probes a host compiler even for -ptx. Use an explicit override, or
    // the build host's CXX, but never the *target* CXX when cross-compiling
    // (for example a MinGW C++ used to link a Windows executable).
    let cross_compiling = std::env::var("HOST").ok() != std::env::var("TARGET").ok();
    let ccbin = std::env::var("GLYPH_CUDA_CCBIN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            (!cross_compiling).then(|| {
                std::env::var("CXX")
                    .ok()
                    .filter(|value| !value.trim().is_empty() && Path::new(value).exists())
            })?
        });

    let mut entries = Vec::new();
    for arch in archs.split(',') {
        let arch = arch.trim();
        if arch.is_empty() {
            continue;
        }
        let number: u32 = arch
            .parse()
            .unwrap_or_else(|_| panic!("GLYPH_CUDA_ARCHS entry '{arch}' is not a number"));
        let ptx_path = out_dir.join(format!("walk_compute_{number}.ptx"));
        let mut command = Command::new(&nvcc);
        command.args([
            "-ptx",
            "-O3",
            "-Xptxas",
            "-O3",
            "-arch",
            &format!("compute_{number}"),
            "-o",
        ]);
        command.arg(&ptx_path);
        command.arg("native/gpu/walk.cu");
        if let Some(ccbin) = &ccbin {
            command.arg(format!("-ccbin={ccbin}"));
        }
        let output = command
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", nvcc.display()));
        if !output.status.success() {
            panic!(
                "nvcc failed for compute_{number}:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        entries.push((number, ptx_path));
    }
    assert!(
        !entries.is_empty(),
        "GLYPH_CUDA_ARCHS produced no PTX variants"
    );

    let mut generated = String::from(
        "// Generated by build.rs: embedded PTX for the driver-API kernel.\n\
         pub const PTX_VARIANTS: &[(u32, &[u8])] = &[\n",
    );
    for (number, path) in &entries {
        generated.push_str(&format!(
            "    ({number}, include_bytes!({:?})),\n",
            path.to_string_lossy()
        ));
    }
    generated.push_str("];\n");
    std::fs::write(out_dir.join("gpu_ptx.rs"), generated).expect("write generated ptx module");

    if target.contains("linux") || target.contains("android") {
        // dlopen/dlsym; glibc merged libdl but older hosts still need it.
        println!("cargo:rustc-link-lib=dylib=dl");
    }
}

fn find_nvcc() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("GLYPH_CUDA_NVCC") {
        let path = PathBuf::from(explicit);
        if path.exists() {
            return Some(path);
        }
    }
    for key in ["CUDA_PATH", "CUDA_HOME"] {
        if let Some(home) = std::env::var_os(key) {
            let candidate = PathBuf::from(home).join("bin/nvcc");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = Path::new(dir).join("nvcc");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    for candidate in [
        "/usr/local/cuda/bin/nvcc",
        "/usr/local/cuda-12.4/bin/nvcc",
        "/usr/local/cuda-12.3/bin/nvcc",
        "/usr/local/cuda-12.2/bin/nvcc",
        "/usr/local/cuda-12.1/bin/nvcc",
        "/usr/local/cuda-12.0/bin/nvcc",
        "/usr/local/cuda-11.8/bin/nvcc",
    ] {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return Some(path);
        }
    }
    None
}
