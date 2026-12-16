use super::*;
use std::ffi::CString;

#[test]
fn invalid_region_level_clears_output_without_poisoning_the_handle() {
    let path = rgb_nomct_fixture();
    // SAFETY: The handle comes from this shim and remains live until the final
    // close. Every destination points to the declared number of pixels.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());

        for level in [-1, openslide_get_level_count(osr)] {
            let mut pixels = [u32::MAX; 4];
            openslide_read_region(osr, pixels.as_mut_ptr(), 0, 0, level, 2, 2);
            assert_eq!(pixels, [0; 4]);
            assert!(openslide_get_error(osr).is_null());
        }

        let mut pixels = [0; 4];
        openslide_read_region(osr, pixels.as_mut_ptr(), 0, 0, 0, 2, 2);
        assert!(pixels.iter().any(|pixel| *pixel != 0));
        assert!(openslide_get_error(osr).is_null());
        openslide_close(osr);
    }
}

#[test]
fn negative_region_dimensions_are_terminal_even_for_an_invalid_level() {
    let path = rgb_nomct_fixture();
    // SAFETY: The handle comes from this shim and remains live until close.
    // A negative width has no destination extent, so the sentinel is not
    // writable by the ABI call.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());

        let mut sentinel = u32::MAX;
        openslide_read_region(osr, &mut sentinel, 0, 0, -1, -1, 1);
        assert_eq!(sentinel, u32::MAX);
        assert!(!openslide_get_error(osr).is_null());

        openslide_close(osr);
    }
}

#[test]
fn null_region_destination_is_non_terminal_for_non_negative_dimensions() {
    let path = rgb_nomct_fixture();
    // SAFETY: The handle comes from this shim and remains live until close.
    // OpenSlide permits a null destination for non-negative region sizes.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());

        openslide_read_region(osr, std::ptr::null_mut(), 0, 0, 0, 2, 2);
        assert!(openslide_get_error(osr).is_null());

        openslide_read_region(osr, std::ptr::null_mut(), 0, 0, 0, 0, 2);
        assert!(openslide_get_error(osr).is_null());

        let mut pixels = [0; 4];
        openslide_read_region(osr, pixels.as_mut_ptr(), 0, 0, 0, 2, 2);
        assert!(pixels.iter().any(|pixel| *pixel != 0));
        assert!(openslide_get_error(osr).is_null());
        openslide_close(osr);
    }
}

#[test]
fn negative_region_dimensions_are_terminal_with_a_null_destination() {
    let path = rgb_nomct_fixture();
    // SAFETY: The handle comes from this shim and remains live until close.
    // A null destination is permitted, but negative dimensions are not.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());

        openslide_read_region(osr, std::ptr::null_mut(), 0, 0, 0, -1, 1);
        assert!(!openslide_get_error(osr).is_null());
        openslide_close(osr);
    }
}

#[test]
fn unknown_associated_image_is_a_non_terminal_miss() {
    let path = rgb_nomct_fixture();
    let missing = CString::new("missing").unwrap();
    // SAFETY: The handle comes from this shim and remains live until the final
    // close. OpenSlide permits querying a name that is not present.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());

        let mut width = 7;
        let mut height = 9;
        openslide_get_associated_image_dimensions(osr, missing.as_ptr(), &mut width, &mut height);
        assert_eq!((width, height), (-1, -1));

        let mut pixel = u32::MAX;
        openslide_read_associated_image(osr, missing.as_ptr(), &mut pixel);
        assert_eq!(pixel, u32::MAX);
        assert_eq!(
            openslide_get_associated_image_icc_profile_size(osr, missing.as_ptr()),
            -1
        );
        let mut profile_byte = u8::MAX;
        openslide_read_associated_image_icc_profile(
            osr,
            missing.as_ptr(),
            (&mut profile_byte as *mut u8).cast(),
        );
        assert_eq!(profile_byte, u8::MAX);

        assert!(openslide_get_error(osr).is_null());
        assert!(openslide_get_level_count(osr) > 0);
        openslide_close(osr);
    }
}

#[test]
fn full_canvas_slide_does_not_invent_bounds_properties() {
    let path = rgb_nomct_fixture();
    let bounds_x = CString::new("openslide.bounds-x").unwrap();
    // SAFETY: The handle comes from this shim and remains live until the final
    // close. The property name is a valid NUL-terminated string.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());
        assert!(openslide_get_property_value(osr, bounds_x.as_ptr()).is_null());
        assert!(openslide_get_error(osr).is_null());
        openslide_close(osr);
    }
}

#[test]
fn null_handles_are_inert_for_name_profile_and_cache_calls() {
    let name = CString::new("label").unwrap();
    // SAFETY: Every call accepts a null handle. Each non-null pointer is a
    // live local that the call may write, and the cache is released once.
    unsafe {
        assert!(openslide_get_property_value(ptr::null_mut(), name.as_ptr()).is_null());

        let (mut width, mut height) = (7, 9);
        openslide_get_level_dimensions(ptr::null_mut(), 0, &mut width, &mut height);
        assert_eq!((width, height), (-1, -1));
        let (mut width, mut height) = (7, 9);
        openslide_get_associated_image_dimensions(
            ptr::null_mut(),
            name.as_ptr(),
            &mut width,
            &mut height,
        );
        assert_eq!((width, height), (-1, -1));
        // Null output pointers are skipped rather than written.
        openslide_get_level_dimensions(ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut());
        openslide_get_associated_image_dimensions(
            ptr::null_mut(),
            name.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        );

        let mut pixel = u32::MAX;
        openslide_read_associated_image(ptr::null_mut(), name.as_ptr(), &mut pixel);
        assert_eq!(pixel, u32::MAX);
        assert_eq!(
            openslide_get_associated_image_icc_profile_size(ptr::null_mut(), name.as_ptr()),
            -1
        );
        let mut byte = u8::MAX;
        openslide_read_associated_image_icc_profile(
            ptr::null_mut(),
            name.as_ptr(),
            (&mut byte as *mut u8).cast(),
        );
        openslide_read_icc_profile(ptr::null_mut(), (&mut byte as *mut u8).cast());
        assert_eq!(byte, u8::MAX);

        let cache = openslide_cache_create(1024);
        openslide_set_cache(ptr::null_mut(), cache);
        openslide_cache_release(cache);
        openslide_cache_release(ptr::null_mut());
        openslide_close(ptr::null_mut());
    }
}

#[test]
fn null_name_is_terminal_for_associated_images_but_a_miss_for_properties() {
    let path = rgb_nomct_fixture();
    for call in 0..4 {
        // SAFETY: The handle comes from this shim and stays live until its
        // close. Null names are part of the contract under test, and every
        // output pointer is a live local.
        unsafe {
            let osr = openslide_open(path.as_ptr());
            assert!(!osr.is_null());
            assert!(openslide_get_property_value(osr, ptr::null()).is_null());
            assert!(openslide_get_error(osr).is_null());

            let (mut width, mut height) = (7, 9);
            let mut pixel = u32::MAX;
            match call {
                0 => {
                    openslide_get_associated_image_dimensions(
                        osr,
                        ptr::null(),
                        &mut width,
                        &mut height,
                    );
                    assert_eq!((width, height), (-1, -1));
                }
                1 => openslide_read_associated_image(osr, ptr::null(), &mut pixel),
                2 => assert_eq!(
                    openslide_get_associated_image_icc_profile_size(osr, ptr::null()),
                    -1
                ),
                _ => openslide_read_associated_image_icc_profile(
                    osr,
                    ptr::null(),
                    (&mut pixel as *mut u32).cast(),
                ),
            }
            assert_eq!(pixel, u32::MAX, "call {call}");
            let error = openslide_get_error(osr);
            assert!(!error.is_null(), "call {call}");
            assert_eq!(
                CStr::from_ptr(error).to_str(),
                Ok("associated image name is NULL"),
                "call {call}"
            );
            openslide_close(osr);
        }
    }
}

#[test]
fn negative_levels_report_fallbacks_without_poisoning_the_handle() {
    let path = rgb_nomct_fixture();
    // SAFETY: The handle comes from this shim and stays live until close;
    // both outputs are live locals.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());
        for level in [-1, openslide_get_level_count(osr)] {
            let (mut width, mut height) = (7, 9);
            openslide_get_level_dimensions(osr, level, &mut width, &mut height);
            assert_eq!((width, height), (-1, -1), "level {level}");
            assert_eq!(openslide_get_level_downsample(osr, level), -1.0);
        }
        assert!(openslide_get_error(osr).is_null());
        openslide_close(osr);
    }
}

#[test]
fn terminal_error_turns_every_query_into_its_fallback() {
    let path = rgb_nomct_fixture();
    let vendor = CString::new("openslide.vendor").unwrap();
    // SAFETY: The handle comes from this shim and stays live until close.
    // Returned arrays are null terminated, and every output is a live local.
    unsafe {
        let osr = openslide_open(path.as_ptr());
        assert!(!osr.is_null());
        assert!(!openslide_get_property_value(osr, vendor.as_ptr()).is_null());
        openslide_read_region(osr, ptr::null_mut(), 0, 0, 0, -1, 1);
        let error = CStr::from_ptr(openslide_get_error(osr)).to_owned();

        assert_eq!(openslide_get_level_count(osr), -1);
        let (mut width, mut height) = (7, 9);
        openslide_get_level0_dimensions(osr, &mut width, &mut height);
        assert_eq!((width, height), (-1, -1));
        assert_eq!(openslide_get_level_downsample(osr, 0), -1.0);
        assert_eq!(openslide_get_best_level_for_downsample(osr, 1.0), -1);
        assert_eq!(openslide_get_icc_profile_size(osr), -1);
        assert!((*openslide_get_property_names(osr)).is_null());
        assert!(openslide_get_property_value(osr, vendor.as_ptr()).is_null());
        assert!((*openslide_get_associated_image_names(osr)).is_null());
        let (mut width, mut height) = (7, 9);
        openslide_get_associated_image_dimensions(osr, vendor.as_ptr(), &mut width, &mut height);
        assert_eq!((width, height), (-1, -1));
        // A null name after a terminal error does not replace the first error.
        assert_eq!(
            openslide_get_associated_image_icc_profile_size(osr, ptr::null()),
            -1
        );
        let mut pixels = [u32::MAX; 4];
        openslide_read_region(osr, pixels.as_mut_ptr(), 0, 0, 0, 2, 2);
        assert_eq!(pixels, [0; 4]);
        assert_eq!(CStr::from_ptr(openslide_get_error(osr)), error.as_c_str());
        openslide_close(osr);
    }
}
