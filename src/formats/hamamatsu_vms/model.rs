use super::*;

pub(super) struct VmsSlide {
    pub(super) dataset: Dataset,
    pub(super) source_dependencies: Vec<PathBuf>,
    pub(super) levels: Vec<VmsLevel>,
    pub(super) associated_files: HashMap<String, VmsAssociatedFile>,
    pub(super) associated_cache: AssociatedImageCache,
    pub(super) encoded_unit_bytes: u64,
}

pub(super) struct VmsAssociatedFile {
    pub(super) path: PathBuf,
    /// Recorded at open. Reads refuse a file that no longer matches.
    pub(super) identity: FileIdentity,
}

#[derive(Clone)]
pub(super) struct VmsLevel {
    pub(super) scale_denom: u32,
    pub(super) jpegs: Vec<Arc<VmsJpeg>>,
    pub(super) jpegs_across: u32,
    pub(super) base_tiles_across: u32,
    pub(super) base_tiles_down: u32,
}

pub(super) struct VmsJpeg {
    pub(super) path: Arc<Path>,
    pub(super) codec: EncodedCodec,
    /// Indexed by tile shape (interior, right edge, bottom edge, corner) and built
    /// on first use.
    pub(super) tile_prefixes: [OnceLock<Arc<[u8]>>; 4],
    /// Sequential cursor used only while extending the lazy restart-marker index.
    pub(super) file: Mutex<File>,
    /// Positional payload reads stay independent so warm-index readers can run concurrently.
    pub(super) payload_file: crate::core::positioned_file::PositionedFile,
    pub(super) header: Vec<u8>,
    pub(super) sof_dimensions_offset: usize,
    pub(super) file_len: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) tile_width: u32,
    pub(super) tile_height: u32,
    pub(super) tiles_across: u32,
    pub(super) tiles_down: u32,
    pub(super) mcu_starts: Mutex<Vec<Option<u64>>>,
    pub(super) unreliable_mcu_starts: Vec<Option<u64>>,
    pub(super) decoded_tile_cache: Mutex<PrivateCache<(usize, u32), Arc<CpuTile>>>,
    pub(super) comment: Option<String>,
    pub(super) encoded_unit_bytes: u64,
}

impl VmsLevel {
    pub(super) fn new(
        path: &Path,
        jpegs: Vec<Arc<VmsJpeg>>,
        jpegs_across: u32,
    ) -> Result<Self, WsiError> {
        let first = jpegs
            .first()
            .ok_or_else(|| WsiError::invalid_slide(path, "VMS level has no JPEG shards"))?
            .clone();
        Ok(Self {
            scale_denom: 1,
            jpegs,
            jpegs_across,
            base_tiles_across: first.tiles_across,
            base_tiles_down: first.tiles_down,
        })
    }
}
