use std::{
    env,
    path::{Path, PathBuf},
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos") {
        return;
    }

    println!("cargo:rerun-if-env-changed=OHOS_SDK_PATH");
    let Some(sdk_path) = env::var_os("OHOS_SDK_PATH").filter(|path| !path.is_empty()) else {
        println!(
            "cargo:warning=Set OHOS_SDK_PATH to the OpenHarmony SDK root to configure SDK linking"
        );
        return;
    };

    let sdk_path = PathBuf::from(sdk_path);
    let native_dir = sdk_path.join("native");
    let native = if native_dir.join("sysroot").is_dir() {
        native_dir
    } else {
        sdk_path
    };
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let lib_subdir = match target_arch.as_str() {
        "arm" => "arm-linux-ohos",
        "aarch64" => "aarch64-linux-ohos",
        "x86_64" => "x86_64-linux-ohos",
        other => {
            println!(
                "cargo:warning=Unsupported OpenHarmony target architecture '{other}'; skipping NDK link-search paths"
            );
            return;
        }
    };

    let sysroot = native.join("sysroot");
    let sysroot_lib = sysroot.join("usr").join("lib");
    let arch_lib = sysroot_lib.join(lib_subdir);
    if !arch_lib.is_dir() {
        println!(
            "cargo:warning=OpenHarmony library directory not found: {}",
            arch_lib.display()
        );
        return;
    }

    configure_clang_path(&native);

    // Apply the SDK sysroot when linking this package's examples and other
    // final artifacts. Downstream applications configure their own linker.
    println!("cargo:rustc-link-arg=--sysroot={}", sysroot.display());
    println!("cargo:rustc-link-search=native={}", arch_lib.display());
    println!("cargo:rustc-link-search=native={}", sysroot_lib.display());
}

fn configure_clang_path(native: &Path) {
    let clang_bin = native.join("llvm").join("bin");
    let clang = clang_bin.join(format!("clang{}", env::consts::EXE_SUFFIX));
    if !clang.is_file() {
        println!(
            "cargo:warning=OpenHarmony clang not found at {}",
            clang.display()
        );
        return;
    }

    // Cargo passes this PATH to rustc, which resolves the configured linker.
    println!("cargo:rerun-if-env-changed=PATH");
    let inherited_path = env::var_os("PATH");
    let paths = std::iter::once(clang_bin).chain(inherited_path.iter().flat_map(env::split_paths));
    match env::join_paths(paths) {
        Ok(path) => println!("cargo:rustc-env=PATH={}", path.to_string_lossy()),
        Err(error) => println!("cargo:warning=Cannot add OpenHarmony clang to PATH: {error}"),
    }
}
