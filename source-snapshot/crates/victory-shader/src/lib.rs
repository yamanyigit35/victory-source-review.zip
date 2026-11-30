//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}


// Agility SDK exports for this crate's GPU test executable.
#[cfg(all(test, agility_runtime))]
const fn parse_agility_sdk_version(version: &str) -> u32 {
    let bytes = version.as_bytes();
    let mut index = 0;
    let mut result = 0u32;

    while index < bytes.len() {
        let digit = bytes[index];

        if digit < b'0' || digit > b'9' {
            return 0;
        }

        result = result * 10 + (digit - b'0') as u32;
        index += 1;
    }

    result
}

#[cfg(all(test, agility_runtime))]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static D3D12SDKVersion: u32 =
    parse_agility_sdk_version(env!("VICTORY_AGILITY_SDK_VERSION"));

#[cfg(all(test, agility_runtime))]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static D3D12SDKPath: &[u8; 10] = b"..\\D3D12\\\0";

#[cfg(all(test, agility_runtime, target_env = "msvc"))]
#[used]
#[unsafe(link_section = ".drectve")]
static D3D12_SDK_EXPORTS: [u8; 56] =
    *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA ";