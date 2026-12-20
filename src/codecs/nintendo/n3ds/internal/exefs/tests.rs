#![expect(
  clippy::cast_possible_truncation,
  reason = "Synthetic file sizes fit the header"
)]

use super::*;
use crate::codecs::common::hash::sha256;
use crate::codecs::{Codec, CodecHandlingConfidence, DecodedArtifact};

fn file_bytes(seed: u8, size: usize) -> Vec<u8> {
  (0..size).map(|i| seed.wrapping_add(i as u8)).collect()
}

fn build(files: &[(&str, usize)]) -> Vec<u8> {
  let mut header = [0u8; HEADER_SIZE];
  let mut body = Vec::new();
  for (index, (name, size)) in files.iter().enumerate() {
    let offset = body.len() as u32;
    let bytes = file_bytes(index as u8 + 1, *size);
    header[index * FILE_HEADER_SIZE..index * FILE_HEADER_SIZE + 8]
      .copy_from_slice(&canonical_name(name));
    header[index * FILE_HEADER_SIZE + 0x8..index * FILE_HEADER_SIZE + 0xC]
      .copy_from_slice(&offset.to_le_bytes());
    header[index * FILE_HEADER_SIZE + 0xC..index * FILE_HEADER_SIZE + 0x10]
      .copy_from_slice(&(*size as u32).to_le_bytes());
    header[hash_slot(index)..hash_slot(index) + HASH_SIZE].copy_from_slice(&sha256(&bytes));
    body.extend_from_slice(&bytes);
    body.resize(body.len().next_multiple_of(FILE_ALIGN as usize), 0);
  }
  let mut image = header.to_vec();
  image.extend_from_slice(&body);
  image
}

#[test]
fn detects_valid_and_foreign_images() {
  let image = build(&[
    ("icon", 0x100),
    (".code", 0x400),
  ]);
  assert_eq!(
    N3dsExeFs.can_handle(&image).unwrap(),
    CodecHandlingConfidence::Certain
  );
  for foreign in [
    Vec::new(),
    vec![0; HEADER_SIZE],
    vec![0xFF; 0x400],
  ] {
    assert_eq!(
      N3dsExeFs.can_handle(&foreign).unwrap(),
      CodecHandlingConfidence::No
    );
  }
}

#[test]
fn decodes_files_and_round_trips() {
  for image in [
    build(&[("icon", 0x100)]),
    build(&[
      ("icon", 0x100),
      ("banner", 0x240),
      (".code", 0x1234),
    ]),
  ] {
    let artifacts = N3dsExeFs.decode(&image, None).unwrap();
    assert_eq!(artifacts.len(), parse_file_headers(&image).unwrap().0.len());
    assert_eq!(artifacts[0].name, "icon");
    assert_eq!(artifacts[0].data, file_bytes(1, 0x100));
    assert_eq!(
      N3dsExeFs.encode(image.clone(), &artifacts, None).unwrap(),
      image
    );
  }
}

#[test]
fn preserves_reserved_padding_and_trailing_bytes() {
  let mut image = build(&[
    ("icon", 0x100),
    (".code", 0x400),
  ]);
  image[RESERVED_OFFSET] = 0xA5;
  image[HEADER_SIZE + 0x100] = 0xB6;
  image.extend_from_slice(&[0xC7, 0, 0]);
  let artifacts = N3dsExeFs.decode(&image, None).unwrap();
  assert_eq!(
    N3dsExeFs.encode(image.clone(), &artifacts, None).unwrap(),
    image
  );
}

#[test]
fn recomputes_layout_and_hashes_after_size_changes() {
  let image = build(&[
    ("icon", 0x100),
    (".code", 0x400),
  ]);
  let mut artifacts = N3dsExeFs.decode(&image, None).unwrap();
  artifacts[0].data = vec![0xA5; 0x801];
  artifacts[1].data.truncate(0x80);
  let rebuilt = N3dsExeFs.encode(image, &artifacts, None).unwrap();
  let (files, _) = parse_file_headers(&rebuilt).unwrap();
  assert_eq!(files[1].offset % FILE_ALIGN, 0);
  assert!(files[1].offset >= 0x801);
  assert_eq!(
    rebuilt[hash_slot(0)..hash_slot(0) + HASH_SIZE],
    sha256(&artifacts[0].data)
  );
  let decoded = N3dsExeFs.decode(&rebuilt, None).unwrap();
  assert_eq!(decoded[0].data, artifacts[0].data);
  assert_eq!(decoded[1].data, artifacts[1].data);
}

#[test]
fn growing_a_file_preserves_the_nonzero_gap_before_the_next_file() {
  let mut image = build(&[
    ("icon", 0x100),
    (".code", 0x400),
  ]);
  image[HEADER_SIZE + 0x100..HEADER_SIZE + 0x200].fill(0xB6);
  let mut artifacts = N3dsExeFs.decode(&image, None).unwrap();
  artifacts[0].data.push(0xA5);

  let rebuilt = N3dsExeFs.encode(image, &artifacts, None).unwrap();
  let (files, _) = parse_file_headers(&rebuilt).unwrap();
  assert_eq!(files[0].offset, 0);
  assert!(files[1].offset >= 0x101 + 0x100);
  let gap_end = HEADER_SIZE + files[1].offset as usize;
  assert_eq!(&rebuilt[gap_end - 0x100..gap_end], &[0xB6; 0x100]);
  let decoded = N3dsExeFs.decode(&rebuilt, None).unwrap();
  assert_eq!(decoded.len(), artifacts.len());
  for (actual, expected) in decoded.iter().zip(&artifacts) {
    assert_eq!(actual.name, expected.name);
    assert_eq!(actual.data, expected.data);
  }
}

#[test]
fn rejects_duplicate_header_names() {
  let image = build(&[
    ("icon", 0x10),
    ("icon", 0x20),
  ]);
  assert_eq!(
    N3dsExeFs.can_handle(&image).unwrap(),
    CodecHandlingConfidence::No
  );
  assert!(N3dsExeFs.decode(&image, None).is_err());
}

#[test]
fn rejects_missing_extra_and_renamed_files() {
  let image = build(&[
    ("icon", 0x100),
    (".code", 0x400),
  ]);
  let artifacts = N3dsExeFs.decode(&image, None).unwrap();
  assert!(
    N3dsExeFs
      .encode(image.clone(), &artifacts[..1], None)
      .is_err()
  );
  let mut extra = N3dsExeFs.decode(&image, None).unwrap();
  extra.push(DecodedArtifact {
    name: "surprise".to_owned(),
    data: vec![0],
  });
  assert!(N3dsExeFs.encode(image.clone(), &extra, None).is_err());
  let mut renamed = N3dsExeFs.decode(&image, None).unwrap();
  renamed[0].name = "renamed".to_owned();
  assert!(N3dsExeFs.encode(image, &renamed, None).is_err());
  assert!(N3dsExeFs.encode(Vec::new(), &artifacts, None).is_err());
}

#[test]
fn grows_last_file_by_one_byte_inside_cxi() {
  use crate::codecs::nintendo::n3ds::container::cxi::N3dsCxi;
  use crate::codecs::nintendo::n3ds::container::ncch::testkit;

  let exefs = build(&[("icon", 0x100)]);
  let mut image = testkit::build(0x400, &[("exefs.bin", 5, 2)]);
  image[5 * testkit::UNIT..].copy_from_slice(&exefs);
  image[0x1C0..0x1E0].copy_from_slice(&sha256(&exefs[..testkit::UNIT]));
  let mut regions = N3dsCxi.decode(&image, None).unwrap();
  let region = regions.iter_mut().find(|r| r.name == "exefs.bin").unwrap();
  let mut files = N3dsExeFs.decode(&region.data, None).unwrap();
  files[0].data.push(0xAB);
  region.data = N3dsExeFs
    .encode(std::mem::take(&mut region.data), &files, None)
    .unwrap();
  assert_eq!(region.data.len(), exefs.len());
  let rebuilt = N3dsCxi.encode(image, &regions, None).unwrap();
  let regions = N3dsCxi.decode(&rebuilt, None).unwrap();
  let region = regions.iter().find(|r| r.name == "exefs.bin").unwrap();
  assert_eq!(
    N3dsExeFs.decode(&region.data, None).unwrap()[0].data,
    files[0].data
  );
}

#[test]
fn grows_past_sector_slack_and_preserves_a_nonzero_trailer() {
  let mut image = build(&[("icon", 0x100)]);
  image[0x300..].fill(0xDB);
  let mut files = N3dsExeFs.decode(&image, None).unwrap();
  files[0].data.resize(0x201, 0x55);
  let rebuilt = N3dsExeFs.encode(image, &files, None).unwrap();
  assert_eq!(rebuilt.len(), 0x600);
  assert_eq!(&rebuilt[0x401..0x501], &[0xDB; 0x100]);
  assert_eq!(
    N3dsExeFs.decode(&rebuilt, None).unwrap()[0].data,
    files[0].data
  );
}
