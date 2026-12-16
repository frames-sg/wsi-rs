use std::borrow::Borrow;

use crate::core::types::{
    Dataset, IccProfileProvenance, SceneId, SeriesId, SourceIccProfile, SourceIccProfileKey,
};
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{optional_tag, IfdId, TiffParseError};

fn source_icc_profile_from_ifds<I>(
    container: &TiffContainer,
    ifds: I,
    scene: usize,
    series: usize,
) -> Result<Option<SourceIccProfile>, TiffParseError>
where
    I: IntoIterator,
    I::Item: Borrow<IfdId>,
{
    // The first profile found and the IFD that holds it.
    let mut found: Option<(IfdId, SourceIccProfile)> = None;

    for ifd in ifds {
        let ifd_id = *ifd.borrow();
        let Some(bytes) = optional_tag(container.get_bytes(ifd_id, tags::ICC_PROFILE))? else {
            continue;
        };

        if let Some((first_ifd, existing)) = &found {
            if existing.bytes != bytes {
                return Err(TiffParseError::Structure(format!(
                    "TIFF source contains multiple different TIFF ICC profiles in one logical series ({first_ifd} vs {ifd_id})"
                )));
            }
            continue;
        }

        let profile = SourceIccProfile {
            key: SourceIccProfileKey {
                scene: SceneId::new(scene),
                series: SeriesId::new(series),
                optical_path: None,
                channel: None,
            },
            bytes: bytes.to_vec(),
            provenance: IccProfileProvenance::TiffTag {
                ifd_id: ifd_id.0,
                tag: tags::ICC_PROFILE,
            },
        };
        found = Some((ifd_id, profile));
    }

    Ok(found.map(|(_, profile)| profile))
}

pub(crate) fn attach_source_icc_profile<I>(
    dataset: &mut Dataset,
    container: &TiffContainer,
    ifds: I,
    scene: usize,
    series: usize,
) -> Result<(), TiffParseError>
where
    I: IntoIterator,
    I::Item: Borrow<IfdId>,
{
    if let Some(profile) = source_icc_profile_from_ifds(container, ifds, scene, series)? {
        dataset.push_source_icc_profile(profile).map_err(|err| {
            TiffParseError::Structure(format!(
                "failed to add TIFF source ICC profile to dataset: {err}"
            ))
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "icc/tests.rs"]
mod tests;
