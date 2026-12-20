#![expect(
  clippy::cast_possible_truncation,
  reason = "Test fixtures intentionally use bounded narrowing and byte wrapping."
)]

use super::*;
use crate::codecs::nintendo::n3ds::container::cfa::N3dsCfa;
use crate::codecs::nintendo::n3ds::container::cxi::N3dsCxi;
use crate::codecs::{Codec, DecodedArtifact};

const UNIT: usize = 0x200;
const PADDING_BYTE: u8 = 0xDD;

/// A deterministic byte pattern: byte `i` is `seed + i * (seed | 1)`, mod 256.
fn pattern(seed: u8, size: usize) -> Vec<u8> {
  (0..size)
    .map(|offset| seed.wrapping_add((offset as u8).wrapping_mul(seed | 1)))
    .collect()
}

fn write_u32(image: &mut [u8], offset: usize, value: u32) {
  image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_region(image: &mut [u8], base: usize, offset_units: u32, size_units: u32) {
  write_u32(image, base, offset_units);
  write_u32(image, base + 4, size_units);
}

/// A cleartext NCCH image with four regions and four uniform gaps:
///
/// ```text
/// 0x0200 .. 0x0400   gap (0xDD)
/// 0x0400 .. 0x0800   plain region   (2 units)
/// 0x0800 .. 0x0A00   gap (0xDD)
/// 0x0A00 .. 0x0C00   logo region    (1 unit)
/// 0x0C00 .. 0x1400   ExeFS          (4 units)
/// 0x1400 .. 0x1600   gap (0xDD)
/// 0x1600 .. 0x1A00   RomFS          (2 units)
/// 0x1A00 .. 0x1C00   gap (0xDD)
/// ```
fn image(no_crypto: bool) -> Vec<u8> {
  const IMAGE_LEN: usize = 0x1C00;

  let mut image = vec![0u8; IMAGE_LEN];
  image[0x100..0x104].copy_from_slice(NCCH_MAGIC);
  write_u32(&mut image, 0x104, (IMAGE_LEN / UNIT) as u32);
  write_region(&mut image, PLAIN_OFFSET, 2, 2);
  write_region(&mut image, LOGO_OFFSET, 5, 1);
  write_region(&mut image, EXEFS_OFFSET, 6, 4);
  write_region(&mut image, ROMFS_OFFSET, 11, 2);
  write_u32(&mut image, EXEFS_HASH_REGION_SIZE, 1);
  write_u32(&mut image, ROMFS_HASH_REGION_SIZE, 1);
  image[0x188] = 0; // media unit flag 0: 0x200-byte units
  image[0x18F] = if no_crypto { 0x04 } else { 0 };

  image[0x200..0x400].fill(PADDING_BYTE);
  image[0x400..0x800].copy_from_slice(&pattern(0x11, 2 * UNIT));
  image[0x800..0xA00].fill(PADDING_BYTE);
  image[0xA00..0xC00].copy_from_slice(&pattern(0x22, UNIT));
  image[0xC00..0x1400].copy_from_slice(&pattern(0x33, 4 * UNIT));
  image[0x1400..0x1600].fill(PADDING_BYTE);
  image[0x1600..0x1A00].copy_from_slice(&pattern(0x44, 2 * UNIT));
  image[0x1A00..0x1C00].fill(PADDING_BYTE);

  // The region hashes a cleartext image records, so a rebuild is an identity.
  let logo_hash = digest(&image[0xA00..0xC00]);
  let exefs_hash = digest(&image[0xC00..0xE00]);
  let romfs_hash = digest(&image[0x1600..0x1800]);
  image[0x130..0x150].copy_from_slice(&logo_hash);
  image[0x1C0..0x1E0].copy_from_slice(&exefs_hash);
  image[0x1E0..0x200].copy_from_slice(&romfs_hash);

  image
}

/// A cleartext NCCH image with no unclaimed intervals at all:
///
/// ```text
/// 0x0200 .. 0x0600   plain region   (2 units)
/// 0x0600 .. 0x0800   logo region    (1 unit)
/// 0x0800 .. 0x1000   ExeFS          (4 units)
/// 0x1000 .. 0x1400   RomFS          (2 units)
/// ```
fn packed_image(no_crypto: bool) -> Vec<u8> {
  const IMAGE_LEN: usize = 0x1400;

  let mut image = vec![0u8; IMAGE_LEN];
  image[0x100..0x104].copy_from_slice(NCCH_MAGIC);
  write_u32(&mut image, 0x104, (IMAGE_LEN / UNIT) as u32);
  write_region(&mut image, PLAIN_OFFSET, 1, 2);
  write_region(&mut image, LOGO_OFFSET, 3, 1);
  write_region(&mut image, EXEFS_OFFSET, 4, 4);
  write_region(&mut image, ROMFS_OFFSET, 8, 2);
  write_u32(&mut image, EXEFS_HASH_REGION_SIZE, 1);
  write_u32(&mut image, ROMFS_HASH_REGION_SIZE, 1);
  image[0x188] = 0; // media unit flag 0: 0x200-byte units
  image[0x18F] = if no_crypto { 0x04 } else { 0 };

  image[0x200..0x600].copy_from_slice(&pattern(0x11, 2 * UNIT));
  image[0x600..0x800].copy_from_slice(&pattern(0x22, UNIT));
  image[0x800..0x1000].copy_from_slice(&pattern(0x33, 4 * UNIT));
  image[0x1000..0x1400].copy_from_slice(&pattern(0x44, 2 * UNIT));

  let logo_hash = digest(&image[0x600..0x800]);
  let exefs_hash = digest(&image[0x800..0xA00]);
  let romfs_hash = digest(&image[0x1000..0x1200]);
  image[0x130..0x150].copy_from_slice(&logo_hash);
  image[0x1C0..0x1E0].copy_from_slice(&exefs_hash);
  image[0x1E0..0x200].copy_from_slice(&romfs_hash);

  image
}

fn codec_for(image: &[u8]) -> &'static dyn Codec {
  if u32_le(image, EXHEADER_SIZE_OFFSET).unwrap() > 0 {
    &N3dsCxi
  } else {
    &N3dsCfa
  }
}

fn decode(image: &[u8]) -> Vec<DecodedArtifact> {
  codec_for(image).decode(image, None).unwrap()
}

fn encode(image: &[u8], artifacts: &[DecodedArtifact]) -> Vec<u8> {
  codec_for(image)
    .encode(image.to_vec(), artifacts, None)
    .unwrap()
}

fn replace(artifacts: &mut [DecodedArtifact], name: &str, data: Vec<u8>) {
  artifacts
    .iter_mut()
    .find(|artifact| artifact.name == name)
    .unwrap()
    .data = data;
}

#[test]
fn decodes_content_without_metadata_or_padding() {
  let source = image(true);
  let artifacts = decode(&source);
  let names: Vec<_> = artifacts
    .iter()
    .map(|artifact| artifact.name.as_str())
    .collect();
  assert_eq!(
    names,
    [
      "plain_region.bin",
      "logo_region.bin",
      "exefs.bin",
      "romfs.bin"
    ]
  );
  assert_eq!(artifacts[0].data, source[0x400..0x800]);
  assert_eq!(artifacts[3].data, source[0x1600..0x1A00]);
}

#[test]
fn round_trips_uniform_and_nonuniform_padding() {
  for mut source in [
    image(true),
    packed_image(true),
  ] {
    if source.len() == 0x1C00 {
      for (index, byte) in source[0x200..0x400].iter_mut().enumerate() {
        *byte = index as u8;
      }
      for (index, byte) in source[0x1400..0x1600].iter_mut().enumerate() {
        *byte = 0xA5u8.wrapping_add(index as u8);
      }
    }
    assert_eq!(encode(&source, &decode(&source)), source);
  }
}

#[test]
fn grows_and_shrinks_regions_and_updates_hashes() {
  let source = image(true);
  let mut artifacts = decode(&source);
  replace(&mut artifacts, "exefs.bin", pattern(0x99, 5 * UNIT));
  replace(&mut artifacts, "romfs.bin", pattern(0x55, UNIT));
  let rebuilt = encode(&source, &artifacts);
  let decoded = decode(&rebuilt);
  assert_eq!(decoded[2].data, artifacts[2].data);
  assert_eq!(decoded[3].data, artifacts[3].data);
  assert_eq!(&rebuilt[..0x100], &source[..0x100]);
  let exefs_offset = u32_le(&rebuilt, EXEFS_OFFSET).unwrap() as usize * UNIT;
  assert_eq!(
    &rebuilt[0x1C0..0x1E0],
    &digest(&rebuilt[exefs_offset..exefs_offset + UNIT])
  );
  assert_eq!(encode(&rebuilt, &decoded), rebuilt);
}

#[test]
fn encrypted_regions_must_remain_unchanged() {
  let source = image(false);
  let mut artifacts = decode(&source);
  assert_eq!(encode(&source, &artifacts), source);
  artifacts
    .iter_mut()
    .find(|artifact| artifact.name == "exefs.bin")
    .unwrap()
    .data[0] ^= 0xFF;
  assert!(codec_for(&source).encode(source, &artifacts, None).is_err());
}

#[test]
fn rejects_missing_extra_and_pristine_without_header() {
  let source = image(true);
  let artifacts = decode(&source);
  assert!(
    codec_for(&source)
      .encode(source.clone(), &artifacts[..3], None)
      .is_err()
  );
  let mut extra = decode(&source);
  extra.push(DecodedArtifact {
    name: "padding0.bin".to_owned(),
    data: vec![0],
  });
  assert!(codec_for(&source).encode(source, &extra, None).is_err());
  assert!(N3dsCfa.encode(Vec::new(), &artifacts, None).is_err());
}
