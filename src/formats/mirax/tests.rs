use super::*;
use crate::core::cache::CacheConfig;
use std::io::Write;

impl MiraxSlide {
    pub(super) fn parse(path: &Path) -> Result<Self, WsiError> {
        Self::parse_with_cache_config(path, CacheConfig::deterministic())
    }

    pub(super) fn parse_with_cache_config(
        path: &Path,
        cache_config: CacheConfig,
    ) -> Result<Self, WsiError> {
        Self::parse_with_config(
            path,
            BackendOpenConfig::new(cache_config, crate::SlideLimits::default()),
        )
    }
}

mod backend;
mod errors;
pub(super) mod fixtures;
mod locations;
mod parser;

#[cfg(unix)]
#[test]
fn record_read_does_not_move_another_readers_shared_file_position() {
    let fixture = fixtures::MiraxFixture::complete();
    let file = File::open(&fixture.data_path).unwrap();
    let mut other = file.try_clone().unwrap();
    let file = crate::core::positioned_file::PositionedFile::new(file);
    let record = MiraxRecord {
        path: fixture.data_path.as_path().into(),
        offset: 128,
        len: 16,
    };
    let expected = std::fs::read(&fixture.data_path).unwrap();
    let ready = std::sync::Barrier::new(2);
    let finished = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            other.seek(SeekFrom::Start(0)).unwrap();
            ready.wait();
            finished.wait();
            let mut actual = [0; 16];
            other.read_exact(&mut actual).unwrap();
            actual
        });
        ready.wait();
        let actual = helpers::read_record_bytes(&file, &record, 1024).unwrap();
        finished.wait();
        assert_eq!(actual, expected[128..144]);
        assert_eq!(reader.join().unwrap(), expected[..16]);
    });
}

#[test]
fn truncated_quickhash_range_returns_contextual_unexpected_eof_without_prefix_hash() {
    let mut source = tempfile::NamedTempFile::new().expect("temporary MIRAX data file");
    source.write_all(b"abcd").expect("write MIRAX data");
    source.flush().expect("flush MIRAX data");
    let mut files = HashMap::new();
    let mut quickhash = Quickhash1::new();

    let error =
        helpers::quickhash_file_part_cached(&mut quickhash, &mut files, source.path(), 2, 4)
            .expect_err("declared MIRAX range past EOF must not produce a prefix hash");

    let WsiError::IoWithPath { source: io, path } = error else {
        panic!("expected contextual I/O error, got {error:?}");
    };
    assert_eq!(io.kind(), std::io::ErrorKind::UnexpectedEof);
    assert_eq!(path, source.path());
    assert!(io.to_string().contains("offset 2"), "{io}");
    assert!(io.to_string().contains("4 bytes"), "{io}");
    assert_eq!(
        quickhash.finish(),
        Quickhash1::new().finish(),
        "failed range must not commit a prefix into the dataset hash"
    );
}
