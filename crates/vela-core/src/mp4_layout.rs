//! Check top-level box extents only. Codec and sample parsing belong to FFmpeg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Other,
    Invalid,
    Initialization,
    Fragment,
    Complete,
    OpenEnded,
}

pub fn recognizable(header: &[u8]) -> bool {
    matches!(
        header.get(4..8),
        Some(
            b"ftyp"
                | b"styp"
                | b"moof"
                | b"sidx"
                | b"moov"
                | b"mdat"
                | b"free"
                | b"wide"
                | b"emsg"
                | b"prft"
                | b"pdin"
                | b"skip"
        )
    )
}

pub fn inspect_bytes(data: &[u8]) -> Layout {
    let result: Result<_, std::convert::Infallible> = inspect(data.len() as u64, |at, buf| {
        let start = at as usize;
        buf.copy_from_slice(&data[start..start + buf.len()]);
        Ok(())
    });
    match result {
        Ok(layout) => layout,
        Err(never) => match never {},
    }
}

/// The reader is only asked for headers within the input, never for a box body.
pub fn inspect<E>(
    len: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
) -> Result<Layout, E> {
    let mut offset = 0;
    let (mut movie, mut fragment, mut data, mut pending, mut open) =
        (false, false, false, false, false);
    while offset < len {
        let left = len - offset;
        if left < 8 {
            return Ok(if offset == 0 {
                Layout::Other
            } else {
                Layout::Invalid
            });
        }
        let mut header = [0; 8];
        read(offset, &mut header)?;
        if offset == 0 && !recognizable(&header) {
            return Ok(Layout::Other);
        }
        let [a, b, c, d, _, _, _, _] = header;
        let size = u32::from_be_bytes([a, b, c, d]);
        let (extent, prefix) = match size {
            0 => (left, 8),
            1 if left >= 16 => {
                let mut large = [0; 8];
                read(offset + 8, &mut large)?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        if extent < prefix || extent > left {
            return Ok(Layout::Invalid);
        }
        match &header[4..] {
            b"moov" if extent > prefix && !fragment => movie = true,
            b"moof" if extent > prefix && !pending => {
                fragment = true;
                pending = true;
            }
            b"mdat" if extent > prefix => {
                data = true;
                pending = false;
                open = size == 0;
            }
            b"moov" | b"mdat" | b"moof" => return Ok(Layout::Invalid),
            _ => {}
        }
        offset += extent;
    }
    Ok(match (movie, fragment, data, pending) {
        (_, _, _, true) => Layout::Invalid,
        (true, false, false, false) => Layout::Initialization,
        (false, true, true, false) => Layout::Fragment,
        (true, _, true, false) if open => Layout::OpenEnded,
        (true, _, true, false) => Layout::Complete,
        _ => Layout::Invalid,
    })
}
