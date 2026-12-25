use super::*;

const STRIPPED_LEVEL_TILE_SIZE: u32 = 256;

impl TiffLayoutInterpreter for GenericTiffInterpreter {
    fn vendor_name(&self) -> &'static str {
        "generic-tiff"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        if container.is_ndpi() {
            return false;
        }

        if let Some(&first_id) = container.top_ifds().first() {
            if let Ok(desc) = container.get_string(first_id, tags::IMAGE_DESCRIPTION) {
                if super::super::ome::is_ome_xml_description(desc) {
                    return false;
                }
            }
        }

        // An Olympus VSI file that reaches this point lacks its companion pixel folder,
        // so its stripped overview must not be opened as the slide.
        let has_tiled_ifd = container
            .top_ifds()
            .iter()
            .any(|&ifd_id| is_tiled(container, ifd_id));
        has_tiled_ifd
            || (!crate::formats::olympus_vsi::is_vsi_path(container.path())
                && supported_stripped_level(container).is_some())
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let mut tiled_ifds: Vec<TiledIfdDescriptor> = Vec::new();
        let mut stripped_ifds: Vec<StrippedIfd> = Vec::new();

        for &ifd_id in container.top_ifds() {
            let Some((width, height)) = nonzero_dimensions(container, ifd_id) else {
                continue;
            };

            if is_tiled(container, ifd_id) {
                let compression = compression_or_none(container, ifd_id);
                tiled_ifds.push(tiled_ifd_descriptor(container, ifd_id, compression)?);
            } else {
                stripped_ifds.push(StrippedIfd {
                    ifd_id,
                    width,
                    height,
                });
            }
        }

        // Without tiled levels, the largest stripped image becomes the only level.
        let stripped_level = tiled_ifds
            .is_empty()
            .then(|| supported_stripped_level(container))
            .flatten()
            .and_then(|(ifd_id, rows_per_strip)| {
                let index = stripped_ifds.iter().position(|ifd| ifd.ifd_id == ifd_id)?;
                Some((index, rows_per_strip))
            });
        if tiled_ifds.is_empty() && stripped_level.is_none() {
            return Err(TiffParseError::Structure(
                "No tiled IFDs or supported stripped image found in generic TIFF: strip-only \
                 TIFFs need an 8-bit grayscale or RGB largest image stored uncompressed or \
                 with LZW, Deflate, Zstd, PackBits or JPEG"
                    .into(),
            ));
        }

        tiled_ifds.sort_by_key(|ifd| Reverse(level_area(ifd.width, ifd.height)));
        // supported_stripped_level admits only 8-bit strips.
        let sample_type = tiled_ifds
            .first()
            .map(|ifd| tiled_sample_type(container, ifd))
            .transpose()?
            .unwrap_or(SampleType::Uint8);

        // A level without JPEGTables (tag 347) falls back to level 0's tables.
        let (mut levels, mut tile_sources) = regular_pyramid("Generic TIFF", &tiled_ifds, |ifd| {
            ifd.jpeg_tables
                .clone()
                .or_else(|| tiled_ifds[0].jpeg_tables.clone())
        })?;

        if let Some((index, rows_per_strip)) = stripped_level {
            let stripped = &stripped_ifds[index];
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

        let mut associated_images: HashMap<String, AssociatedImage> = HashMap::new();
        let mut associated_sources: HashMap<String, TileSource> = HashMap::new();

        for (i, sifd) in stripped_ifds.iter().enumerate() {
            if stripped_level.is_some_and(|(index, _)| index == i) {
                continue;
            }
            let name = format!("image_{}", i);
            let compression = compression_or_none(container, sifd.ifd_id);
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
                lenient_stripped_source(container, sifd.ifd_id, compression, None),
            );
        }

        let mut properties = Properties::new();
        properties.insert("openslide.vendor", "generic-tiff");

        if let Some(&first_id) = container.top_ifds().first() {
            if let Ok(desc) = container.get_string(first_id, tags::IMAGE_DESCRIPTION) {
                properties.insert("openslide.comment", desc.to_string());
            }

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

        let property_ifd = *container
            .top_ifds()
            .first()
            .ok_or_else(|| TiffParseError::Structure("No IFDs in generic TIFF container".into()))?;
        let (lowest_resolution_ifd, source_icc_ifds) = if let Some((index, _)) = stripped_level {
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
        .finish_with_sample_type(container, sample_type)
    }
}

/// The sample type `TiffPixelReader` decodes `ifd` to. JPEG, JPEG 2000 and JPEG XR
/// tiles decode to 8 bits whatever their sample tags say. Combinations the
/// raw-sample decoder rejects keep the 8-bit default.
fn tiled_sample_type(
    container: &TiffContainer,
    ifd: &TiledIfdDescriptor,
) -> Result<SampleType, TiffParseError> {
    let tag = |tag, default| container.get_u32(ifd.ifd_id, tag).unwrap_or(default);
    let predictor = match ifd.compression {
        // The reader applies predictors only to compressed tiles.
        Compression::None => 1,
        Compression::Lzw | Compression::Deflate | Compression::Zstd | Compression::PackBits => {
            tag(tags::PREDICTOR, 1)
        }
        _ => return Ok(SampleType::Uint8),
    };
    if tag(tags::PLANAR_CONFIGURATION, 1) == 2 {
        return Ok(SampleType::Uint8);
    }
    let samples = tag(tags::SAMPLES_PER_PIXEL, 1);
    let photometric = tag(tags::PHOTOMETRIC, if samples == 1 { 1 } else { 2 });
    let bits = container.bits_per_sample(ifd.ifd_id)?;
    let format = container.sample_format(ifd.ifd_id)?;
    // The reader undoes only Predictor 2, and only on 8- and 16-bit samples.
    let predictor_supported = predictor == 1 || (predictor == 2 && bits <= 16);
    Ok(
        match raw_sample_layout(bits, format, samples, photometric) {
            Some((sample_type, _)) if predictor_supported => sample_type,
            _ => SampleType::Uint8,
        },
    )
}

struct StrippedIfd {
    ifd_id: IfdId,
    width: u64,
    height: u64,
}
