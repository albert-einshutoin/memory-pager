//! One bounded zstd frame per logical page. Equal lengths denote raw bytes.
use super::{Error, Result, io_at};

pub(super) fn encode(
    encoder: &mut zstd::bulk::Compressor<'_>,
    raw: &[u8],
    stride: usize,
) -> Result<Vec<u8>> {
    let mut delta;
    let input = if stride > 0 {
        if raw.is_empty() || !raw.len().is_multiple_of(stride) {
            return Err(Error::Invalid("incomplete vector rows".into()));
        }
        // Neighboring vector rows tend to share signs and magnitudes.
        // Restart at each page so pages can be scored independently.
        delta = raw.to_vec();
        for (dst, &prev) in delta[stride..].iter_mut().zip(raw) {
            *dst ^= prev;
        }
        &delta[..]
    } else {
        raw
    };
    let stored = encoder
        .compress(input)
        .map_err(io_at("archive index compression"))?;
    if stored.len() < raw.len() {
        Ok(stored)
    } else {
        Ok(raw.to_vec())
    }
}

pub(super) fn decode(src: &[u8], dst: &mut [u8], stride: usize) -> std::io::Result<()> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid archive index frame",
        )
    };
    if stride > 0 && (dst.is_empty() || !dst.len().is_multiple_of(stride)) {
        return Err(invalid());
    }
    if src.len() == dst.len() {
        dst.copy_from_slice(src);
        return Ok(());
    }
    if src.len() > dst.len()
        || zstd::zstd_safe::find_frame_compressed_size(src) != Ok(src.len())
        || zstd::zstd_safe::get_frame_content_size(src).ok().flatten() != Some(dst.len() as u64)
        || zstd::bulk::decompress_to_buffer(src, dst)? != dst.len()
    {
        return Err(invalid());
    }
    if stride > 0 {
        let mut rows = dst.chunks_exact_mut(stride);
        let mut prior = rows.next().ok_or_else(invalid)?;
        for row in rows {
            for (b, &a) in row.iter_mut().zip(prior.iter()) {
                *b ^= a;
            }
            prior = row;
        }
    }
    Ok(())
}

pub(super) fn length(size: usize) -> Result<[u8; 4]> {
    Ok(u32::try_from(size)
        .map_err(|_| Error::Invalid("oversized index page".into()))?
        .to_le_bytes())
}

#[test]
fn round_trip_raw_and_compressed_pages() {
    let mut encoder = zstd::bulk::Compressor::new(1).unwrap();
    for stride in [0, 1, 64, 96, 256] {
        let raw: Vec<u8> = (0..251).cycle().take(30_720).collect();
        let mut frame = encode(&mut encoder, &raw, stride).unwrap();
        assert!(frame.len() < raw.len());
        let mut dst = vec![0; raw.len()];
        decode(&frame, &mut dst, stride).unwrap();
        assert!(dst == raw, "stride {stride}");
        assert!(decode(&frame[1..], &mut dst, stride).is_err());
        assert!(decode(&frame, &mut dst[1..], stride).is_err());
        frame.push(0);
        assert!(decode(&frame, &mut dst, stride).is_err());
    }
    let raw = [0, 42, 2, 3];
    assert!(encode(&mut encoder, &raw, 3).is_err());
    assert!(decode(&raw, &mut [0; 4], 3).is_err());
    let frame = encode(&mut encoder, &raw, 1).unwrap();
    assert_eq!(frame, raw);
    let mut dst = [0; 4];
    decode(&frame, &mut dst, 1).unwrap();
    assert_eq!(dst, raw);
}
