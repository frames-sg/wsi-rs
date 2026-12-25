use super::*;

impl TiffLayoutInterpreter for VentanaInterpreter {
    fn vendor_name(&self) -> &'static str {
        "ventana"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        for &ifd_id in container.top_ifds() {
            if has_iscan_xmp(container, ifd_id) {
                return true;
            }
        }
        false
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let mut properties = Properties::new();
        properties.insert("openslide.vendor", "ventana");

        if let Some(xmp) = find_xmp_string(container) {
            parse_iscan_properties(&xmp, &mut properties);
        }

        let mut pyramid_ifds = Vec::new();
        let mut associated_images: HashMap<String, AssociatedImage> = HashMap::new();
        let mut associated_sources: HashMap<String, TileSource> = HashMap::new();

        for &ifd_id in container.top_ifds() {
            let Some((width, height)) = nonzero_dimensions(container, ifd_id) else {
                continue;
            };
            let desc = container
                .get_string(ifd_id, tags::IMAGE_DESCRIPTION)
                .unwrap_or("")
                .to_ascii_lowercase();

            if let Some(name) = classify_associated_image(&desc) {
                let tile_size = container
                    .get_u32(ifd_id, tags::TILE_WIDTH)
                    .ok()
                    .zip(container.get_u32(ifd_id, tags::TILE_LENGTH).ok());
                if matches!(tile_size, Some((0, _) | (_, 0))) {
                    continue;
                }
                let compression = compression_or_none(container, ifd_id);

                associated_images.insert(
                    name.clone(),
                    AssociatedImage::new(
                        saturating_dimensions((width, height)),
                        SampleType::Uint8,
                        3,
                    ),
                );
                associated_sources.insert(
                    name,
                    associated_source(container, ifd_id, compression, tile_size.is_some()),
                );
                continue;
            }

            if !desc.contains("level=") {
                continue;
            }
            let tile_width = match container.get_u32(ifd_id, tags::TILE_WIDTH) {
                Ok(v) if v > 0 => v,
                _ => continue,
            };
            let tile_height = match container.get_u32(ifd_id, tags::TILE_LENGTH) {
                Ok(v) if v > 0 => v,
                _ => continue,
            };
            pyramid_ifds.push(VentanaPyramidIfdInfo {
                ifd_id,
                width,
                height,
                tile_width,
                tile_height,
                compression: compression_or_none(container, ifd_id),
                jpeg_tables: jpeg_tables(container, ifd_id),
                description: desc,
            });
        }

        if pyramid_ifds.is_empty() {
            return Err(TiffParseError::Structure(
                "Ventana BIF: no tiled pyramid IFDs found".into(),
            ));
        }

        pyramid_ifds.sort_by_key(|ifd| Reverse(level_area(ifd.width, ifd.height)));

        let level0_tile_width = pyramid_ifds[0].tile_width as i64;
        let level0_tile_height = pyramid_ifds[0].tile_height as i64;
        let encode_xml = find_encode_info_xml(container)?;
        let bif = parse_level0_xml(&encode_xml, level0_tile_width, level0_tile_height)?;

        if bif.areas.is_empty() {
            return Err(TiffParseError::Structure(
                "Ventana BIF: no scanned areas found in XML".into(),
            ));
        }

        let level0_dims = ventana_level0_dimensions(&bif, level0_tile_width, level0_tile_height)?;
        let mut levels = Vec::with_capacity(pyramid_ifds.len());
        levels.push(Level {
            dimensions: level0_dims,
            downsample: 1.0,
            tile_layout: ventana_tilemap_layout(&bif, 1, &pyramid_ifds[0].stored_level())?,
        });

        let mut tile_sources = HashMap::with_capacity(pyramid_ifds.len());
        tile_sources.insert(
            TileSourceKey::plane0(0),
            TileSource::TiledIfd {
                ifd_id: pyramid_ifds[0].ifd_id,
                jpeg_tables: pyramid_ifds[0].jpeg_tables.clone(),
                compression: pyramid_ifds[0].compression,
            },
        );

        // Following OpenSlide, reduced levels use the level-0 tilemap so the
        // unstitched overview layout and blank filler are never shown.
        for (level_idx, info) in pyramid_ifds.iter().enumerate().skip(1) {
            let level_idx = u32::try_from(level_idx).map_err(|_| {
                TiffParseError::Structure("Ventana BIF: level index overflows u32".into())
            })?;
            if (info.tile_width, info.tile_height)
                != (pyramid_ifds[0].tile_width, pyramid_ifds[0].tile_height)
            {
                return Err(TiffParseError::Structure(format!(
                    "Ventana BIF: level {level_idx} tile size {}x{} differs from level 0 {}x{}",
                    info.tile_width,
                    info.tile_height,
                    pyramid_ifds[0].tile_width,
                    pyramid_ifds[0].tile_height
                )));
            }
            let downsample = 1u32.checked_shl(level_idx).ok_or_else(|| {
                TiffParseError::Structure(format!(
                    "Ventana BIF: level {level_idx} downsample overflows"
                ))
            })?;
            levels.push(Level {
                dimensions: (
                    level0_dims.0.div_ceil(u64::from(downsample)),
                    level0_dims.1.div_ceil(u64::from(downsample)),
                ),
                downsample: f64::from(downsample),
                tile_layout: ventana_tilemap_layout(&bif, downsample, &info.stored_level())?,
            });
            tile_sources.insert(
                TileSourceKey::plane0(level_idx),
                TileSource::TiledIfdSubtiles {
                    ifd_id: info.ifd_id,
                    jpeg_tables: info.jpeg_tables.clone(),
                    compression: info.compression,
                    subtiles_per_tile: downsample,
                },
            );
        }

        properties.insert("openslide.comment", pyramid_ifds[0].description.as_str());

        SingleSceneTiffLayout {
            lowest_resolution_ifd: pyramid_ifds.last().unwrap().ifd_id,
            property_ifd: pyramid_ifds[0].ifd_id,
            identity_extra_strings: &[],
            axes: AxesShape::default(),
            levels,
            associated_images,
            properties,
            tile_sources,
            associated_sources,
            source_icc_ifds: pyramid_ifds.iter().map(|ifd| ifd.ifd_id),
        }
        .finish(container)
    }
}

struct VentanaPyramidIfdInfo {
    ifd_id: IfdId,
    width: u64,
    height: u64,
    tile_width: u32,
    tile_height: u32,
    compression: Compression,
    jpeg_tables: Option<Vec<u8>>,
    description: String,
}

impl VentanaPyramidIfdInfo {
    fn stored_level(&self) -> VentanaStoredLevel {
        VentanaStoredLevel {
            width: self.width,
            height: self.height,
            tile_width: self.tile_width,
            tile_height: self.tile_height,
        }
    }
}

fn classify_associated_image(desc: &str) -> Option<String> {
    if desc.contains("thumbnail") {
        Some("thumbnail".to_string())
    } else if desc.contains("label image") || desc.contains("label_image") {
        Some("macro".to_string())
    } else {
        None
    }
}
