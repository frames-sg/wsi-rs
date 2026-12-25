use super::*;

pub(super) fn looks_like_zvi(compound: &mut CompoundFile<File>) -> bool {
    compound.is_stream("/Image/Tags/Contents")
        && compound
            .walk()
            .any(|entry| entry.is_stream() && item_contents_index(&entry_path(&entry)).is_some())
}

pub(super) fn compound_stream_paths_with_budget(
    compound: &CompoundFile<File>,
    budget: &OpenBudget,
) -> Result<Vec<String>, WsiError> {
    let mut paths = Vec::new();
    for entry in compound.walk().filter(|entry| entry.is_stream()) {
        if paths.len() == MAX_ZVI_STREAMS {
            return Err(WsiError::DisplayConversion(format!(
                "ZVI compound file exceeds the {MAX_ZVI_STREAMS}-stream safety limit"
            )));
        }
        let path = entry_path(&entry);
        let retained_bytes = u64::try_from(std::mem::size_of::<String>())
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(path.len()).unwrap_or(u64::MAX));
        budget.retain_index(retained_bytes)?;
        paths.try_reserve(1).map_err(|_| WsiError::ResourceLimit {
            resource: "ZVI compound stream index",
            requested: retained_bytes,
            limit: budget.limits().tile_index_bytes(),
        })?;
        paths.push(path);
    }
    paths.sort();
    Ok(paths)
}

fn entry_path(entry: &cfb::Entry) -> String {
    entry.path().to_string_lossy().replace('\\', "/")
}

pub(super) fn item_contents_index(path: &str) -> Option<i32> {
    let rest = path.strip_prefix("/Image/Item(")?;
    let (index, suffix) = rest.split_once(')')?;
    (suffix == "/Contents")
        .then(|| index.parse::<i32>().ok())
        .flatten()
}

/// Also returns the length of the whole stream.
pub(super) fn read_stream_prefix_with_budget(
    compound: &mut CompoundFile<File>,
    path: &str,
    structural_limit: usize,
    label: &'static str,
    budget: &OpenBudget,
) -> Result<(Vec<u8>, u64), WsiError> {
    let (mut stream, stream_len) = open_measured_stream(compound, path)?;
    let requested = stream_len.min(u64::try_from(structural_limit).unwrap_or(u64::MAX));
    budget.check_metadata_value(requested)?;
    let requested_usize = usize::try_from(requested).map_err(|_| WsiError::ResourceLimit {
        resource: label,
        requested,
        limit: budget.limits().metadata_value_bytes(),
    })?;
    let mut data = reserved_vec(
        requested_usize,
        label,
        requested,
        budget.limits().metadata_value_bytes(),
    )?;
    data.resize(requested_usize, 0);
    stream.read_exact(&mut data)?;
    Ok((data, stream_len))
}

pub(super) fn read_stream_bounded_with_budget(
    compound: &mut CompoundFile<File>,
    path: &str,
    structural_limit: u64,
    label: &str,
    budget: &OpenBudget,
) -> Result<Vec<u8>, WsiError> {
    let limit = structural_limit.min(budget.limits().metadata_value_bytes());
    let (stream, declared_len) =
        open_stream_within(compound, path, limit, "individual metadata value")?;
    budget.retain_metadata(declared_len)?;
    Ok(crate::core::limits::read_to_end_bounded(
        stream, limit, label,
    )?)
}

pub(super) fn read_stream_declared_bounded(
    compound: &mut CompoundFile<File>,
    path: &str,
    limit: u64,
    label: &str,
    resource: &'static str,
) -> Result<Vec<u8>, WsiError> {
    let (stream, _) = open_stream_within(compound, path, limit, resource)?;
    Ok(crate::core::limits::read_to_end_bounded(
        stream, limit, label,
    )?)
}

fn open_stream_within(
    compound: &mut CompoundFile<File>,
    path: &str,
    limit: u64,
    resource: &'static str,
) -> Result<(cfb::Stream<File>, u64), WsiError> {
    let (stream, declared_len) = open_measured_stream(compound, path)?;
    ensure_within(resource, declared_len, limit)?;
    Ok((stream, declared_len))
}

/// Returns the stream, rewound to its start, and its declared length.
fn open_measured_stream(
    compound: &mut CompoundFile<File>,
    path: &str,
) -> Result<(cfb::Stream<File>, u64), WsiError> {
    let mut stream = compound.open_stream(path)?;
    let declared_len = stream.seek(SeekFrom::End(0))?;
    stream.seek(SeekFrom::Start(0))?;
    Ok((stream, declared_len))
}
