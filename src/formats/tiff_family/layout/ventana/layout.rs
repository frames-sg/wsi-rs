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

        // Phase 1: Find and parse the iScan element from XMP for vendor properties.
        if let Some(xmp) = find_xmp_string(container) {
            parse_iscan_properties(&xmp, &mut properties);
        }

        // Phase 2: Classify public associated images and the stitched pyramid.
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
                let compression = compression_or_none(container, ifd_id);
                let source = if let (Ok(tile_width), Ok(tile_height)) = (
                    container.get_u32(ifd_id, tags::TILE_WIDTH),
                    container.get_u32(ifd_id, tags::TILE_LENGTH),
                ) {
                    if tile_width == 0 || tile_height == 0 {
                        continue;
                    }
                    tiled_source(container, ifd_id, compression)
                } else {
                    let tables = jpeg_tables(container, ifd_id);
                    lenient_stripped_source(container, ifd_id, compression, tables)
                };

                associated_images.insert(
                    name.clone(),
                    AssociatedImage::new(
                        saturating_dimensions((width, height)),
                        SampleType::Uint8,
                        3,
                    ),
                );
                associated_sources.insert(name, source);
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

        // Phase 3: Find level 0 XML (EncodeInfo) for public level-0 bounds.
        let level0_tile_width = pyramid_ifds[0].tile_width as i64;
        let level0_tile_height = pyramid_ifds[0].tile_height as i64;
        let encode_xml = find_encode_info_xml(container)?;
        let bif = parse_level0_xml(&encode_xml, level0_tile_width, level0_tile_height)?;

        if bif.areas.is_empty() {
            return Err(TiffParseError::Structure(
                "Ventana BIF: no scanned areas found in XML".into(),
            ));
        }

        // Phase 4: Build every level from the XML-driven irregular tile grid.
        let tile_advance_x = bif.tile_advance_x;
        let tile_advance_y = bif.tile_advance_y;
        if !tile_advance_x.is_finite()
            || !tile_advance_y.is_finite()
            || tile_advance_x <= 0.0
            || tile_advance_y <= 0.0
        {
            return Err(TiffParseError::Structure(format!(
                "Ventana: tile advance must be > 0 (got {}x{})",
                tile_advance_x, tile_advance_y
            )));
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

        // OpenSlide paints every reduced level from the level-0 tilemap, one
        // stored-tile subtile per level-0 cell, so the overview directories'
        // unstitched layout and blank filler are never shown.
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
            let dims = ventana_public_level_dimensions(level0_dims, level_idx)?;
            let downsample = 1u32.checked_shl(level_idx).ok_or_else(|| {
                TiffParseError::Structure(format!(
                    "Ventana BIF: level {level_idx} downsample overflows"
                ))
            })?;
            levels.push(Level {
                dimensions: dims,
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

        if let Some(comment) = pyramid_ifds
            .first()
            .map(|info| info.description.as_str())
            .filter(|value| !value.is_empty())
        {
            properties.insert("openslide.comment", comment);
        }

        // Phase 5: Compute dataset ID.
        let property_ifd = pyramid_ifds
            .first()
            .map(|info| info.ifd_id)
            .ok_or_else(|| {
                TiffParseError::Structure("Ventana BIF: no pyramid IFDs found".into())
            })?;
        SingleSceneTiffLayout {
            lowest_resolution_ifd: pyramid_ifds.last().unwrap().ifd_id,
            property_ifd,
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

// ── Tiled IFD discovery ─────────────────────────────────────────────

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
