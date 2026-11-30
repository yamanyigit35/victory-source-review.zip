//! AMD FidelityFX SDK 4.1.2 upscaler API loader and context lifetime.
//! The effect DLL is loaded before the API loader. Contexts use the shared
//! host D3D12 device; their chained create descriptors stay alive until destroy.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

use super::{Library, Upscale, plan, COLOUR, DEPTH, MOTION, OUTPUT};
use super::fsr::Resource;

const LOADER: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER: &str = "amd_fidelityfx_upscaler_dx12.dll";

const OK: u32 = 0;
const ERROR: u32 = 1;
const ERROR_PARAMETER: u32 = 6;

const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const CREATE_UPSCALE_VERSION: u64 = 0x0001_000b;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const UPSCALER_VERSION: u32 = (4 << 22) | (1 << 12) | 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

impl Header {
    fn new(kind: u64) -> Self {
        Self { kind, next: std::ptr::null_mut() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dims {
    width: u32,
    height: u32,
}

impl From<[u32; 2]> for Dims {
    fn from([width, height]: [u32; 2]) -> Self {
        Self { width, height }
    }
}

#[repr(C)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: Dims,
    max_upscale: Dims,
    message: usize,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct CreateBackendDX12 {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Float2 {
    x: f32,
    y: f32,
}

impl From<[f32; 2]> for Float2 {
    fn from([x, y]: [f32; 2]) -> Self {
        Self { x, y }
    }
}

/// The SDK's `ffxDispatchDescUpscale` ABI (ffx_upscale.h).
#[repr(C)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    resources: [Resource; 7],
    jitter: Float2,
    motion_scale: Float2,
    render_size: Dims,
    upscale_size: Dims,
    enable_sharpening: u8,
    sharpness: f32,
    frame_time_delta: f32,
    pre_exposure: f32,
    reset: u8,
    camera_near: f32,
    camera_far: f32,
    camera_fov_angle_vertical: f32,
    view_space_to_meters_factor: f32,
    flags: u32,
}

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32;

struct Ffx {
    create: Create,
    destroy: Destroy,
    configure: Configure,
    query: Query,
    dispatch: Dispatch,
    _loader: Library,
    _upscaler: Library,
}

static FFX: OnceLock<Ffx> = OnceLock::new();

/// AMD documents that pointers in the create descriptor chain must remain
/// valid until ffxDestroyContext. The boxes keep each descriptor at a stable
/// address; the device clone keeps the backend's ID3D12Device alive as well.
struct ContextLifetime {
    _create: Box<CreateUpscale>,
    _version: Box<Version>,
    _backend: Box<CreateBackendDX12>,
    _device: ID3D12Device,
}

// SAFETY: D3D12 devices are free-threaded. The self-referential descriptor
// pointers target the stable allocations owned by the boxes above; the boxes
// are moved only as owning handles and the pointees are not moved.
unsafe impl Send for ContextLifetime {}

static CONTEXTS: OnceLock<Mutex<HashMap<usize, ContextLifetime>>> = OnceLock::new();

fn contexts() -> &'static Mutex<HashMap<usize, ContextLifetime>> {
    CONTEXTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn init(dir: &Path) -> bool {
    if FFX.get().is_some() {
        return true;
    }

    match load(dir) {
        Ok(ffx) => {
            let _ = FFX.set(ffx);
            tracing::info!(
                folder = %dir.display(),
                version = "4.1.2",
                "FSR4: AMD FidelityFX API exports and upscaler DLLs loaded; signatures valid"
            );
            true
        }
        Err(why) => {
            tracing::warn!(folder = %dir.display(), "FSR4: {why}; FSR4 stays off");
            false
        }
    }
}

fn load(dir: &Path) -> Result<Ffx, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };

    let open = |name: &str| -> Result<Library, String> {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(format!("{} is missing", path.display()));
        }
        super::verify_signature(&path)?;
        let file = super::wide(&path);
        // SAFETY: a NUL-terminated full path; search is restricted to this
        // DLL's directory and System32.
        let module = unsafe {
            LoadLibraryExW(
                file.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
        }
        Ok(Library(module))
    };

    // Load the effect first so the API loader discovers the intended provider.
    let upscaler = open(UPSCALER)?;
    let loader = open(LOADER)?;
    let module = loader.0;
    let find = |name: &CStr| -> Result<*const c_void, String> {
        // SAFETY: a loaded module and a NUL-terminated export name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|function| function as *const c_void)
            .ok_or_else(|| format!("{LOADER} has no {}", name.to_string_lossy()))
    };

    // SAFETY: export signatures are declared by AMD's ffx_api.h.
    let create = unsafe { std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?) };
    let destroy = unsafe { std::mem::transmute::<*const c_void, Destroy>(find(c"ffxDestroyContext")?) };
    let configure = unsafe { std::mem::transmute::<*const c_void, Configure>(find(c"ffxConfigure")?) };
    let query = unsafe { std::mem::transmute::<*const c_void, Query>(find(c"ffxQuery")?) };
    let dispatch = unsafe { std::mem::transmute::<*const c_void, Dispatch>(find(c"ffxDispatch")?) };

    Ok(Ffx { create, destroy, configure, query, dispatch, _loader: loader, _upscaler: upscaler })
}

pub fn serving() -> bool {
    FFX.get().is_some()
}

pub fn has_context(handle: usize) -> bool {
    contexts().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&handle)
}

/// Creates an FSR4 PC/DX12 context using the same device as translated host
/// command lists. The three chained descriptors and device remain alive until
/// destroy_context succeeds.
pub fn create_context(
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
) -> Result<usize, u32> {
    let ffx = FFX.get().ok_or(ERROR)?;
    if max_render.contains(&0) || max_output.contains(&0) {
        return Err(ERROR_PARAMETER);
    }
    let host = crate::host::host().ok_or(ERROR)?;
    let device = host.device.clone();

    let mut backend = Box::new(CreateBackendDX12 {
        header: Header::new(CREATE_BACKEND_DX12),
        device: device.as_raw(),
    });
    let mut version = Box::new(Version {
        header: Header::new(CREATE_UPSCALE_VERSION),
        version: UPSCALER_VERSION,
    });
    version.header.next = &mut backend.header;
    let mut create = Box::new(CreateUpscale {
        header: Header::new(CREATE_UPSCALE),
        flags,
        max_render: max_render.into(),
        max_upscale: max_output.into(),
        message,
    });
    create.header.next = &mut version.header;

    let mut context = std::ptr::null_mut();
    // SAFETY: descriptor links point to stable boxes; the backend device is
    // also retained in ContextLifetime before any later destroy can occur.
    tracing::info!(
        flags,
        max_render = ?max_render,
        max_output = ?max_output,
        "FSR4: calling AMD PC/DX12 ffxCreateContext"
    );
    let code = unsafe { (ffx.create)(&mut context, &mut create.header, std::ptr::null()) };
    if code != OK || context.is_null() {
        tracing::error!(code, max_render = ?max_render, max_output = ?max_output, "FSR4: ffxCreateContext failed");
        return Err(if code == OK { ERROR } else { code });
    }

    let handle = context as usize;
    let lifetime = ContextLifetime {
        _create: create,
        _version: version,
        _backend: backend,
        _device: device,
    };
    let mut registered = contexts().lock().unwrap_or_else(|e| e.into_inner());
    if registered.contains_key(&handle) {
        drop(registered);
        tracing::error!(context = format_args!("{handle:#x}"), "FSR4: duplicate context handle returned by provider");
        let mut duplicate = context;
        // SAFETY: the provider returned this context from the create call.
        let _ = unsafe { (ffx.destroy)(&mut duplicate, std::ptr::null()) };
        return Err(ERROR);
    }
    registered.insert(handle, lifetime);
    drop(registered);

    tracing::info!(
        context = format_args!("{handle:#x}"),
        max_render = ?max_render,
        max_output = ?max_output,
        version = "4.1.2",
        "FSR4: PC/DX12 context created"
    );
    Ok(handle)
}

/// Destroys only a context registered by this PC FSR4 provider. Its descriptor
/// chain is released only after AMD confirms successful destruction.
pub unsafe fn destroy_context(context: *mut *mut c_void) -> u32 {
    let Some(ffx) = FFX.get() else { return ERROR };
    if context.is_null() || unsafe { (*context).is_null() } {
        return ERROR_PARAMETER;
    }
    let handle = unsafe { *context as usize };
    if !has_context(handle) {
        return ERROR_PARAMETER;
    }
    // Complete queued work before the provider releases context-owned GPU
    // resources. The registered descriptor chain remains alive during destroy.
    crate::external::finish_submitted();
    // SAFETY: caller supplies the live context pointer registered above.
    let code = unsafe { (ffx.destroy)(context, std::ptr::null()) };
    if code == OK {
        contexts().lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    }
    code
}

const QUERY_GET_VERSIONS: u64 = 4;

/// The SDK's `ffxQueryDescGetVersions` layout. `version_names` is an opaque
/// pointer here because this bridge only needs to replace the DX12 device.
#[repr(C)]
struct QueryGetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    output_count: *mut u64,
    version_ids: *mut u64,
    version_names: *mut c_void,
}

/// Forwards a configure call to the PC SDK. The HLE only invokes this for the
/// dedicated FSR4 path, never for an Xbox-owned context.
pub unsafe fn configure(context: *mut *mut c_void, desc: *const c_void) -> u32 {
    let Some(ffx) = FFX.get() else { return ERROR };
    if desc.is_null() {
        return ERROR_PARAMETER;
    }
    // SAFETY: this is the caller's SDK configure descriptor.
    unsafe { (ffx.configure)(context, desc.cast()) }
}

/// Forwards a query to the PC SDK. GetVersions must receive our host D3D12
/// device, not the title's Xbox device pointer.
pub unsafe fn query(context: *mut *mut c_void, desc: *mut c_void) -> u32 {
    let Some(ffx) = FFX.get() else { return ERROR };
    if desc.is_null() {
        return ERROR_PARAMETER;
    }

    let header = desc.cast::<Header>();
    // SAFETY: the descriptor starts with the common FFX API header.
    if unsafe { (*header).kind } == QUERY_GET_VERSIONS {
        let versions = desc.cast::<QueryGetVersions>();
        // SAFETY: kind identifies this exact descriptor layout.
        if unsafe { (*versions).create_desc_type } == CREATE_UPSCALE {
            let Some(host) = crate::host::host() else { return ERROR };
            // SAFETY: the query descriptor is writable and remains live for
            // the duration of the SDK call. Restore the caller's value after.
            let previous = unsafe { (*versions).device };
            unsafe { (*versions).device = host.device.as_raw() };
            let code = unsafe { (ffx.query)(context, header) };
            unsafe { (*versions).device = previous };
            return code;
        }
    }

    // SAFETY: the descriptor starts with the common FFX API header.
    unsafe { (ffx.query)(context, header) }
}

/// Records an FSR4 upscale at the title's dispatch point, using Victory's
/// translated host command list and host copies of the title's resources.
pub fn dispatch(up: &Upscale) -> u32 {
    let Some(ffx) = FFX.get() else { return ERROR };
    if !has_context(up.context) {
        return ERROR_PARAMETER;
    }
    if up.list.is_null()
        || [COLOUR, DEPTH, MOTION, OUTPUT].iter().any(|&i| up.resources[i].0.is_null())
        || up.camera.render.contains(&0)
        || up.camera.output.contains(&0)
    {
        return ERROR_PARAMETER;
    }

    let dispatch_fn = ffx.dispatch;
    let up = *up;
    // A normal list executes this callback synchronously. With VICTORY_THIN,
    // it is queued in order and the SDK call completes during translation.
    let callback_code = Arc::new(AtomicU32::new(u32::MAX));
    let callback_result = Arc::clone(&callback_code);
    // Store raw object addresses as integers before entering the Send callback.
    // The title resources remain alive until this list's recorded work runs.
    let resources_sendable = up.resources.map(|(object, state)| (object as usize, state));
    let recorded = crate::list::external(
        up.list.cast_mut(),
        Box::new(move |host| {
            let mut resources = [Resource::NONE; 7];
            for (index, &(object_address, state)) in resources_sendable.iter().enumerate() {
                let object = object_address as *const crate::object::Object;
                if object.is_null() {
                    if [COLOUR, DEPTH, MOTION, OUTPUT].contains(&index) {
                        callback_result.store(ERROR_PARAMETER, Ordering::Release);
                        return true;
                    }
                    continue;
                }
                if !crate::resource::is_resource(object) {
                    tracing::error!(index, "FSR4: dispatch resource is not a translated title resource");
                    callback_result.store(ERROR_PARAMETER, Ordering::Release);
                    return true;
                }

                let resource = object.cast_mut();
                let output = index == OUTPUT;
                if !output && crate::external::prepare_input(host, resource).is_none() {
                    tracing::error!(index, "FSR4: could not prepare an input resource");
                    callback_result.store(ERROR_PARAMETER, Ordering::Release);
                    return true;
                }
                let wanted = if output { plan::output_state(state) } else { plan::input_state(state) };
                let Some((texture, actual)) = crate::external::host_texture(host, resource, wanted) else {
                    tracing::error!(index, "FSR4: dispatch resource has no host D3D12 texture");
                    callback_result.store(ERROR_PARAMETER, Ordering::Release);
                    return true;
                };
                if actual != wanted {
                    tracing::error!(index, wanted, actual, "FSR4: resource cannot enter the required D3D12 state");
                    callback_result.store(ERROR_PARAMETER, Ordering::Release);
                    return true;
                }
                resources[index] = Resource::texture(&texture, actual);
            }

            let desc = DispatchUpscale {
                header: Header::new(DISPATCH_UPSCALE),
                command_list: host.list.as_raw(),
                resources,
                jitter: up.camera.jitter.into(),
                motion_scale: up.camera.motion_scale.into(),
                render_size: up.camera.render.into(),
                upscale_size: up.camera.output.into(),
                enable_sharpening: u8::from(up.enable_sharpening),
                sharpness: up.sharpness,
                frame_time_delta: up.frame_ms,
                pre_exposure: up.pre_exposure,
                reset: u8::from(up.camera.reset),
                camera_near: up.camera.near,
                camera_far: up.camera.far,
                camera_fov_angle_vertical: up.camera.fov_y,
                view_space_to_meters_factor: up.view_space_to_meters_factor,
                flags: up.dispatch_flags,
            };
            let mut context = up.context as *mut c_void;
            // SAFETY: the descriptor matches the SDK ABI, its resources and
            // command list remain live for this call, and the context belongs
            // to the loaded PC FSR4 provider.
            let code = unsafe { (dispatch_fn)(&mut context, &desc.header) };
            if code == OK {
                crate::external::output_written(
                    (resources_sendable[OUTPUT].0 as *const crate::object::Object).cast_mut(),
                );
                tracing::debug!(render = ?up.camera.render, output = ?up.camera.output, "FSR4: upscale dispatch recorded");
            } else {
                tracing::error!(code, "FSR4: ffxDispatch failed");
            }
            callback_result.store(code, Ordering::Release);
            // Replay the title's bindings even on provider failure: resource
            // transitions or upload work may already have been recorded.
            true
        }),
    );
    if !recorded {
        return ERROR;
    }
    let code = callback_code.load(Ordering::Acquire);
    if code == u32::MAX { OK } else { code }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_descriptors_match_sdk_abi() {
        assert_eq!(std::mem::size_of::<Header>(), 16);
        assert_eq!(std::mem::size_of::<Dims>(), 8);
        assert_eq!(std::mem::size_of::<QueryGetVersions>(), 56);
        assert_eq!(std::mem::size_of::<CreateUpscale>(), 0x30);
        assert_eq!(std::mem::size_of::<Version>(), 24);
        assert_eq!(std::mem::size_of::<CreateBackendDX12>(), 24);
        assert_eq!(CREATE_BACKEND_DX12, 0x0000_0002);
        assert_eq!(CREATE_UPSCALE, 0x0001_0000);
        assert_eq!(CREATE_UPSCALE_VERSION, 0x0001_000b);
        assert_eq!(UPSCALER_VERSION, 0x0100_1002);
    }

    #[test]
    fn dispatch_descriptor_matches_sdk_abi() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<Resource>(), 48);
        assert_eq!(size_of::<Float2>(), 8);
        assert_eq!(size_of::<DispatchUpscale>(), 0x1b0);
        assert_eq!(offset_of!(DispatchUpscale, command_list), 0x10);
        assert_eq!(offset_of!(DispatchUpscale, resources), 0x18);
        assert_eq!(offset_of!(DispatchUpscale, jitter), 0x168);
        assert_eq!(offset_of!(DispatchUpscale, enable_sharpening), 0x188);
        assert_eq!(offset_of!(DispatchUpscale, sharpness), 0x18c);
        assert_eq!(offset_of!(DispatchUpscale, frame_time_delta), 0x190);
        assert_eq!(offset_of!(DispatchUpscale, reset), 0x198);
        assert_eq!(offset_of!(DispatchUpscale, camera_near), 0x19c);
        assert_eq!(offset_of!(DispatchUpscale, flags), 0x1ac);
        assert_eq!(DISPATCH_UPSCALE, 0x0001_0001);
    }
}
