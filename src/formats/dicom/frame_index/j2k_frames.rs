//! Index fragmented JPEG 2000 Part 1 frames when the Basic Offset Table is empty.
use std::{fs::File, ops::Range, path::Path};

use dicom_dictionary_std::uids;

use super::{model::DicomFragmentRef, raw_little_endian::HeaderWindowReader};
use crate::{ReadControl, WsiError};

pub(super) fn ranges(
    file: &File,
    path: &Path,
    syntax: &str,
    fragments: &[DicomFragmentRef],
    frame_count: u32,
    control: Option<&ReadControl>,
) -> Result<Option<Vec<Range<usize>>>, WsiError> {
    if !matches!(syntax, uids::JPEG2000 | uids::JPEG2000_LOSSLESS)
        || frame_count <= 1
        || fragments.len() <= frame_count as usize
    {
        return Ok(None);
    }
    let file_len = file
        .metadata()
        .map_err(|error| WsiError::io_with_path(path, error))?
        .len();
    let mut input = FragmentReader {
        path,
        fragments,
        index: 0,
        within: 0,
        window: HeaderWindowReader::new(file, path, file_len, control),
    };
    let mut ranges = Vec::new();
    for _ in 0..frame_count {
        crate::core::read_control::check_cancelled_opt(control)?;
        let start = input.index;
        input.frame()?;
        if input.within != 0 && (input.read::<1>()? != [0] || input.within != 0) {
            return Err(input.invalid());
        }
        ranges.push(start..input.index);
    }
    if input.index != fragments.len() {
        return Err(input.invalid());
    }
    Ok(Some(ranges))
}

/// The cursor advances through Item payloads only. Known-length tile parts and
/// marker segments need no payload reads, even when they span several Items.
struct FragmentReader<'a> {
    window: HeaderWindowReader<'a>,
    path: &'a Path,
    fragments: &'a [DicomFragmentRef],
    index: usize,
    within: u32,
}

impl FragmentReader<'_> {
    fn invalid(&self) -> WsiError {
        WsiError::invalid_slide(
            self.path,
            "cannot delimit fragmented JPEG 2000 frames without an offset table",
        )
    }

    fn skip(&mut self, mut bytes: u32) -> Result<(), WsiError> {
        while bytes > 0 {
            let frag = self
                .fragments
                .get(self.index)
                .ok_or_else(|| self.invalid())?;
            let step = bytes.min(frag.len - self.within);
            self.within += step;
            bytes -= step;
            if self.within == frag.len {
                self.index += 1;
                self.within = 0;
            }
        }
        Ok(())
    }

    fn peek_fragment(&mut self, dest: &mut [u8]) -> Result<usize, WsiError> {
        let frag = self
            .fragments
            .get(self.index)
            .ok_or_else(|| self.invalid())?;
        let n = dest.len().min((frag.len - self.within) as usize);
        if n == 0 {
            return Err(self.invalid());
        }
        let offset = frag
            .payload_offset
            .checked_add(u64::from(self.within))
            .ok_or_else(|| self.invalid())?;
        self.window.read_exact_at(offset, &mut dest[..n])?;
        Ok(n)
    }

    fn read<const N: usize>(&mut self) -> Result<[u8; N], WsiError> {
        let mut out = [0; N];
        let mut written = 0;
        while written < N {
            let n = self.peek_fragment(&mut out[written..])?;
            self.skip(n as u32)?;
            written += n;
        }
        Ok(out)
    }

    fn frame(&mut self) -> Result<(), WsiError> {
        if self.read::<2>()? != [0xff, 0x4f] {
            return Err(self.invalid());
        }
        loop {
            if self.read::<1>()? != [0xff] {
                return Err(self.invalid());
            }
            let code = loop {
                let [b] = self.read()?;
                if b != 0xff {
                    break b;
                }
            };
            match code {
                0xd9 => return Ok(()),               // EOC
                0x93 => return self.open_tile_end(), // SOD of an unbounded final tile-part
                0x90 => {
                    // SOT: skip the tile-part by Psot (ISO/IEC 15444-1 A.4.2).
                    if u16::from_be_bytes(self.read()?) != 10 {
                        return Err(self.invalid());
                    }
                    self.skip(2)?;
                    let psot = u32::from_be_bytes(self.read()?);
                    self.skip(2)?;
                    if psot != 0 {
                        if psot < 14 {
                            return Err(self.invalid());
                        }
                        self.skip(psot - 12)?;
                    }
                }
                _ => {
                    let length = u16::from_be_bytes(self.read()?);
                    self.skip(u32::from(
                        length.checked_sub(2).ok_or_else(|| self.invalid())?,
                    ))?;
                }
            }
        }
    }

    fn open_tile_end(&mut self) -> Result<(), WsiError> {
        // Entropy-coded bytes cannot emulate EOC. Skip the entire SOP marker
        // segment so a packet sequence number of FFD9 is not treated as EOC.
        let mut prefix = false;
        let mut sop_bytes = 0;
        let mut block = [0; 4096];
        loop {
            let n = self.peek_fragment(&mut block)?;
            for (i, &byte) in block[..n].iter().enumerate() {
                if sop_bytes > 0 {
                    sop_bytes -= 1;
                    continue;
                }
                if prefix && byte == 0xd9 {
                    return self.skip(i as u32 + 1);
                }
                if prefix && byte == 0x91 {
                    sop_bytes = 4;
                }
                prefix = byte == 0xff;
            }
            self.skip(n as u32)?;
        }
    }
}
