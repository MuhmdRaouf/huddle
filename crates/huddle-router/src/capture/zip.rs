//! Packing of stored text parts: zlib at level 6 for a part of 256 bytes or more, kept only when
//! it is smaller than the plain bytes.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

/// The shortest part worth packing.
const MIN_PACKED: usize = 256;

/// The bytes to store for a plain part and whether they are packed. A part below 256 bytes, or
/// one the packed form does not shrink, is stored plain.
pub fn pack(plain: &[u8]) -> (Vec<u8>, bool) {
    if plain.len() < MIN_PACKED {
        return (plain.to_vec(), false);
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    let packed = match encoder.write_all(plain).and_then(|()| encoder.finish()) {
        Ok(packed) if packed.len() < plain.len() => packed,
        _ => return (plain.to_vec(), false),
    };
    (packed, true)
}

/// The plain text of a stored part. A packed part inflates to exactly `raw_len` bytes; the read
/// stops one byte past it, so a corrupt part cannot grow without bound. None when a packed part
/// is corrupt or its length differs from `raw_len`.
pub fn unpack(body: &[u8], z: bool, raw_len: u64) -> Option<Vec<u8>> {
    if !z {
        return Some(body.to_vec());
    }
    let plain = inflate(body, raw_len.checked_add(1)?)?;
    (plain.len() as u64 == raw_len).then_some(plain)
}

/// The first `limit` bytes of the plain text of a packed part of `raw_len` bytes, or all of it
/// when it is shorter. Never inflates past `limit`. None when the part is corrupt or ends before
/// the bytes asked for.
pub fn unpack_prefix(body: &[u8], raw_len: u64, limit: usize) -> Option<Vec<u8>> {
    let want = raw_len.min(limit as u64);
    let plain = inflate(body, want)?;
    (plain.len() as u64 == want).then_some(plain)
}

fn inflate(body: &[u8], at_most: u64) -> Option<Vec<u8>> {
    let mut plain = Vec::new();
    ZlibDecoder::new(body)
        .take(at_most)
        .read_to_end(&mut plain)
        .ok()?;
    Some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prose(len: usize) -> Vec<u8> {
        b"fn main() { println!(\"a line of code and prose\"); }\n"
            .iter()
            .copied()
            .cycle()
            .take(len)
            .collect()
    }

    #[test]
    fn x115_a_part_over_256_bytes_round_trips() {
        let plain = prose(4096);
        let (stored, z) = pack(&plain);
        assert!(z && stored.len() < plain.len());
        assert_eq!(unpack(&stored, z, plain.len() as u64), Some(plain));
    }

    #[test]
    fn x115_a_short_part_is_stored_plain() {
        let plain = prose(255);
        assert_eq!(pack(&plain), (plain.clone(), false));
        assert_eq!(unpack(&plain, false, 255), Some(plain));
    }

    #[test]
    fn x115_an_incompressible_part_is_stored_plain() {
        // A SHA-256 chain: no repeats for zlib to find.
        let mut plain = Vec::new();
        let mut block = [7u8; 32];
        while plain.len() < 1024 {
            block =
                <[u8; 32]>::try_from(ring::digest::digest(&ring::digest::SHA256, &block).as_ref())
                    .unwrap_or([0; 32]);
            plain.extend_from_slice(&block);
        }
        assert_eq!(pack(&plain), (plain, false));
    }

    #[test]
    fn x115_a_corrupt_part_unpacks_to_none() {
        let plain = prose(4096);
        let (mut stored, _) = pack(&plain);
        let mid = stored.len() / 2;
        stored[mid] ^= 0xff;
        stored.truncate(stored.len() - 3);
        assert_eq!(unpack(&stored, true, plain.len() as u64), None);
    }

    #[test]
    fn x115_a_wrong_raw_len_unpacks_to_none() {
        let plain = prose(4096);
        let (stored, _) = pack(&plain);
        assert_eq!(unpack(&stored, true, 4095), None);
        assert_eq!(unpack(&stored, true, 4097), None);
    }

    #[test]
    fn x115_a_prefix_inflates_only_the_bytes_asked_for() {
        let plain = prose(100_000);
        let (stored, _) = pack(&plain);
        assert_eq!(
            unpack_prefix(&stored, 100_000, 1000),
            Some(plain[..1000].to_vec())
        );
        assert_eq!(unpack_prefix(&stored, 100_000, 200_000), Some(plain));
    }
}
