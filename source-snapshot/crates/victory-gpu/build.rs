//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn main() {
    agility_runtime();
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.join("..");
    let root = crates.join("..");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    files(&source, &mut all);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        // Names and line endings as they are in every checkout.
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let bytes: Vec<u8> = std::fs::read(path).unwrap_or_default().into_iter().filter(|&b| b != 13).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());
}


// Detects the staged Agility SDK and enables it for this crate's test host.
fn agility_runtime() {
    println!("cargo:rustc-check-cfg=cfg(agility_runtime)");

    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows") {
        return;
    }

    let out = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo")
    );

    let Some(profile_dir) = out.ancestors().nth(3) else {
        return;
    };

    let agility_dir = profile_dir.join("D3D12");
    println!("cargo:rerun-if-changed={}", agility_dir.display());

    let runtime = agility_dir.join("D3D12Core.dll");
    let Ok(bytes) = std::fs::read(&runtime) else {
        return;
    };

    let Some(version) = agility_sdk_version(&bytes) else {
        println!("cargo:warning=Could not read Agility SDK version from D3D12Core.dll");
        return;
    };

    println!("cargo:rustc-cfg=agility_runtime");
    println!("cargo:rustc-env=VICTORY_AGILITY_SDK_VERSION={version}");
    println!("cargo:warning=Agility SDK 1.{version} enabled for GPU tests");
}

// Same VS_FIXEDFILEINFO version detection used by apps/victory/src/main.rs.
fn agility_sdk_version(dll: &[u8]) -> Option<u32> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let at = dll.windows(4).position(|w| w == signature)?;

    let most = u32::from_le_bytes(
        dll.get(at + 8..at + 12)?.try_into().ok()?
    );

    let (major, minor) = (most >> 16, most & 0xffff);

    (major == 1 && minor >= 600).then_some(minor)
}