use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_cmake() -> PathBuf {
    if let Ok(output) = Command::new("where.exe").arg("cmake.exe").output() {
        if output.status.success() {
            if let Some(line) = String::from_utf8_lossy(&output.stdout).lines().next() {
                let p = PathBuf::from(line.trim());
                if p.exists() {
                    return p;
                }
            }
        }
    }
    let candidates = [
        r"C:\Program Files\Microsoft Visual Studio\18\Community\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe",
        r"C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe",
        r"C:\Program Files (x86)\Microsoft Visual Studio\2019\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe",
        r"C:\Program Files\CMake\bin\cmake.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cmake")
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let opus_src = manifest_dir.join("..").join("third_party").join("opus-1.5.2");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let build_dir = out_dir.join("opus-build");
    let install_dir = out_dir.join("opus-install");

    println!("cargo:rerun-if-changed=build.rs");
    if !opus_src.exists() {
        panic!(
            "Missing verified libopus source at {}. Run third-party fetch first.",
            opus_src.display()
        );
    }

    let cmake = find_cmake();
    // Always build libopus optimized for real-time 10 ms audio
    let cmake_build_type = "Release";

    let status = Command::new(&cmake)
        .args([
            "-S",
            opus_src.to_str().unwrap(),
            "-B",
            build_dir.to_str().unwrap(),
            "-DCMAKE_BUILD_TYPE=Release",
            "-DBUILD_SHARED_LIBS=OFF",
            "-DOPUS_BUILD_TESTING=OFF",
            "-DOPUS_BUILD_PROGRAMS=OFF",
            "-DOPUS_BUILD_SHARED_LIBRARY=OFF",
            "-DOPUS_INSTALL_PKG_CONFIG_MODULE=OFF",
            "-DOPUS_INSTALL_CMAKE_CONFIG_MODULE=OFF",
            "-DCMAKE_POSITION_INDEPENDENT_CODE=ON",
            &format!("-DCMAKE_INSTALL_PREFIX={}", install_dir.to_str().unwrap()),
        ])
        .status()
        .expect("failed to execute cmake configure for libopus");
    assert!(status.success(), "cmake configure for libopus failed");

    let status = Command::new(&cmake)
        .args([
            "--build",
            build_dir.to_str().unwrap(),
            "--config",
            cmake_build_type,
            "--target",
            "install",
            "--parallel",
        ])
        .status()
        .expect("failed to execute cmake build for libopus");
    assert!(status.success(), "cmake build for libopus failed");

    let lib_dir = install_dir.join("lib");
    let lib_dir_fallback = install_dir.join("lib64");
    if lib_dir.exists() {
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
    } else if lib_dir_fallback.exists() {
        println!(
            "cargo:rustc-link-search=native={}",
            lib_dir_fallback.display()
        );
    } else {
        // Fallback: search build output directory directly
        let cfg_dir = build_dir.join(cmake_build_type);
        if Path::new(&cfg_dir).exists() {
            println!("cargo:rustc-link-search=native={}", cfg_dir.display());
        } else {
            println!("cargo:rustc-link-search=native={}", build_dir.display());
        }
    }
    println!("cargo:rustc-link-lib=static=opus");
}
