use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use wsi_rs::{
    CacheConfig, Dataset, FormatRegistry, IccProfileKey, SampleType, SceneId, Series, SeriesId,
    Slide, SlideOpenOptions, TileCache, TileLayout, WsiError,
};

mod geometry;

use geometry::OpenSlideGeometry;

static DETECTED_VENDORS: OnceLock<Mutex<Vec<CString>>> = OnceLock::new();

#[cfg(feature = "route-telemetry")]
pub(crate) const ROUTE_TELEMETRY_PROPERTY: &str = "wsi-rs.internal.decode-route-telemetry";

pub(crate) struct OpenSlideHandle {
    slide: Option<Slide>,
    geometry: OpenSlideGeometry,
    error: Mutex<Option<CString>>,
    properties: BTreeMap<String, CString>,
    property_names: CStringArray,
    associated_images: BTreeMap<String, AssociatedImageInfo>,
    associated_names: CStringArray,
    icc_profile: Vec<u8>,
    #[cfg(feature = "route-telemetry")]
    route_telemetry_values: Mutex<Vec<CString>>,
}

pub(crate) struct AssociatedImageInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) icc_profile: Vec<u8>,
}

pub(crate) struct CStringArray {
    _strings: Vec<CString>,
    ptrs: Vec<*const c_char>,
}

// SAFETY: CStringArray is immutable after construction. The raw pointers point
// into heap allocations owned by `_strings` and remain valid for the handle
// lifetime.
unsafe impl Send for CStringArray {}
// SAFETY: Shared access cannot mutate `_strings` or `ptrs`, so the stored C
// string pointers remain stable while the owning handle is alive.
unsafe impl Sync for CStringArray {}

impl CStringArray {
    pub(crate) fn empty() -> Self {
        Self {
            _strings: Vec::new(),
            ptrs: vec![std::ptr::null()],
        }
    }

    fn from_names(names: impl IntoIterator<Item = String>) -> Self {
        let strings = names.into_iter().map(cstring_sanitized).collect::<Vec<_>>();
        let mut ptrs = strings
            .iter()
            .map(|value| value.as_ptr())
            .collect::<Vec<_>>();
        ptrs.push(std::ptr::null());
        Self {
            _strings: strings,
            ptrs,
        }
    }

    pub(crate) fn as_ptr(&self) -> *const *const c_char {
        self.ptrs.as_ptr()
    }
}

impl OpenSlideHandle {
    pub(crate) fn open(path: PathBuf) -> Option<Box<Self>> {
        // Match OpenSlide 4.0.1's 32 MiB default decoded cache. Supplemental
        // format caches scale with this budget instead of the Rust viewer default.
        let options = SlideOpenOptions::default().with_cache_config(
            CacheConfig::deterministic()
                .with_shared_tile_bytes(32 * 1024 * 1024)
                .with_display_tile_bytes(0),
        );
        match Slide::open_with_options(&path, options)
            .and_then(crate::vmu::display_slide)
            .and_then(|slide| require_openslide_dicom_samples(slide, &path))
        {
            Ok(slide) => Some(Box::new(Self::from_slide(slide))),
            Err(err) if should_open_return_null(&err) => None,
            Err(err) => Some(Box::new(Self::from_error(err.to_string()))),
        }
    }

    pub(crate) fn detect_vendor(path: PathBuf) -> *const c_char {
        let registry = FormatRegistry::builtin();
        let Ok(Some(probe)) = registry.detect_vendor(&path) else {
            return std::ptr::null();
        };
        if probe.vendor.is_empty() {
            return std::ptr::null();
        }
        // The DICOM probe has parsed the series; this registry's open reuses
        // that parse.
        if probe.vendor == DICOM_VENDOR
            && !registry
                .open(&path)
                .is_ok_and(|reader| has_openslide_dicom_samples(reader.dataset()))
        {
            return std::ptr::null();
        }
        intern_detected_vendor(&probe.vendor)
    }

    fn from_slide(slide: Slide) -> Self {
        let geometry = OpenSlideGeometry::from_slide(&slide);
        let properties = build_properties(&slide, &geometry);
        let property_names = CStringArray::from_names(properties.keys().cloned());
        let associated_images = slide
            .dataset()
            .associated_images
            .iter()
            .map(|(name, image)| {
                (
                    name.clone(),
                    AssociatedImageInfo {
                        width: image.dimensions.0,
                        height: image.dimensions.1,
                        icc_profile: image.icc_profile.clone(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let associated_names = CStringArray::from_names(associated_images.keys().cloned());
        let icc_profile = slide
            .dataset()
            .icc_profiles
            .get(&primary_icc_profile_key())
            .cloned()
            .unwrap_or_default();

        Self {
            slide: Some(slide),
            geometry,
            error: Mutex::new(None),
            properties,
            property_names,
            associated_images,
            associated_names,
            icc_profile,
            #[cfg(feature = "route-telemetry")]
            route_telemetry_values: Mutex::new(Vec::new()),
        }
    }

    fn from_error(message: String) -> Self {
        Self {
            slide: None,
            geometry: OpenSlideGeometry::empty(),
            error: Mutex::new(Some(cstring_sanitized(message))),
            properties: BTreeMap::new(),
            property_names: CStringArray::empty(),
            associated_images: BTreeMap::new(),
            associated_names: CStringArray::empty(),
            icc_profile: Vec::new(),
            #[cfg(feature = "route-telemetry")]
            route_telemetry_values: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn slide(&self) -> Option<&Slide> {
        if self.has_error() {
            return None;
        }
        self.slide.as_ref()
    }

    pub(crate) fn replace_shared_cache(&self, cache: Arc<TileCache>) {
        if let Some(slide) = self.slide() {
            slide.replace_shared_tile_cache(cache);
        }
    }

    pub(crate) fn level_count(&self) -> Option<usize> {
        (!self.has_error()).then_some(self.geometry.level_count())
    }

    pub(crate) fn level_dimensions(&self, level: usize) -> Option<(u64, u64)> {
        if self.has_error() {
            return None;
        }
        self.geometry.level_dimensions(level)
    }

    pub(crate) fn level_downsample(&self, level: usize) -> Option<f64> {
        if self.has_error() {
            return None;
        }
        self.geometry.level_downsample(level)
    }

    pub(crate) fn level_downsamples(&self) -> Option<Vec<f64>> {
        if self.has_error() {
            return None;
        }
        Some(self.geometry.level_downsamples().collect())
    }

    pub(crate) fn read_origin(
        &self,
        x: i64,
        y: i64,
        level: usize,
    ) -> Option<((i64, i64), (f64, f64))> {
        if self.has_error() {
            return None;
        }
        self.geometry.read_origin(x, y, level)
    }

    pub(crate) fn set_error(&self, message: impl Into<String>) {
        let mut error = self.error_lock();
        if error.is_none() {
            *error = Some(cstring_sanitized(message.into()));
        }
    }

    pub(crate) fn has_error(&self) -> bool {
        self.error_lock().is_some()
    }

    pub(crate) fn error_ptr(&self) -> *const c_char {
        let error = self.error_lock();
        error
            .as_ref()
            .map(|message| message.as_ptr())
            .unwrap_or(std::ptr::null())
    }

    pub(crate) fn property_names(&self) -> *const *const c_char {
        if self.has_error() {
            return empty_names();
        }
        self.property_names.as_ptr()
    }

    pub(crate) fn property_value(&self, name: &CStr) -> *const c_char {
        if self.has_error() {
            return std::ptr::null();
        }
        let name = name.to_string_lossy();
        #[cfg(feature = "route-telemetry")]
        if name == ROUTE_TELEMETRY_PROPERTY {
            let mut values = self
                .route_telemetry_values
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // OpenSlide property pointers remain handle-owned. Retaining every
            // feature-only benchmark snapshot keeps prior pointers valid until
            // this handle is closed.
            values.push(route_telemetry_cstring());
            return values
                .last()
                .expect("the route telemetry snapshot was just appended")
                .as_ptr();
        }
        self.properties
            .get(name.as_ref())
            .map(|value| value.as_ptr())
            .unwrap_or(std::ptr::null())
    }

    pub(crate) fn associated_names(&self) -> *const *const c_char {
        if self.has_error() {
            return empty_names();
        }
        self.associated_names.as_ptr()
    }

    pub(crate) fn associated_image_info(&self, name: &CStr) -> Option<&AssociatedImageInfo> {
        if self.has_error() {
            return None;
        }
        self.associated_image_info_bytes(name)
    }

    pub(crate) fn associated_image_info_bytes(&self, name: &CStr) -> Option<&AssociatedImageInfo> {
        let name = name.to_string_lossy();
        self.associated_images.get(name.as_ref())
    }

    pub(crate) fn icc_profile(&self) -> Option<&[u8]> {
        if self.has_error() {
            return None;
        }
        Some(self.icc_profile_bytes())
    }

    pub(crate) fn icc_profile_bytes(&self) -> &[u8] {
        &self.icc_profile
    }

    fn error_lock(&self) -> MutexGuard<'_, Option<CString>> {
        self.error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(feature = "route-telemetry")]
fn route_telemetry_cstring() -> CString {
    CString::new(wsi_rs::decode_route_telemetry_json())
        .expect("route telemetry JSON contains no NUL bytes")
}

pub(crate) fn empty_names() -> *const *const c_char {
    static EMPTY_NAMES: [usize; 1] = [0];
    EMPTY_NAMES.as_ptr().cast::<*const c_char>()
}

pub(crate) fn cstring_sanitized(value: impl AsRef<str>) -> CString {
    let sanitized = value.as_ref().replace('\0', " ");
    CString::new(sanitized).unwrap_or_default()
}

fn intern_detected_vendor(vendor: &str) -> *const c_char {
    let vendors = DETECTED_VENDORS.get_or_init(|| Mutex::new(Vec::new()));
    let mut vendors = vendors
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = vendors
        .iter()
        .find(|existing| existing.to_bytes() == vendor.as_bytes())
    {
        return existing.as_ptr();
    }
    vendors.push(cstring_sanitized(vendor));
    vendors
        .last()
        .map(|stored| stored.as_ptr())
        .unwrap_or(std::ptr::null())
}

const DICOM_VENDOR: &str = "dicom";

/// OpenSlide's DICOM driver requires BitsAllocated 8, BitsStored 8 and HighBit 7.
/// wsi-rs decodes 12-bit JPEG DICOM to U16, so any other sample type here is
/// outside OpenSlide's contract.
fn has_openslide_dicom_samples(dataset: &Dataset) -> bool {
    dataset
        .scenes
        .iter()
        .flat_map(|scene| &scene.series)
        .all(|series| series.sample_type == SampleType::Uint8)
        && dataset
            .associated_images
            .values()
            .all(|image| image.sample_type == SampleType::Uint8)
}

fn require_openslide_dicom_samples(slide: Slide, path: &Path) -> Result<Slide, WsiError> {
    if slide.dataset().properties.vendor() != Some(DICOM_VENDOR)
        || has_openslide_dicom_samples(slide.dataset())
    {
        return Ok(slide);
    }
    // Keep the rejection wsi-rs reported before it decoded 12-bit DICOM: only
    // 12-bit JPEG (BitsAllocated 16) reaches this point.
    Err(WsiError::InvalidSlide {
        path: path.to_path_buf(),
        message: "Attribute BitsAllocated value 16 != 8".into(),
    })
}

fn should_open_return_null(err: &WsiError) -> bool {
    match err {
        WsiError::UnsupportedFormat(_) => true,
        WsiError::Io(source) => source.kind() == std::io::ErrorKind::NotFound,
        WsiError::IoWithPath { source, .. } => source.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

fn build_properties(slide: &Slide, geometry: &OpenSlideGeometry) -> BTreeMap<String, CString> {
    let dataset = slide.dataset();
    let mut properties = dataset
        .properties
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect::<BTreeMap<_, _>>();

    if let Some(vendor) = vendor_for_slide(slide) {
        properties
            .entry("openslide.vendor".to_string())
            .or_insert_with(|| vendor.to_string());
    }

    if geometry.level_count() > 0 {
        properties.insert(
            "openslide.level-count".to_string(),
            geometry.level_count().to_string(),
        );

        for (idx, (dimensions, downsample)) in geometry.levels().enumerate() {
            properties.insert(
                format!("openslide.level[{idx}].width"),
                dimensions.0.to_string(),
            );
            properties.insert(
                format!("openslide.level[{idx}].height"),
                dimensions.1.to_string(),
            );
            properties.insert(
                format!("openslide.level[{idx}].downsample"),
                format_float(downsample),
            );
            let tile_layout = primary_series(dataset)
                .and_then(|series| series.levels.get(idx))
                .map(|level| &level.tile_layout);
            if let Some((tile_width, tile_height)) = tile_layout.and_then(tile_size) {
                properties.insert(
                    format!("openslide.level[{idx}].tile-width"),
                    tile_width.to_string(),
                );
                properties.insert(
                    format!("openslide.level[{idx}].tile-height"),
                    tile_height.to_string(),
                );
            }
        }
    }

    if !dataset.icc_profiles.is_empty() {
        if let Some(profile) = dataset.icc_profiles.get(&primary_icc_profile_key()) {
            properties.insert("openslide.icc-size".to_string(), profile.len().to_string());
        }
    }

    properties
        .into_iter()
        .map(|(key, value)| (key, cstring_sanitized(value)))
        .collect()
}

/// The series OpenSlide callers see: the first series of the first scene.
pub(crate) fn primary_series(dataset: &Dataset) -> Option<&Series> {
    dataset
        .scenes
        .first()
        .and_then(|scene| scene.series.first())
}

fn primary_icc_profile_key() -> IccProfileKey {
    IccProfileKey::new(SceneId::new(0), SeriesId::new(0))
}

fn vendor_for_slide(slide: &Slide) -> Option<&str> {
    slide.dataset().properties.vendor().or_else(|| {
        slide
            .dataset()
            .scenes
            .first()
            .map(|scene| scene.id.as_str())
            .filter(|id| !id.is_empty())
    })
}

fn tile_size(layout: &TileLayout) -> Option<(u32, u32)> {
    match layout {
        TileLayout::Regular {
            tile_width,
            tile_height,
            ..
        } => Some((*tile_width, *tile_height)),
        TileLayout::WholeLevel {
            virtual_tile_width,
            virtual_tile_height,
            ..
        } => Some((*virtual_tile_width, *virtual_tile_height)),
        TileLayout::Irregular { tile_advance, .. } => Some((
            tile_advance.0.round().max(1.0) as u32,
            tile_advance.1.round().max(1.0) as u32,
        )),
        _ => None,
    }
}

fn format_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests;
