#![expect(
  clippy::cast_possible_truncation,
  reason = "Test fixtures intentionally use bounded narrowing and byte wrapping."
)]

use super::volume::TAG_ANCHOR;
use super::volume::TAG_FILE_ENTRY;
use super::volume::TAG_FILE_IDENTIFIER;
use super::volume::TAG_FILE_SET;
use super::volume::TAG_LOGICAL_VOLUME;
use super::volume::TAG_PARTITION;
use super::volume::TAG_PRIMARY_VOLUME;
use super::volume::align4;
use super::volume::udf_crc16;
use super::*;

#[test]
fn public_codec_exposes_only_files_and_rebuilds_from_pristine() {
  let source = fixture();
  let artifacts = Udf.decode(&source, None).unwrap();
  assert!(artifacts.iter().all(|artifact| artifact.name != "UDF.json"));
  assert_eq!(
    Udf.encode(source.clone(), &artifacts, None).unwrap(),
    source
  );
}

#[test]
fn shrinking_a_file_clears_its_old_payload_tail() {
  let source = fixture();
  let mut artifacts = Udf.decode(&source, None).unwrap();
  artifacts[0].data = b"he".to_vec();
  let rebuilt = Udf.encode(source, &artifacts, None).unwrap();
  assert_eq!(
    &rebuilt[104 * BLOCK_SIZE..104 * BLOCK_SIZE + 5],
    b"he\0\0\0"
  );
  assert_eq!(Udf.decode(&rebuilt, None).unwrap()[0].data, b"he");
}

#[test]
fn physical_partition_image_round_trips_and_keeps_contents_separate() {
  let image = fixture();
  assert_eq!(
    Udf.can_handle(&image).unwrap(),
    CodecHandlingConfidence::Certain
  );

  let artifacts = Udf.decode(&image, None).unwrap();
  assert_eq!(artifacts.len(), 1);
  assert_eq!(artifacts[0].name, "HELLO.TXT");
  assert_eq!(artifacts[0].data, b"hello");
  assert_eq!(Udf.encode(image.clone(), &artifacts, None).unwrap(), image);

  let mut modified = artifacts;
  modified[0].data = b"hello, world!".to_vec();
  let rebuilt = Udf.encode(image, &modified, None).unwrap();
  assert_eq!(
    &rebuilt[104 * BLOCK_SIZE..104 * BLOCK_SIZE + 13],
    b"hello, world!"
  );
  let rebuilt_artifacts = Udf.decode(&rebuilt, None).unwrap();
  assert_eq!(rebuilt_artifacts[0].data, b"hello, world!");
}

#[test]
fn restores_opaque_allocation_tail_before_writing_changed_file_bytes() {
  let mut image = fixture();
  image[104 * BLOCK_SIZE + 5..105 * BLOCK_SIZE].fill(0xD3);
  let artifacts = Udf.decode(&image, None).unwrap();
  assert_eq!(Udf.encode(image.clone(), &artifacts, None).unwrap(), image);

  let mut grown = artifacts;
  grown[0].data = b"hello, world!".to_vec();
  let rebuilt = Udf.encode(image.clone(), &grown, None).unwrap();
  assert_eq!(
    &rebuilt[104 * BLOCK_SIZE..104 * BLOCK_SIZE + 13],
    b"hello, world!"
  );
  assert!(
    rebuilt[104 * BLOCK_SIZE + 13..105 * BLOCK_SIZE]
      .iter()
      .all(|byte| *byte == 0xD3)
  );

  grown[0].data = b"hi".to_vec();
  let shrunk = Udf.encode(image.clone(), &grown, None).unwrap();
  assert_eq!(&shrunk[104 * BLOCK_SIZE..104 * BLOCK_SIZE + 2], b"hi");
  assert_eq!(
    &shrunk[104 * BLOCK_SIZE + 5..105 * BLOCK_SIZE],
    &image[104 * BLOCK_SIZE + 5..105 * BLOCK_SIZE]
  );
}

#[test]
fn grows_past_existing_allocation_capacity() {
  grow_first(fixture(), BLOCK_SIZE + 1);
}

#[test]
fn deduplicates_directory_entries_that_share_one_file_entry() {
  let mut image = fixture();
  add_file_identifier(&mut image, 88, "ALIAS.TXT", 3);
  let artifacts = Udf.decode(&image, None).unwrap();
  assert_eq!(
    artifacts
      .iter()
      .map(|artifact| artifact.name.as_str())
      .collect::<Vec<_>>(),
    ["HELLO.TXT"]
  );

  let metadata = Udf::layout(&image, &read_udf(&image).unwrap()).unwrap();
  assert_eq!(
    metadata.files[0].aliases,
    [
      "HELLO.TXT",
      "ALIAS.TXT"
    ]
  );
  assert_eq!(
    metadata.files[0].file_entry_offsets,
    [103 * BLOCK_SIZE as u64]
  );
}

#[test]
fn rejects_distinct_file_entries_that_share_data_extents() {
  let mut image = fixture();
  let second_entry = block_mut(&mut image, 105);
  second_entry[27] = 5;
  put_u64(second_entry, 56, 5);
  put_u32(second_entry, 172, 8);
  put_u32(second_entry, 176, BLOCK_SIZE as u32);
  put_u32(second_entry, 180, 4);
  finish_tag(second_entry, TAG_FILE_ENTRY, 5, 168);
  add_file_identifier(&mut image, 88, "COPY.TXT", 5);

  let Err(error) = Udf.decode(&image, None) else {
    panic!("overlapping allocations should be rejected");
  };
  assert!(
    error.to_string().contains("overlapping allocations"),
    "{error}"
  );
  assert!(
    error.to_string().contains("do not share a File Entry"),
    "{error}"
  );
}

#[test]
fn rejects_file_allocations_overlapping_udf_metadata() {
  let mut image = fixture();
  let file_entry = block_mut(&mut image, 103);
  put_u32(file_entry, 180, 1);
  finish_tag(file_entry, TAG_FILE_ENTRY, 3, 168);

  let Err(error) = Udf.decode(&image, None) else {
    panic!("allocations overlapping UDF metadata should be rejected");
  };
  assert!(
    error.to_string().contains("overlaps UDF File Entry"),
    "{error}"
  );
}

#[test]
fn rejects_a_spurious_layout_artifact() {
  let mut files = Udf.decode(&fixture(), None).unwrap();
  files.push(DecodedArtifact {
    name: "UDF.json".into(),
    data: Vec::new(),
  });
  assert!(Udf.encode(fixture(), &files, None).is_err());
}

#[test]
fn rejects_inline_data_instead_of_returning_a_partial_file() {
  let mut image = fixture();
  let file_entry = block_mut(&mut image, 103);
  put_u16(file_entry, 34, 3);
  finish_tag(file_entry, TAG_FILE_ENTRY, 3, 168);

  let Err(error) = Udf.decode(&image, None) else {
    panic!("inline file data should be rejected");
  };
  assert!(
    error
      .to_string()
      .contains("inline file data is unsupported"),
    "{error}"
  );
}

#[test]
fn bridge_growth_is_independently_readable_through_udf_and_iso9660() {
  let source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ));
  let mut artifacts = Udf.decode(source, None).unwrap();
  let shared = artifacts
    .iter_mut()
    .find(|artifact| artifact.name == "DATA.BIN")
    .unwrap();
  shared.data = vec![0xA5; 1200];
  let rebuilt = Udf.encode(source.to_vec(), &artifacts, None).unwrap();

  let udf_file = read_udf(&rebuilt)
    .unwrap()
    .files
    .into_iter()
    .find(|file| file.path == "DATA.BIN")
    .unwrap();
  let iso_file = iso_volume::read(
    &rebuilt,
    crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
  )
  .unwrap()
  .files
  .into_iter()
  .find(|file| file.name == "DATA.BIN")
  .unwrap();
  assert_eq!(contents(&rebuilt, &udf_file), vec![0xA5; 1200]);
  assert_eq!(iso_file.data, vec![0xA5; 1200]);
}

#[test]
fn bridge_layout_read_skips_iso_file_content_copies() {
  let source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ));
  let full = iso_volume::read(
    source,
    crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
  )
  .unwrap();
  let layout = iso_volume::read_layout(
    source,
    crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
  )
  .unwrap();

  assert_eq!(layout.layout, full.layout);
  assert_eq!(layout.files.len(), full.files.len());
  for (layout_file, full_file) in layout.files.iter().zip(&full.files) {
    assert_eq!(layout_file.name, full_file.name);
    assert_eq!(layout_file.extent, full_file.extent);
    assert_eq!(layout_file.length, full_file.data.len());
    assert_eq!(layout_file.data, [] as [u8; 0]);
  }
}

#[test]
fn bridge_growth_shifts_following_file_and_updates_udf_references() {
  let source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ));
  let mut artifacts = Udf.decode(source, None).unwrap();
  artifacts
    .iter_mut()
    .find(|artifact| artifact.name == "DATA.BIN")
    .unwrap()
    .data = vec![0xA5; BLOCK_SIZE + 1];

  let rebuilt = Udf.encode(source.to_vec(), &artifacts, None).unwrap();
  let udf = read_udf(&rebuilt).unwrap();
  let iso = iso_volume::read(
    &rebuilt,
    crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
  )
  .unwrap();
  assert_eq!(udf.files[0].extents[0].offset / BLOCK_SIZE as u64, 272);
  assert_eq!(udf.files[1].extents[0].offset / BLOCK_SIZE as u64, 274);
  assert_eq!(
    iso
      .files
      .iter()
      .find(|file| file.name == "DIR_A/NOTE.TXT")
      .unwrap()
      .extent,
    274
  );
  assert_eq!(udf.partition_length, 18);
  // Readers such as 7-Zip check the recorded byte length separately from
  // the rounded logical block count.
  assert_eq!(udf.files[0].extents[0].length, BLOCK_SIZE + 1);
  let entry = volume::descriptor_at(&rebuilt, 263 * BLOCK_SIZE, TAG_FILE_ENTRY).unwrap();
  assert_eq!(volume::u64_at(entry, 64).unwrap(), 2);
  let integrity = volume::descriptor_at(&rebuilt, 64 * BLOCK_SIZE, 9).unwrap();
  assert_eq!(volume::u32_at(integrity, 84).unwrap(), 18);
  assert_eq!(
    Udf.decode(&rebuilt, None).unwrap()[0].data,
    vec![0xA5; BLOCK_SIZE + 1]
  );
}

#[test]
fn iso_shift_keeps_a_grown_bridge_file_before_the_following_file() {
  let source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ));
  let mut artifacts = Iso9660.decode(source, None).unwrap();
  artifacts
    .iter_mut()
    .find(|file| file.name == "DATA.BIN")
    .unwrap()
    .data
    .resize(BLOCK_SIZE + 1, 0x5a);
  let image = Iso9660
    .encode(
      source.to_vec(),
      &artifacts,
      Some(r#"{"placement":"shift"}"#),
    )
    .unwrap();
  let reading = iso_volume::read(
    &image,
    crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
  )
  .unwrap();
  assert_eq!(
    reading
      .files
      .iter()
      .find(|file| file.name == "DATA.BIN")
      .unwrap()
      .extent,
    272
  );
  assert_eq!(
    reading
      .files
      .iter()
      .find(|file| file.name == "DIR_A/NOTE.TXT")
      .unwrap()
      .extent,
    274
  );
  assert_eq!(image.len(), source.len() + BLOCK_SIZE);
}

#[test]
fn standalone_growth_shifts_the_following_file_in_order() {
  let mut source = fixture();
  add_file_identifier(&mut source, 88, "NEXT.TXT", 8);
  let next_entry = block_mut(&mut source, 108);
  next_entry[27] = 5;
  put_u64(next_entry, 56, 4);
  put_u32(next_entry, 172, 8);
  put_u32(next_entry, 176, BLOCK_SIZE as u32);
  put_u32(next_entry, 180, 5);
  finish_tag(next_entry, TAG_FILE_ENTRY, 8, 168);
  source[105 * BLOCK_SIZE..105 * BLOCK_SIZE + 4].copy_from_slice(b"next");
  source[105 * BLOCK_SIZE + 50] = 0x7D;

  let mut artifacts = Udf.decode(&source, None).unwrap();
  artifacts
    .iter_mut()
    .find(|file| file.name == "HELLO.TXT")
    .unwrap()
    .data = vec![0xA5; BLOCK_SIZE + 1];
  let rebuilt = Udf.encode(source, &artifacts, None).unwrap();
  let reading = read_udf(&rebuilt).unwrap();
  assert_eq!(reading.files[0].extents[0].offset / BLOCK_SIZE as u64, 104);
  assert_eq!(reading.files[1].extents[0].offset / BLOCK_SIZE as u64, 106);
  assert_eq!(contents(&rebuilt, &reading.files[1]), b"next");
  assert_eq!(rebuilt[105 * BLOCK_SIZE + 50], 0);
  assert_eq!(rebuilt[106 * BLOCK_SIZE + 50], 0x7D);
  assert_eq!(
    contents(&rebuilt, &reading.files[0]),
    vec![0xA5; BLOCK_SIZE + 1]
  );
}

#[test]
fn standalone_growth_refuses_a_table_pointing_at_the_file_set() {
  let mut source = fixture();
  let partition = block_mut(&mut source, 33);
  partition[56] = 1;
  finish_tag(partition, TAG_PARTITION, 33, 496);
  let mut artifacts = Udf.decode(&source, None).unwrap();
  artifacts[0].data.resize(BLOCK_SIZE + 1, 0xA5);
  let error = Udf.encode(source, &artifacts, None).unwrap_err();
  assert!(
    error
      .to_string()
      .contains("Expected UDF descriptor tag 263, found 256"),
    "{error}"
  );
}

#[test]
fn bridge_growth_relocates_a_file_entry_after_the_file() {
  let mut source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ))
  .to_vec();
  // Put DATA.BIN's File Entry after both shared files, so ISO shift moves it.
  source.resize(277 * BLOCK_SIZE, 0);
  let entry = block_mut(&mut source, 263).to_vec();
  block_mut(&mut source, 263).fill(0);
  block_mut(&mut source, 275).copy_from_slice(&entry);
  finish_tag(block_mut(&mut source, 275), TAG_FILE_ENTRY, 18, 420);
  let anchor = block_mut(&mut source, 274).to_vec();
  block_mut(&mut source, 274).fill(0);
  block_mut(&mut source, 276).copy_from_slice(&anchor);
  finish_tag(block_mut(&mut source, 276), TAG_ANCHOR, 276, 496);
  for index in [34, 50] {
    put_u32(block_mut(&mut source, index), 192, 19);
    finish_tag(
      block_mut(&mut source, index),
      TAG_PARTITION,
      index as u32,
      496,
    );
  }
  let fid = &mut block_mut(&mut source, 260)[40..100];
  put_u32(fid, 24, 18);
  finish_tag(fid, TAG_FILE_IDENTIFIER, 3, 32);

  let mut artifacts = Udf.decode(&source, None).unwrap();
  let original_note = artifacts
    .iter()
    .find(|f| f.name == "DIR_A/NOTE.TXT")
    .unwrap()
    .data
    .clone();
  assert_eq!(
    Udf.encode(source.clone(), &artifacts, None).unwrap(),
    source
  );
  let expected = vec![0xA5; BLOCK_SIZE + 1];
  artifacts
    .iter_mut()
    .find(|file| file.name == "DATA.BIN")
    .unwrap()
    .data = expected.clone();
  let rebuilt = Udf.encode(source.clone(), &artifacts, None).unwrap();
  let udf = read_udf(&rebuilt).unwrap();
  assert_eq!(rebuilt.len(), source.len() + BLOCK_SIZE);
  assert_eq!(udf.partition_length, 20);
  let data = udf
    .files
    .iter()
    .find(|file| file.path == "DATA.BIN")
    .unwrap();
  assert_eq!(data.file_entry_offsets, [276 * BLOCK_SIZE as u64]);
  assert_eq!(contents(&rebuilt, data), expected);
  assert_eq!(
    contents(
      &rebuilt,
      udf
        .files
        .iter()
        .find(|file| file.path == "DIR_A/NOTE.TXT")
        .unwrap()
    ),
    original_note
  );
  assert_eq!(
    Udf
      .encode(rebuilt.clone(), &Udf.decode(&rebuilt, None).unwrap(), None)
      .unwrap(),
    rebuilt
  );
}

fn fixture() -> Vec<u8> {
  let mut image = vec![0; 300 * BLOCK_SIZE];
  image[17 * BLOCK_SIZE + 1..17 * BLOCK_SIZE + 6].copy_from_slice(b"NSR02");

  let anchor = block_mut(&mut image, 256);
  put_u32(anchor, 16, 16 * BLOCK_SIZE as u32);
  put_u32(anchor, 20, 32);
  finish_tag(anchor, TAG_ANCHOR, 256, 496);

  let primary = block_mut(&mut image, 32);
  finish_tag(primary, TAG_PRIMARY_VOLUME, 32, 496);

  let partition = block_mut(&mut image, 33);
  put_u16(partition, 22, 2);
  put_u32(partition, 188, 100);
  put_u32(partition, 192, 150);
  finish_tag(partition, TAG_PARTITION, 33, 496);

  let logical = block_mut(&mut image, 34);
  put_u32(logical, 212, BLOCK_SIZE as u32);
  logical[217..240].copy_from_slice(b"*OSTA UDF Compliant\0\0\0\0");
  logical[240..248].copy_from_slice(&[
    0x02,
    0x01,
    0,
    0,
    0,
    0,
    0,
    0,
  ]);
  put_u32(logical, 248, BLOCK_SIZE as u32);
  put_u32(logical, 252, 0);
  put_u16(logical, 256, 0);
  put_u32(logical, 264, 6);
  put_u32(logical, 268, 1);
  logical[440..446].copy_from_slice(&[1, 6, 1, 0, 2, 0]);
  finish_tag(logical, TAG_LOGICAL_VOLUME, 34, 430);

  let terminator = block_mut(&mut image, 35);
  finish_tag(terminator, 8, 35, 0);

  let fsd = block_mut(&mut image, 100);
  put_long_ad(fsd, 400, BLOCK_SIZE as u32, 1, 0);
  finish_tag(fsd, TAG_FILE_SET, 0, 496);

  let root_entry = block_mut(&mut image, 101);
  root_entry[27] = 4;
  put_u64(root_entry, 56, BLOCK_SIZE as u64);
  put_u32(root_entry, 172, 8);
  put_u32(root_entry, 176, BLOCK_SIZE as u32);
  put_u32(root_entry, 180, 2);
  finish_tag(root_entry, TAG_FILE_ENTRY, 1, 168);

  let file_entry = block_mut(&mut image, 103);
  file_entry[27] = 5;
  put_u64(file_entry, 56, 5);
  put_u32(file_entry, 172, 8);
  put_u32(file_entry, 176, BLOCK_SIZE as u32);
  put_u32(file_entry, 180, 4);
  finish_tag(file_entry, TAG_FILE_ENTRY, 3, 168);

  let directory = block_mut(&mut image, 102);
  let parent = &mut directory[..40];
  put_u16(parent, 16, 1);
  parent[18] = 0x0a;
  put_long_ad(parent, 20, BLOCK_SIZE as u32, 1, 0);
  finish_tag(parent, TAG_FILE_IDENTIFIER, 2, 24);

  let child = &mut directory[40..88];
  put_u16(child, 16, 1);
  child[19] = 10;
  put_long_ad(child, 20, BLOCK_SIZE as u32, 3, 0);
  child[38..48].copy_from_slice(b"\x08HELLO.TXT");
  finish_tag(child, TAG_FILE_IDENTIFIER, 2, 32);

  image[104 * BLOCK_SIZE..104 * BLOCK_SIZE + 5].copy_from_slice(b"hello");
  image
}

fn add_file_identifier(image: &mut [u8], offset: usize, name: &str, icb_block: u32) {
  let encoded_name = [
    vec![8],
    name.as_bytes().to_vec(),
  ]
  .concat();
  let size = align4(38 + encoded_name.len());
  let record = &mut image[102 * BLOCK_SIZE + offset..102 * BLOCK_SIZE + offset + size];
  put_u16(record, 16, 1);
  record[19] = encoded_name.len() as u8;
  put_long_ad(record, 20, BLOCK_SIZE as u32, icb_block, 0);
  record[38..38 + encoded_name.len()].copy_from_slice(&encoded_name);
  finish_tag(record, TAG_FILE_IDENTIFIER, 2, (size - 16) as u16);
}

fn block_mut(image: &mut [u8], index: usize) -> &mut [u8] {
  &mut image[index * BLOCK_SIZE..(index + 1) * BLOCK_SIZE]
}

fn put_u16(data: &mut [u8], offset: usize, value: u16) {
  data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) {
  data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(data: &mut [u8], offset: usize, value: u64) {
  data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_long_ad(data: &mut [u8], offset: usize, length: u32, block: u32, map: u16) {
  put_u32(data, offset, length);
  put_u32(data, offset + 4, block);
  put_u16(data, offset + 8, map);
}

fn finish_tag(data: &mut [u8], id: u16, location: u32, crc_len: u16) {
  put_u16(data, 0, id);
  put_u16(data, 2, 2);
  data[4] = 0;
  put_u16(data, 6, 1);
  put_u16(data, 8, 0);
  put_u16(data, 10, crc_len);
  put_u32(data, 12, location);
  if crc_len > 0 {
    let length = usize::from(crc_len);
    let crc = udf_crc16(&data[16..16 + length]);
    put_u16(data, 8, crc);
  }
  data[4] = data[..4]
    .iter()
    .chain(data[5..16].iter())
    .fold(0u8, |sum, byte| sum.wrapping_add(*byte));
}

fn grow_first(source: Vec<u8>, size: usize) -> Vec<u8> {
  let mut files = Udf.decode(&source, None).unwrap();
  let name = files[0].name.clone();
  files[0].data = vec![0x5a; size];
  let rebuilt = Udf.encode(source, &files, None).unwrap();
  let decoded = Udf.decode(&rebuilt, None).unwrap();
  assert_eq!(
    decoded.iter().find(|f| f.name == name).unwrap().data,
    files[0].data
  );
  assert_eq!(
    Udf.encode(rebuilt.clone(), &decoded, None).unwrap(),
    rebuilt
  );
  rebuilt
}

#[test]
fn grows_past_the_last_block_and_preserves_fixed_data() {
  let mut source = fixture();
  let partition = block_mut(&mut source, 33);
  put_u32(partition, 192, 200);
  finish_tag(partition, TAG_PARTITION, 33, 496);
  let entry = block_mut(&mut source, 103);
  put_u32(entry, 180, 199);
  finish_tag(entry, TAG_FILE_ENTRY, 3, 168);
  let rebuilt = grow_first(source, BLOCK_SIZE + 1);
  assert_eq!(rebuilt.len(), 301 * BLOCK_SIZE);
  assert_eq!(read_udf(&rebuilt).unwrap().partition_length, 201);
  let mut blocked = fixture();
  block_mut(&mut blocked, 105).fill(0xc3);
  let rebuilt = grow_first(blocked, 300 * BLOCK_SIZE);
  assert!(
    rebuilt[105 * BLOCK_SIZE..106 * BLOCK_SIZE]
      .iter()
      .all(|&b| b == 0xc3)
  );
  assert!(valid_anchor(&rebuilt));
}

#[test]
fn grows_empty_and_fragmented_files_with_short_and_long_descriptors() {
  for stride in [8, 16] {
    for count in [0, 2] {
      let mut source = fixture();
      let entry = block_mut(&mut source, 103);
      put_u16(entry, 34, u16::from(stride == 16));
      put_u64(entry, 56, if count == 0 { 0 } else { 5 });
      put_u32(entry, 172, (count * stride) as u32);
      entry[176..].fill(0);
      for index in 0..count {
        put_u32(entry, 176 + index * stride, BLOCK_SIZE as u32);
        put_u32(entry, 180 + index * stride, 4 + index as u32 * 3);
      }
      finish_tag(entry, TAG_FILE_ENTRY, 3, (160 + count * stride) as u16);
      let rebuilt = grow_first(source, 2 * BLOCK_SIZE + 5);
      let entry = volume::descriptor_at(&rebuilt, 103 * BLOCK_SIZE, TAG_FILE_ENTRY).unwrap();
      assert_eq!(volume::u64_at(entry, 64).unwrap(), 3);
      assert_eq!(volume::u32_at(entry, 172).unwrap(), stride as u32);
    }
  }
}

#[test]
fn grows_with_a_partition_bitmap_or_table() {
  for field in [56, 64] {
    let mut source = fixture();
    let partition = block_mut(&mut source, 33);
    put_u32(partition, field, BLOCK_SIZE as u32);
    put_u32(partition, field + 4, 10);
    finish_tag(partition, TAG_PARTITION, 33, 496);
    let map = block_mut(&mut source, 110);
    if field == 64 {
      put_u32(map, 16, 150);
      put_u32(map, 20, 19);
      map[25] = 1;
      finish_tag(map, 264, 10, 8);
    } else {
      put_u32(map, 36, 8);
      put_u32(map, 40, BLOCK_SIZE as u32);
      put_u32(map, 44, 8);
      finish_tag(map, 263, 10, 32);
    }
    let rebuilt = grow_first(source, 2 * BLOCK_SIZE);
    let udf = read_udf(&rebuilt).unwrap();
    if field == 64 {
      let map = volume::descriptor_at(&rebuilt, 110 * BLOCK_SIZE, 264).unwrap();
      assert_eq!(volume::u32_at(map, 16).unwrap(), udf.partition_length);
      assert_eq!(map[24], 1 << 4);
      assert_eq!(map[25], 1);
      assert_eq!(map[24 + (udf.partition_length as usize - 1) / 8], 0);
    } else {
      let table = volume::descriptor_at(&rebuilt, 110 * BLOCK_SIZE, 263).unwrap();
      assert_eq!(volume::u32_at(table, 36).unwrap(), 16);
      assert_eq!(volume::u32_at(table, 44).unwrap(), 4);
      assert_eq!(volume::u32_at(table, 52).unwrap(), 8);
    }
  }
}

#[test]
fn grows_shared_udf_only_and_iso_only_files_together() {
  let mut source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ))
  .to_vec();
  // Detach NOTE.TXT from its ISO counterpart, keeping a valid empty UDF file.
  let entry = block_mut(&mut source, 264);
  put_u64(entry, 56, 0);
  put_u64(entry, 64, 0);
  put_u32(entry, 172, 0);
  let offset = 176 + volume::u32_at(entry, 168).unwrap() as usize;
  entry[offset..].fill(0);
  finish_tag(entry, TAG_FILE_ENTRY, 7, 412);
  let mut files = Udf.decode(&source, None).unwrap();
  assert_eq!(files.len(), 3);
  for (i, file) in files.iter_mut().enumerate() {
    file.data = vec![i as u8 + 1; BLOCK_SIZE + 1 + i];
  }
  let rebuilt = Udf.encode(source, &files, None).unwrap();
  let decoded = Udf.decode(&rebuilt, None).unwrap();
  for file in files {
    assert_eq!(
      decoded.iter().find(|f| f.name == file.name).unwrap().data,
      file.data
    );
  }
  let last = rebuilt.len() / BLOCK_SIZE - 1;
  let anchor = volume::descriptor_at(&rebuilt, last * BLOCK_SIZE, TAG_ANCHOR).unwrap();
  assert_eq!(volume::u32_at(anchor, 12).unwrap(), last as u32);
}

#[test]
fn moves_both_end_anchors_and_reserve_descriptors() {
  let mut source = fixture();
  // Move the entire partition beyond the primary anchor. Put its reserve
  // descriptor sequence just after the partition, between two anchors.
  source.resize(562 * BLOCK_SIZE, 0);
  source.copy_within(100 * BLOCK_SIZE..105 * BLOCK_SIZE, 300 * BLOCK_SIZE);
  source[100 * BLOCK_SIZE..105 * BLOCK_SIZE].fill(0);
  let pd = block_mut(&mut source, 33);
  put_u32(pd, 188, 300);
  put_u32(pd, 192, 5);
  finish_tag(pd, TAG_PARTITION, 33, 496);
  // Leave the secondary anchor at N-256 in the tail.
  for block in [256, 305, 561] {
    let anchor = block_mut(&mut source, block);
    put_u32(anchor, 16, 4 * BLOCK_SIZE as u32);
    put_u32(anchor, 20, 32);
    put_u32(anchor, 24, 4 * BLOCK_SIZE as u32);
    put_u32(anchor, 28, 306);
    finish_tag(anchor, TAG_ANCHOR, block as u32, 496);
  }
  source.copy_within(32 * BLOCK_SIZE..36 * BLOCK_SIZE, 306 * BLOCK_SIZE);
  for block in 306..310 {
    let descriptor = block_mut(&mut source, block);
    put_u32(descriptor, 12, block as u32);
    refresh_tag(descriptor).unwrap();
  }
  let rebuilt = grow_first(source, BLOCK_SIZE + 1);
  assert_eq!(rebuilt.len(), 563 * BLOCK_SIZE);
  for block in [256, 306, 562] {
    let anchor = volume::descriptor_at(&rebuilt, block * BLOCK_SIZE, TAG_ANCHOR).unwrap();
    assert_eq!(volume::u32_at(anchor, 12).unwrap(), block as u32);
    assert_eq!(volume::u32_at(anchor, 28).unwrap(), 307);
  }
  for block in [33, 308] {
    let pd = volume::descriptor_at(&rebuilt, block * BLOCK_SIZE, TAG_PARTITION).unwrap();
    assert_eq!(volume::u32_at(pd, 12).unwrap(), block as u32);
    assert_eq!(volume::u32_at(pd, 192).unwrap(), 6);
  }
}

#[test]
fn grows_files_in_a_supplementary_iso_tree() {
  let mut source = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/udf_golden.iso"
  ))
  .to_vec();
  source.copy_within(17 * BLOCK_SIZE..18 * BLOCK_SIZE, 18 * BLOCK_SIZE);
  source.copy_within(16 * BLOCK_SIZE..17 * BLOCK_SIZE, 17 * BLOCK_SIZE);
  source.copy_within(269 * BLOCK_SIZE..270 * BLOCK_SIZE, 200 * BLOCK_SIZE);
  let supplementary = block_mut(&mut source, 17);
  supplementary[0] = 2;
  put_u32(supplementary, 158, 200);
  supplementary[162..166].copy_from_slice(&200u32.to_be_bytes());
  let directory = block_mut(&mut source, 200);
  let record = directory
    .windows(10)
    .position(|w| w == b"DATA.BIN;1")
    .unwrap()
    - 33;
  let rebuilt = grow_first(source, 9001);
  let udf = read_udf(&rebuilt).unwrap();
  let file = udf.files.iter().find(|f| f.path == "DATA.BIN").unwrap();
  let offset = 200 * BLOCK_SIZE + record;
  assert_eq!(
    u64::from(volume::u32_at(&rebuilt, offset + 2).unwrap()),
    file.extents[0].offset / BLOCK_SIZE as u64
  );
  assert_eq!(volume::u32_at(&rebuilt, offset + 10).unwrap(), 9001);
  assert_eq!(&rebuilt[offset + 14..offset + 18], &9001u32.to_be_bytes());
}

#[test]
fn relocates_a_bitmap_that_no_longer_fits_one_block() {
  let mut source = fixture();
  let partition = block_mut(&mut source, 33);
  put_u32(partition, 64, BLOCK_SIZE as u32);
  put_u32(partition, 68, 10);
  finish_tag(partition, TAG_PARTITION, 33, 496);
  let bitmap = block_mut(&mut source, 110);
  put_u32(bitmap, 16, 150);
  put_u32(bitmap, 20, 19);
  finish_tag(bitmap, 264, 10, 8);
  let udf = read_udf(&source).unwrap();
  let end = 100 + (BLOCK_SIZE - 24) * 8 + 1;
  let (new_end, freed) = growth::extend(&mut source, &udf, 300, end, &BTreeSet::new()).unwrap();
  assert_eq!(new_end, end + 2);
  assert_eq!(freed, 1);
  let partition = volume::descriptor_at(&source, 33 * BLOCK_SIZE, TAG_PARTITION).unwrap();
  assert_eq!(volume::u32_at(partition, 68).unwrap(), (end - 100) as u32);
  let map = volume::descriptor_at(&source, end * BLOCK_SIZE, 264).unwrap();
  assert_eq!(volume::u32_at(map, 16).unwrap(), (new_end - 100) as u32);
  assert_eq!(map[25], 1 << 2);
}

fn contents(image: &[u8], file: &volume::UdfFile) -> Vec<u8> {
  volume::contents(image, &file.extents, file.length)
}

#[test]
fn accepts_a_real_file_named_like_the_former_metadata() {
  let mut source = fixture();
  add_file_identifier(&mut source, 40, "UDF.json", 3);
  let mut files = Udf.decode(&source, None).unwrap();
  assert_eq!(files[0].name, "UDF.json");
  files[0].data = b"edited".to_vec();
  let rebuilt = Udf.encode(source, &files, None).unwrap();
  assert_eq!(Udf.decode(&rebuilt, None).unwrap()[0].data, b"edited");
}

#[test]
fn updates_all_trailing_anchor_copies_when_a_bridge_grows() {
  let mut source = include_bytes!("../../../../testing/fixtures/cdrom/udf_golden.iso").to_vec();
  let original_blocks = source.len() / BLOCK_SIZE;
  let anchor = source[(original_blocks - 1) * BLOCK_SIZE..].to_vec();
  for index in original_blocks..original_blocks + 150 {
    source.extend_from_slice(&anchor);
    let copy = block_mut(&mut source, index);
    put_u32(copy, 12, index as u32);
    refresh_tag(copy).unwrap();
  }
  let mut files = Udf.decode(&source, None).unwrap();
  files
    .iter_mut()
    .find(|f| f.name == "DATA.BIN")
    .unwrap()
    .data
    .resize(10000, 0x55);
  for args in [
    None,
    Some(r#"{"placement":"relocate"}"#),
  ] {
    let image = Udf.encode(source.clone(), &files, args).unwrap();
    let end = image.len() / BLOCK_SIZE;
    assert!(end > original_blocks + 150);
    for block in end - 151..end {
      let copy = volume::descriptor_at(&image, block * BLOCK_SIZE, TAG_ANCHOR).unwrap();
      assert_eq!(volume::u32_at(copy, 12).unwrap(), block as u32);
    }
  }
}

#[test]
fn preserves_and_grows_an_empty_iso_file_with_a_sentinel_extent() {
  let mut source = include_bytes!("../../../../testing/fixtures/cdrom/udf_golden.iso").to_vec();
  let dir = block_mut(&mut source, 269);
  let record = dir.windows(10).position(|w| w == b"DATA.BIN;1").unwrap() - 33;
  put_u32(dir, record + 2, 0xfffffff0);
  dir[record + 6..record + 10].copy_from_slice(&0xfffffff0u32.to_be_bytes());
  dir[record + 10..record + 18].fill(0);
  let mut files = Udf.decode(&source, None).unwrap();
  assert_eq!(Udf.encode(source.clone(), &files, None).unwrap(), source);
  let iso = files
    .iter_mut()
    .find(|f| f.name == "ISO9660/DATA.BIN")
    .unwrap();
  assert_eq!(iso.data, b"");
  iso.data = b"new data".to_vec();
  let image = Udf.encode(source, &files, None).unwrap();
  let decoded = Udf.decode(&image, None).unwrap();
  for file in files {
    assert_eq!(
      decoded.iter().find(|f| f.name == file.name).unwrap().data,
      file.data
    );
  }
}
