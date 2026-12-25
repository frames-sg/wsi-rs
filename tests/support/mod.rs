#![allow(dead_code)]

use std::io::{Read, Seek, SeekFrom};

use wsi_rs::{EncodedUnit, LevelIdx, PlaneIdx, PlaneSelection, RegionRequest, SceneId, SeriesId};

pub(crate) mod compare;
pub(crate) mod corpus;
pub(crate) mod oracles;

#[cfg(feature = "parity-openslide")]
pub(crate) mod openslide_shim;

#[allow(clippy::too_many_arguments)]
pub(crate) fn region_request(
    scene: usize,
    series: usize,
    level: u32,
    plane: PlaneSelection,
    x: i64,
    y: i64,
    w: u32,
    h: u32,
) -> RegionRequest {
    RegionRequest::new(
        SceneId::new(scene),
        SeriesId::new(series),
        LevelIdx::new(level),
        (x, y),
        (w, h),
    )
    .with_plane(PlaneIdx::new(plane))
}

pub(crate) fn assemble_from_file(unit: &EncodedUnit) -> Vec<u8> {
    let mut file = std::fs::File::open(unit.path()).expect("open located slide file");
    let segments: Vec<Vec<u8>> = unit
        .segments()
        .iter()
        .map(|segment| {
            let mut bytes = vec![0; segment.length as usize];
            file.seek(SeekFrom::Start(segment.offset)).unwrap();
            file.read_exact(&mut bytes).unwrap();
            bytes
        })
        .collect();
    unit.assemble(segments.iter().map(Vec::as_slice))
        .expect("assemble located segments")
}
