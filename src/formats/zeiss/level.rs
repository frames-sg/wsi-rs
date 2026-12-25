use super::slide::checked_subblock;
use super::*;

impl ZeissSlide {
    pub(super) fn supported_candidate_subblocks(
        &self,
        candidate_indices: &[usize],
    ) -> Result<Vec<DirectorySubBlockInfo>, WsiError> {
        let czi = self.czi.lock().unwrap_or_else(|e| e.into_inner());
        let mut selected = Vec::with_capacity(candidate_indices.len());
        for &index in candidate_indices {
            let info = checked_subblock(&czi, index)?;
            if !info.compression.is_wsi_supported() {
                return Err(WsiError::UnsupportedFormat(format!(
                    "Zeiss subblock {index} uses unsupported compression {}",
                    info.compression
                )));
            }
            selected.push(info.clone());
        }
        Ok(selected)
    }

    /// Whole-level reference for tile reads, composed without the per-tile subblock map.
    #[cfg(test)]
    pub(super) fn scene_level_image(
        &self,
        scene: usize,
        level: usize,
    ) -> Result<CpuTile, WsiError> {
        let candidate_indices = self
            .canvas_level_subblocks
            .get(level)
            .map_or(&[][..], Vec::as_slice);
        let subblocks = self.supported_candidate_subblocks(candidate_indices)?;
        let (_, _, level_ref) = self.dataset.level(
            SceneId::new(scene),
            SeriesId::new(0),
            LevelIdx::new(u32::try_from(level).unwrap_or(u32::MAX)),
        )?;
        self.compose_subblocks_with_sources(
            &subblocks,
            (level_ref.dimensions.0 as u32, level_ref.dimensions.1 as u32),
            (0, 0),
            super::metadata::level_ratio(level_ref),
            None,
        )
    }
}
