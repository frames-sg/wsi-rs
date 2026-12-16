#![deny(unsafe_op_in_unsafe_fn)]

pub mod install;

mod handle;
mod pixels;
mod region;
mod vmu;

use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::Arc;

use handle::{empty_names, primary_series, OpenSlideHandle};
use wsi_rs::{LevelIdx, RegionRequest, SceneId, SeriesId, TileCache};

const VERSION: &str = concat!("OpenSlide 4.0.1+wsi-rs-", env!("CARGO_PKG_VERSION"), "\0");

#[repr(C)]
pub struct openslide_t {
    _private: [u8; 0],
}

#[repr(C)]
pub struct openslide_cache_t {
    _private: [u8; 0],
}

struct ShimCache {
    owner: Arc<TileCache>,
}

type FfiResult<T> = Result<T, FfiPanic>;

struct FfiPanic;

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// # Safety
/// A non-null `osr` must be a live handle returned by this shim and must not
/// be closed or mutably aliased for the lifetime of the returned reference.
unsafe fn handle_ref<'a>(osr: *mut openslide_t) -> Option<&'a OpenSlideHandle> {
    if osr.is_null() {
        return None;
    }
    // SAFETY: Non-null handles returned by `openslide_open` are Box allocations
    // of OpenSlideHandle cast to the opaque C handle type.
    Some(unsafe { &*(osr.cast::<OpenSlideHandle>()) })
}

/// Runs `f` on the handle behind `osr` inside the panic boundary. `None`
/// means the handle was null or `f` panicked; each entry point maps that to
/// its own error value.
///
/// # Safety
/// A non-null `osr` must be a live handle returned by this shim that is not
/// closed during the call.
unsafe fn with_handle<T>(
    osr: *mut openslide_t,
    f: impl FnOnce(&OpenSlideHandle) -> T,
) -> Option<T> {
    guard(None, || {
        // SAFETY: The caller passes null or a live handle, and `handle_ref`
        // rejects null before borrowing.
        unsafe { handle_ref(osr) }.map(f)
    })
}

/// # Safety
/// A non-null `osr` must be a live handle returned by this shim whose Box
/// ownership has not already been recovered.
unsafe fn take_handle(osr: *mut openslide_t) -> Option<Box<OpenSlideHandle>> {
    if osr.is_null() {
        return None;
    }
    // SAFETY: `openslide_close` is the single owner that reconstructs the Box
    // from the raw handle returned by `openslide_open`.
    Some(unsafe { Box::from_raw(osr.cast::<OpenSlideHandle>()) })
}

/// # Safety
/// A non-null `cache` must be a live cache returned by this shim whose Box
/// ownership has not already been recovered.
unsafe fn cache_from_raw(cache: *mut openslide_cache_t) -> Option<Box<ShimCache>> {
    if cache.is_null() {
        return None;
    }
    // SAFETY: `openslide_cache_release` is the single owner that reconstructs
    // the Box from the raw cache pointer returned by `openslide_cache_create`.
    Some(unsafe { Box::from_raw(cache.cast::<ShimCache>()) })
}

/// # Safety
/// A non-null `cache` must be a live cache returned by this shim and must not
/// be released or mutably aliased for the returned reference's lifetime.
unsafe fn cache_ref<'a>(cache: *mut openslide_cache_t) -> Option<&'a ShimCache> {
    if cache.is_null() {
        return None;
    }
    // SAFETY: The caller guarantees this is a live cache handle returned by
    // `openslide_cache_create`; null was checked above.
    Some(unsafe { &*cache.cast::<ShimCache>() })
}

/// # Safety
/// A non-null `filename` must point to a readable NUL-terminated C string for
/// the duration of this call.
unsafe fn path_from_c(filename: *const c_char) -> Option<PathBuf> {
    if filename.is_null() {
        return None;
    }
    // SAFETY: OpenSlide callers pass NUL-terminated C path strings; null was
    // checked above before constructing the borrowed CStr.
    let bytes = unsafe { CStr::from_ptr(filename) }.to_bytes();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(bytes).into_owned()))
    }
}

/// The associated-image name a caller passed. A null name is a terminal
/// error on the handle and yields `None`.
///
/// # Safety
/// A non-null `name` must point to a NUL-terminated C string that stays
/// readable for the returned borrow.
unsafe fn associated_name<'a>(handle: &OpenSlideHandle, name: *const c_char) -> Option<&'a CStr> {
    if name.is_null() {
        handle.set_error("associated image name is NULL");
        return None;
    }
    // SAFETY: `name` was checked non-null and must be NUL-terminated by the
    // OpenSlide ABI caller.
    Some(unsafe { CStr::from_ptr(name) })
}

/// Writes a dimension pair through the output pointers that are not null.
///
/// # Safety
/// Each non-null pointer must be writable for one `i64`.
unsafe fn write_dimensions(w: *mut i64, h: *mut i64, width: i64, height: i64) {
    // SAFETY: Output pointers are optional in the OpenSlide ABI; each is
    // checked for null before its write.
    unsafe {
        if !w.is_null() {
            *w = width;
        }
        if !h.is_null() {
            *h = height;
        }
    }
}

fn checked_pixel_len(w: i64, h: i64) -> Option<usize> {
    usize::try_from(w)
        .ok()?
        .checked_mul(usize::try_from(h).ok()?)
}

/// # Safety
/// A non-null `dest` must be writable for `len` consecutive `u32` elements.
unsafe fn clear_u32(dest: *mut u32, len: usize) {
    if !dest.is_null() && len > 0 {
        // SAFETY: Caller supplies a writable `dest` buffer with at least `len`
        // u32 elements by OpenSlide ABI contract; null and zero length are
        // handled above.
        unsafe { ptr::write_bytes(dest, 0, len) };
    }
}

/// # Safety
/// A non-null `dest` must be writable for `len` consecutive bytes.
unsafe fn clear_u8(dest: *mut c_void, len: usize) {
    if !dest.is_null() && len > 0 {
        // SAFETY: Caller supplies a writable `dest` buffer with at least `len`
        // bytes by OpenSlide ABI contract; null and zero length are handled
        // above.
        unsafe { ptr::write_bytes(dest.cast::<u8>(), 0, len) };
    }
}

fn first_series(handle: &OpenSlideHandle) -> Option<&wsi_rs::Series> {
    primary_series(handle.slide()?.dataset())
}

fn best_level_for_downsample(levels: &[f64], downsample: f64) -> Option<usize> {
    let first = *levels.first()?;
    if downsample < first {
        return Some(0);
    }
    for (index, level_downsample) in levels.iter().copied().enumerate().skip(1) {
        if downsample < level_downsample {
            return Some(index - 1);
        }
    }
    Some(levels.len() - 1)
}

#[no_mangle]
/// Detect the vendor for an OpenSlide-compatible filename.
///
/// # Safety
/// `filename` must be null or point to a readable NUL-terminated C string.
pub unsafe extern "C" fn openslide_detect_vendor(filename: *const c_char) -> *const c_char {
    guard(ptr::null(), || {
        // SAFETY: The C ABI accepts null; `path_from_c` validates before
        // borrowing the filename.
        let Some(path) = (unsafe { path_from_c(filename) }) else {
            return ptr::null();
        };
        OpenSlideHandle::detect_vendor(path)
    })
}

#[no_mangle]
/// Open an OpenSlide-compatible image.
///
/// # Safety
/// `filename` must be null or point to a readable NUL-terminated C string.
pub unsafe extern "C" fn openslide_open(filename: *const c_char) -> *mut openslide_t {
    guard(ptr::null_mut(), || {
        // SAFETY: The C ABI accepts null; `path_from_c` validates before
        // borrowing the filename.
        let Some(path) = (unsafe { path_from_c(filename) }) else {
            return ptr::null_mut();
        };
        OpenSlideHandle::open(path)
            .map(Box::into_raw)
            .map(|ptr| ptr.cast::<openslide_t>())
            .unwrap_or(ptr::null_mut())
    })
}

#[no_mangle]
/// Close a handle returned by [`openslide_open`].
///
/// # Safety
/// `osr` must be null or a live handle returned by this library and not
/// previously closed.
pub unsafe extern "C" fn openslide_close(osr: *mut openslide_t) {
    guard((), || {
        // SAFETY: The C ABI permits null, and `take_handle` validates before
        // reconstructing ownership of the handle allocation.
        drop(unsafe { take_handle(osr) });
    });
}

#[no_mangle]
/// Return the terminal error for a slide handle.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library.
pub unsafe extern "C" fn openslide_get_error(osr: *mut openslide_t) -> *const c_char {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, OpenSlideHandle::error_ptr) }.unwrap_or(ptr::null())
}

#[no_mangle]
/// Return the static OpenSlide compatibility version string.
///
/// # Safety
/// The returned pointer is read-only and must not be freed.
pub unsafe extern "C" fn openslide_get_version() -> *const c_char {
    VERSION.as_ptr().cast::<c_char>()
}

#[no_mangle]
/// Return the number of levels in a slide.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library.
pub unsafe extern "C" fn openslide_get_level_count(osr: *mut openslide_t) -> c_int {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, OpenSlideHandle::level_count) }
        .flatten()
        .and_then(|count| i32::try_from(count).ok())
        .unwrap_or(-1)
}

#[no_mangle]
/// Write level-zero dimensions.
///
/// # Safety
/// `osr` must be null or live; non-null output pointers must be writable for
/// one `i64`.
pub unsafe extern "C" fn openslide_get_level0_dimensions(
    osr: *mut openslide_t,
    w: *mut i64,
    h: *mut i64,
) {
    // SAFETY: This forwards the same C ABI pointers to the level-dimensions
    // implementation, which validates null output pointers before writes.
    unsafe { openslide_get_level_dimensions(osr, 0, w, h) };
}

#[no_mangle]
/// Write dimensions for a level.
///
/// # Safety
/// `osr` must be null or live; non-null output pointers must be writable for
/// one `i64`.
pub unsafe extern "C" fn openslide_get_level_dimensions(
    osr: *mut openslide_t,
    level: c_int,
    w: *mut i64,
    h: *mut i64,
) {
    // SAFETY: The caller's output pointers are null or writable.
    unsafe { write_dimensions(w, h, -1, -1) };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    let dimensions = unsafe {
        with_handle(osr, |handle| {
            handle.level_dimensions(usize::try_from(level).ok()?)
        })
    };
    if let Some((width, height)) = dimensions.flatten() {
        let width = i64::try_from(width).unwrap_or(-1);
        let height = i64::try_from(height).unwrap_or(-1);
        // SAFETY: The caller's output pointers are null or writable.
        unsafe { write_dimensions(w, h, width, height) };
    }
}

#[no_mangle]
/// Return the downsample for a level.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library.
pub unsafe extern "C" fn openslide_get_level_downsample(
    osr: *mut openslide_t,
    level: c_int,
) -> f64 {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe {
        with_handle(osr, |handle| {
            handle.level_downsample(usize::try_from(level).ok()?)
        })
    }
    .flatten()
    .unwrap_or(-1.0)
}

#[no_mangle]
/// Select the highest-resolution level whose downsample does not exceed the request.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library.
pub unsafe extern "C" fn openslide_get_best_level_for_downsample(
    osr: *mut openslide_t,
    downsample: f64,
) -> c_int {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe {
        with_handle(osr, |handle| {
            let levels = handle.level_downsamples()?;
            best_level_for_downsample(&levels, downsample)
        })
    }
    .flatten()
    .and_then(|level| i32::try_from(level).ok())
    .unwrap_or(-1)
}

#[no_mangle]
/// Read a region as premultiplied ARGB pixels.
///
/// # Safety
/// `osr` must be null or live. When `w * h` is positive, `dest` must point to
/// a writable buffer containing at least that many `u32` elements.
pub unsafe extern "C" fn openslide_read_region(
    osr: *mut openslide_t,
    dest: *mut u32,
    x: i64,
    y: i64,
    level: c_int,
    w: i64,
    h: i64,
) {
    let len = checked_pixel_len(w, h).unwrap_or(0);
    let mut written = false;
    let read = |handle: &OpenSlideHandle| -> FfiResult<()> {
        if w < 0 || h < 0 {
            handle.set_error(format!(
                "negative region width ({w}) or height ({h}) is not allowed"
            ));
            return Err(FfiPanic);
        }
        if handle.has_error() {
            return Err(FfiPanic);
        }
        if w == 0 || h == 0 {
            return Ok(());
        }
        if dest.is_null() {
            return Ok(());
        }
        let Some(slide) = handle.slide() else {
            return Err(FfiPanic);
        };
        let Some(series) = first_series(handle) else {
            handle.set_error("slide has no readable series");
            return Err(FfiPanic);
        };
        if level < 0 {
            return Ok(());
        }
        let Some(level_meta) = series.levels.get(level as usize) else {
            return Ok(());
        };
        let Some(pixel_len) = checked_pixel_len(w, h) else {
            handle.set_error("region dimensions exceed addressable memory");
            return Err(FfiPanic);
        };
        let width = match u32::try_from(w) {
            Ok(width) => width,
            Err(_) => {
                handle.set_error(format!("region width {w} exceeds u32 range"));
                return Err(FfiPanic);
            }
        };
        let height = match u32::try_from(h) {
            Ok(height) => height,
            Err(_) => {
                handle.set_error(format!("region height {h} exceeds u32 range"));
                return Err(FfiPanic);
            }
        };
        let Some(((level_x, level_y), subpixel_offset)) = handle.read_origin(x, y, level as usize)
        else {
            handle.set_error(format!("level {level} has invalid geometry"));
            return Err(FfiPanic);
        };
        let req = RegionRequest::new(
            SceneId::new(0),
            SeriesId::new(0),
            LevelIdx::new(level as u32),
            (level_x, level_y),
            (width, height),
        );
        // SAFETY: `dest` is non-null and `pixel_len` was checked from the
        // caller-provided positive dimensions above. The OpenSlide ABI gives
        // this function exclusive write access to the destination region for
        // the duration of the call.
        let destination = unsafe { slice::from_raw_parts_mut(dest, pixel_len) };
        match region::read_region_into(slide, level_meta, &req, subpixel_offset, destination) {
            Ok(()) => {
                written = true;
                Ok(())
            }
            Err(err) => {
                handle.set_error(err.to_string());
                Err(FfiPanic)
            }
        }
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    let result = unsafe { with_handle(osr, read) }.unwrap_or(Err(FfiPanic));
    if result.is_err() || !written {
        // Successful reads overwrite every pixel. Empty reads and failures
        // still clear the complete destination, including partially written output.
        // SAFETY: `clear_u32` validates null and zero length before writing.
        unsafe { clear_u32(dest, len) };
    }
}

#[no_mangle]
/// Return the byte length of the slide ICC profile.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library.
pub unsafe extern "C" fn openslide_get_icc_profile_size(osr: *mut openslide_t) -> i64 {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe {
        with_handle(osr, |handle| {
            i64::try_from(handle.icc_profile()?.len()).ok()
        })
    }
    .flatten()
    .unwrap_or(-1)
}

#[no_mangle]
/// Copy the slide ICC profile to caller-owned memory.
///
/// # Safety
/// `osr` must be null or live. `dest` must be null or writable for the byte
/// count returned by [`openslide_get_icc_profile_size`].
pub unsafe extern "C" fn openslide_read_icc_profile(osr: *mut openslide_t, dest: *mut c_void) {
    let copy = |handle: &OpenSlideHandle| {
        let profile = handle.icc_profile_bytes();
        if handle.has_error() {
            // SAFETY: The OpenSlide contract requires a destination sized by
            // the profile-size query; `clear_u8` handles null and zero length.
            unsafe { clear_u8(dest, profile.len()) };
            return;
        }
        if profile.is_empty() {
            return;
        }
        if dest.is_null() {
            handle.set_error("openslide_read_icc_profile destination is NULL");
            return;
        }
        // SAFETY: `dest` was checked non-null and the caller is responsible for
        // providing a buffer of `openslide_get_icc_profile_size` bytes.
        unsafe { ptr::copy_nonoverlapping(profile.as_ptr(), dest.cast::<u8>(), profile.len()) };
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, copy) };
}

#[no_mangle]
/// Return the null-terminated property-name array.
///
/// # Safety
/// `osr` must be null or a live handle returned by this library. Returned
/// pointers are borrowed from the handle and must not be freed.
pub unsafe extern "C" fn openslide_get_property_names(
    osr: *mut openslide_t,
) -> *const *const c_char {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, OpenSlideHandle::property_names) }.unwrap_or_else(empty_names)
}

#[no_mangle]
/// Return a property value.
///
/// # Safety
/// `osr` must be null or live; `name` must be null or a readable
/// NUL-terminated string. The returned pointer must not be freed.
pub unsafe extern "C" fn openslide_get_property_value(
    osr: *mut openslide_t,
    name: *const c_char,
) -> *const c_char {
    let value = |handle: &OpenSlideHandle| {
        if name.is_null() {
            return ptr::null();
        }
        // SAFETY: `name` was checked non-null and must be NUL-terminated by
        // the OpenSlide ABI caller.
        let name = unsafe { CStr::from_ptr(name) };
        handle.property_value(name)
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, value) }.unwrap_or(ptr::null())
}

#[no_mangle]
/// Return the null-terminated associated-image name array.
///
/// # Safety
/// `osr` must be null or live. Returned pointers are borrowed from the handle
/// and must not be freed.
pub unsafe extern "C" fn openslide_get_associated_image_names(
    osr: *mut openslide_t,
) -> *const *const c_char {
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, OpenSlideHandle::associated_names) }.unwrap_or_else(empty_names)
}

#[no_mangle]
/// Write dimensions for an associated image.
///
/// # Safety
/// `osr` must be null or live; `name` must be null or a readable C string;
/// non-null output pointers must be writable for one `i64`.
pub unsafe extern "C" fn openslide_get_associated_image_dimensions(
    osr: *mut openslide_t,
    name: *const c_char,
    w: *mut i64,
    h: *mut i64,
) {
    // SAFETY: The caller's output pointers are null or writable.
    unsafe { write_dimensions(w, h, -1, -1) };
    let dimensions = |handle: &OpenSlideHandle| {
        // SAFETY: The caller's `name` is null or a readable C string.
        let name = unsafe { associated_name(handle, name) }?;
        let info = handle.associated_image_info(name)?;
        Some((i64::from(info.width), i64::from(info.height)))
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    if let Some((width, height)) = unsafe { with_handle(osr, dimensions) }.flatten() {
        // SAFETY: The caller's output pointers are null or writable.
        unsafe { write_dimensions(w, h, width, height) };
    }
}

#[no_mangle]
/// Read an associated image as premultiplied ARGB pixels.
///
/// # Safety
/// `osr` must be null or live; `name` must be null or a readable C string;
/// `dest` must be null or writable for the associated image pixel count.
pub unsafe extern "C" fn openslide_read_associated_image(
    osr: *mut openslide_t,
    name: *const c_char,
    dest: *mut u32,
) {
    let mut cleanup_len = 0;
    let read = |handle: &OpenSlideHandle| -> FfiResult<()> {
        // SAFETY: The caller's `name` is null or a readable C string.
        let Some(name) = (unsafe { associated_name(handle, name) }) else {
            return Err(FfiPanic);
        };
        let Some(info) = handle.associated_image_info_bytes(name) else {
            return Ok(());
        };
        let Some(len) = checked_pixel_len(i64::from(info.width), i64::from(info.height)) else {
            handle.set_error("associated image dimensions exceed addressable memory");
            return Err(FfiPanic);
        };
        cleanup_len = len;
        if handle.has_error() {
            // SAFETY: `len` is the validated pixel count for the named image;
            // `clear_u32` handles a null destination.
            unsafe { clear_u32(dest, len) };
            return Ok(());
        }
        if dest.is_null() {
            handle.set_error("associated image destination is NULL");
            return Err(FfiPanic);
        }
        let Some(slide) = handle.slide() else {
            return Err(FfiPanic);
        };
        let name = name.to_string_lossy();
        // SAFETY: `clear_u32` validates null and zero length before writing.
        unsafe { clear_u32(dest, len) };
        match slide
            .read_associated(name.as_ref())
            .and_then(pixels::tile_to_premultiplied_argb)
        {
            Ok(argb) if argb.len() == len => {
                // SAFETY: `dest` was checked non-null above and the source
                // buffer length exactly matches the associated image size.
                unsafe { ptr::copy_nonoverlapping(argb.as_ptr(), dest, argb.len()) };
                Ok(())
            }
            Ok(argb) => {
                handle.set_error(format!(
                    "associated image returned {} pixels for expected {} pixels",
                    argb.len(),
                    len
                ));
                Err(FfiPanic)
            }
            Err(err) => {
                handle.set_error(err.to_string());
                Err(FfiPanic)
            }
        }
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    let result = unsafe { with_handle(osr, read) }.unwrap_or(Err(FfiPanic));
    if result.is_err() {
        // SAFETY: The length was checked and captured inside the unwind
        // boundary; no pointer dereference or arithmetic happens here.
        unsafe { clear_u32(dest, cleanup_len) };
    }
}

#[no_mangle]
/// Return the ICC profile size for an associated image.
///
/// # Safety
/// `osr` must be null or live and `name` must be null or a readable C string.
pub unsafe extern "C" fn openslide_get_associated_image_icc_profile_size(
    osr: *mut openslide_t,
    name: *const c_char,
) -> i64 {
    let size = |handle: &OpenSlideHandle| {
        if handle.has_error() {
            return None;
        }
        // SAFETY: The caller's `name` is null or a readable C string.
        let name = unsafe { associated_name(handle, name) }?;
        i64::try_from(handle.associated_image_info(name)?.icc_profile.len()).ok()
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, size) }.flatten().unwrap_or(-1)
}

#[no_mangle]
/// Copy an associated-image ICC profile.
///
/// # Safety
/// `osr` must be null or live; `name` must be null or a readable C string;
/// `dest` must be null or writable for the reported profile size.
pub unsafe extern "C" fn openslide_read_associated_image_icc_profile(
    osr: *mut openslide_t,
    name: *const c_char,
    dest: *mut c_void,
) {
    let copy = |handle: &OpenSlideHandle| {
        if handle.has_error() {
            return;
        }
        // SAFETY: The caller's `name` is null or a readable C string.
        let Some(name) = (unsafe { associated_name(handle, name) }) else {
            return;
        };
        let Some(info) = handle.associated_image_info(name) else {
            return;
        };
        if info.icc_profile.is_empty() {
            return;
        }
        if dest.is_null() {
            handle.set_error("associated image ICC destination is NULL");
            return;
        }
        // SAFETY: OpenSlide requires callers to allocate the exact byte count
        // returned by `openslide_get_associated_image_icc_profile_size`.
        unsafe {
            ptr::copy_nonoverlapping(
                info.icc_profile.as_ptr(),
                dest.cast::<u8>(),
                info.icc_profile.len(),
            )
        };
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, copy) };
}

#[no_mangle]
/// Allocate an OpenSlide cache handle.
///
/// # Safety
/// The returned pointer must be released exactly once with
/// [`openslide_cache_release`].
pub unsafe extern "C" fn openslide_cache_create(capacity: usize) -> *mut openslide_cache_t {
    guard(ptr::null_mut(), || {
        Box::into_raw(Box::new(ShimCache {
            owner: Arc::new(TileCache::new(u64::try_from(capacity).unwrap_or(u64::MAX))),
        }))
        .cast::<openslide_cache_t>()
    })
}

#[no_mangle]
/// Associate a cache with a slide handle.
///
/// # Safety
/// `osr` and `_cache` must be null or live pointers returned by this library.
pub unsafe extern "C" fn openslide_set_cache(osr: *mut openslide_t, cache: *mut openslide_cache_t) {
    let attach = |handle: &OpenSlideHandle| {
        if handle.has_error() {
            return;
        }
        // OpenSlide's cache parameter is required. Treat a contract-violating
        // NULL as a safe no-op instead of detaching the currently live cache.
        // SAFETY: A non-null cache must be a live handle created by
        // `openslide_cache_create` under the C ABI contract.
        let Some(cache) = (unsafe { cache_ref(cache) }) else {
            return;
        };
        handle.replace_shared_cache(Arc::clone(&cache.owner));
    };
    // SAFETY: The C ABI permits null or a live handle, as `with_handle` does.
    unsafe { with_handle(osr, attach) };
}

#[no_mangle]
/// Release a cache handle.
///
/// # Safety
/// `cache` must be null or a live pointer returned by
/// [`openslide_cache_create`] and not previously released.
pub unsafe extern "C" fn openslide_cache_release(cache: *mut openslide_cache_t) {
    guard((), || {
        // SAFETY: The C ABI permits null, and `cache_from_raw` validates before
        // reconstructing ownership of the cache allocation.
        drop(unsafe { cache_from_raw(cache) });
    });
}

/// The repository's raw JPEG 2000 fixture that the unit tests open.
#[cfg(test)]
fn rgb_nomct_fixture() -> std::ffi::CString {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/jp2k/rgb_nomct.j2k");
    std::ffi::CString::new(path.to_string_lossy().as_bytes()).expect("fixture path has no NUL")
}

#[cfg(test)]
#[path = "lib/tests/arithmetic.rs"]
mod arithmetic_tests;

#[cfg(test)]
#[path = "lib/tests/cache.rs"]
mod cache_tests;

#[cfg(test)]
#[path = "lib/tests/compatibility.rs"]
mod compatibility_tests;
