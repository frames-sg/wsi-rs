// Each integration test compiles this module and uses only part of it.
#![allow(dead_code)]

use std::ffi::{CStr, CString};
use std::path::Path;

use wsi_rs_test_support::corpus::{public_entry, resolve_entry_path, selected_aliases};

fn workspace_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the shim is a workspace member")
}

pub(crate) fn public_fixture(relative: &str) -> CString {
    let path = workspace_root().join("tests/fixtures").join(relative);
    CString::new(path.to_string_lossy().as_bytes()).expect("fixture path has no NUL")
}

pub(crate) fn rgb_nomct_fixture() -> CString {
    public_fixture("jp2k/rgb_nomct.j2k")
}

/// Returns `None` for an absent slide, or panics if `alias` was explicitly selected.
pub(crate) fn fixture_path(alias: &str) -> Option<CString> {
    let entry = public_entry(alias).unwrap_or_else(|error| panic!("{error}"));
    if let Some(path) = resolve_entry_path(&entry, workspace_root()) {
        return Some(
            CString::new(path.to_string_lossy().as_bytes()).expect("fixture path has no NUL"),
        );
    }
    let required = selected_aliases().is_some_and(|aliases| aliases.contains(alias));
    assert!(!required, "required parity fixture is missing: {alias}");
    None
}

/// Copy a C string the shim returned.
///
/// # Safety
///
/// `ptr` must be non-null and point to a live NUL-terminated C string for the
/// duration of the copy.
pub(crate) unsafe fn c_string(ptr: *const std::os::raw::c_char) -> String {
    // SAFETY: The caller guarantees a live NUL-terminated string.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn fnv1a_argb(pixels: &[u32]) -> u64 {
    pixels
        .iter()
        .flat_map(|pixel| pixel.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}
