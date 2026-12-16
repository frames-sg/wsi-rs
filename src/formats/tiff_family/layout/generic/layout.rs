use super::*;

const STRIPPED_LEVEL_TILE_SIZE: u32 = 256;

impl TiffLayoutInterpreter for GenericTiffInterpreter {
    fn vendor_name(&self) -> &'static str {
        "generic-tiff"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        // Reject NDPI; NdpiInterpreter handles it.
        if container.is_ndpi() {
            return false;
        }

        // Reject OME-TIFF; OmeTiffInterpreter handles it.
        if let Some(&first_id) = container.top_ifds().first() {
            if let Ok(desc) = container.get_string(first_id, tags::IMAGE_DESCRIPTION) {
                if super::super::ome::is_ome_xml_description(desc) {
                    return false;
                }
            }
        }

        // Accept any tiled TIFF, or a strip-only TIFF whose largest image the
        // stripped level reader decodes. An Olympus VSI file that reached
        // here lacks its companion pixel folder; opening its strip-based
        // overview would pass a thumbnail off as the slide.
        let has_tiled_ifd = container
            .top_ifds()
            .iter()
            .any(|&ifd_id| is_tiled(container, ifd_id));
        has_tiled_ifd
            || (!crate::formats::olympus_vsi::is_vsi_path(container.path())
                && primary_stripped_ifd(container)
                    .is_some_and(|ifd_id| is_supported_stripped_ifd(container, ifd_id)))
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let mut tiled_ifds: Vec<TiledIfdDescriptor> = Vec::new();
        let mut stripped_ifds: Vec<StrippedIfd> = Vec::new();

        // Phase 1: Walk all top-level IFDs and classify.
        for &ifd_id in container.top_ifds() {
            let Some((width, height)) = nonzero_dimensions(container, ifd_id) else {
                continue;
            };

            if is_tiled(container, ifd_id) {
                // Tiled IFD: pyramid level.
                let compression = compression_or_none(container, ifd_id);
                tiled_ifds.push(tiled_ifd_descriptor(container, ifd_id, compression)?);
            } else {
                // Stripped IFD: associated image.
                stripped_ifds.push(StrippedIfd {
                    ifd_id,
                    width,
                    height,
                });
            }
        }

        // Without tiled levels the largest image is the level; the other
        // stripped images stay associated images.
        let stripped_level_index = tiled_ifds
            .is_empty()
            .then(|| primary_stripped_ifd(container))
            .flatten()
            .filter(|&ifd_id| is_supported_stripped_ifd(container, ifd_id))
            .and_then(|ifd_id| stripped_ifds.iter().position(|ifd| ifd.ifd_id == ifd_id));
        if tiled_ifds.is_empty() && stripped_level_index.is_none() {
            return Err(TiffParseError::Structure(
                "No tiled IFDs or supported stripped image found in generic TIFF: strip-only \
                 TIFFs need an 8-bit grayscale or RGB largest image stored uncompressed or \
                 with LZW, Deflate, Zstd or JPEG"
                    .into(),
            ));
        }

        // Phase 2: Sort tiled IFDs by area descending (largest = level 0).
        tiled_ifds.sort_by_key(|ifd| Reverse(level_area(ifd.width, ifd.height)));

        // Phase 3: Build levels and tile sources. JPEG tables (tag 347) are
        // read per level; a level without its own tables falls back to level
        // 0's.
        let (mut levels, mut tile_sources) = regular_pyramid("Generic TIFF", &tiled_ifds, |ifd| {
            ifd.jpeg_tables
                .clone()
                .or_else(|| tiled_ifds[0].jpeg_tables.clone())
        })?;

        if let Some(index) = stripped_level_index {
            let stripped = &stripped_ifds[index];
            // The support check accepted these rows, so they are non-zero and
            // no taller than the u32-bounded image.
            let rows_per_strip = rows_per_strip(container, stripped.ifd_id, stripped.height)
                .and_then(|rows| u32::try_from(rows).ok())
                .ok_or_else(|| {
                    TiffParseError::Structure(format!(
                        "generic stripped TIFF IFD {} has an invalid RowsPerStrip",
                        stripped.ifd_id
                    ))
                })?;
            levels.push(regular_tiff_level(
                "Generic stripped TIFF",
                stripped.width,
                stripped.height,
                STRIPPED_LEVEL_TILE_SIZE,
                STRIPPED_LEVEL_TILE_SIZE,
                1.0,
            )?);
            let (strip_offsets, strip_byte_counts) = strip_tables(container, stripped.ifd_id);
            tile_sources.insert(
                TileSourceKey::plane0(0),
                TileSource::StrippedLevel {
                    ifd_id: stripped.ifd_id,
                    compression: compression_or_none(container, stripped.ifd_id),
                    jpeg_tables: jpeg_tables(container, stripped.ifd_id),
                    rows_per_strip,
                    strip_offsets,
                    strip_byte_counts,
                },
            );
        }

        // Phase 4: Build associated images from stripped IFDs.
        let mut associated_images: HashMap<String, AssociatedImage> = HashMap::new();
        let mut associated_sources: HashMap<String, TileSource> = HashMap::new();

        for (i, sifd) in stripped_ifds.iter().enumerate() {
            if stripped_level_index == Some(i) {
                continue;
            }
            let name = format!("image_{}", i);
            let compression = compression_or_none(container, sifd.ifd_id);
            let tables = (compression == Compression::Jpeg)
                .then(|| jpeg_tables(container, sifd.ifd_id))
                .flatten();
            associated_images.insert(
                name.clone(),
                AssociatedImage::new(
                    saturating_dimensions((sifd.width, sifd.height)),
                    SampleType::Uint8,
                    3,
                ),
            );
            associated_sources.insert(
                name,
                lenient_stripped_source(container, sifd.ifd_id, compression, tables),
            );
        }

        // Phase 5: Properties.
        let mut properties = Properties::new();
        properties.insert("openslide.vendor", "generic-tiff");

        if let Some(&first_id) = container.top_ifds().first() {
            if let Ok(desc) = container.get_string(first_id, tags::IMAGE_DESCRIPTION) {
                properties.insert("openslide.comment", desc.to_string());
            }

            // Generic TIFF reports MPP to six decimals, inches by default.
            add_tiff_resolution_properties(
                container,
                first_id,
                &mut properties,
                ResolutionStyle {
                    default_unit: 2,
                    decimals: Some(6),
                },
            );
        }

        // Phase 6: Dataset identity from TIFF quickhash-compatible content hashing.
        let property_ifd = *container
            .top_ifds()
            .first()
            .ok_or_else(|| TiffParseError::Structure("No IFDs in generic TIFF container".into()))?;
        // Phase 7: Assemble Dataset with single Scene, single Series.
        let (lowest_resolution_ifd, source_icc_ifds) = if let Some(index) = stripped_level_index {
            let ifd_id = stripped_ifds[index].ifd_id;
            (ifd_id, vec![ifd_id])
        } else {
            (
                tiled_ifds.last().unwrap().ifd_id,
                tiled_ifds.iter().map(|ifd| ifd.ifd_id).collect(),
            )
        };
        SingleSceneTiffLayout {
            lowest_resolution_ifd,
            property_ifd,
            identity_extra_strings: &[],
            axes: AxesShape::default(),
            levels,
            associated_images,
            properties,
            tile_sources,
            associated_sources,
            source_icc_ifds,
        }
        .finish(container)
    }
}

struct StrippedIfd {
    ifd_id: IfdId,
    width: u64,
    height: u64,
}
