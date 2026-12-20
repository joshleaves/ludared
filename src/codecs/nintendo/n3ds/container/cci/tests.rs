#![expect(
  clippy::cast_possible_truncation,
  reason = "Test fixtures intentionally use bounded narrowing and byte wrapping."
)]

use super::*;
use crate::codecs::Codec;
use crate::codecs::CodecHandlingConfidence;
use crate::codecs::DecodedArtifact;
use metadata::partition_name;

const UNIT: usize = 0x200;

fn anonymous_bytes(index: usize, size: usize) -> Vec<u8> {
  (0..size)
    .map(|offset| (index as u8).wrapping_mul(31).wrapping_add(offset as u8))
    .collect()
}

fn partition_bytes(index: usize, size: usize) -> Vec<u8> {
  let mut bytes = anonymous_bytes(index, size);
  bytes[0x100..0x104].copy_from_slice(NCCH_MAGIC);
  bytes
}

fn signature() -> [u8; 0x100] {
  std::array::from_fn(|i| i as u8)
}

fn exheader_hash() -> [u8; EXHEADER_HASH_SIZE] {
  std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(1))
}

fn reserved() -> [u8; RESERVED_SIZE] {
  std::array::from_fn(|i| 0xF0u8.wrapping_add(i as u8))
}

fn partition_ids() -> [u64; PARTITION_COUNT] {
  std::array::from_fn(|i| 0x0100_0000_0000_0000 + i as u64)
}

struct Builder {
  media_id: u64,
  image_size: Option<u32>,
  flags: [u8; 8],
  card_info: Vec<u8>,
  partitions: Vec<(usize, Vec<u8>)>,
  trailer: Vec<u8>,
  table: Option<[(u32, u32); PARTITION_COUNT]>,
}

fn builder() -> Builder {
  let mut flags = [0; 8];
  flags[FLAG_MEDIA_PLATFORM] = MEDIA_PLATFORM_CTR;
  flags[FLAG_MEDIA_TYPE] = MEDIA_TYPE_CARD1;
  Builder {
    media_id: 0x0004_0000_1234_5678,
    image_size: None,
    flags,
    card_info: vec![0xFF; FIRST_PARTITION_OFFSET as usize - HEADER_SIZE],
    partitions: Vec::new(),
    trailer: Vec::new(),
    table: None,
  }
}

impl Builder {
  fn partition(mut self, index: usize, size: usize) -> Self {
    self.partitions.push((index, partition_bytes(index, size)));
    self
  }

  fn media_id(mut self, id: u64) -> Self {
    self.media_id = id;
    self
  }

  fn media_type(mut self, kind: u8) -> Self {
    self.flags[FLAG_MEDIA_TYPE] = kind;
    self
  }

  fn media_platform(mut self, platform: u8) -> Self {
    self.flags[FLAG_MEDIA_PLATFORM] = platform;
    self
  }

  fn media_unit_flag(mut self, flag: u8) -> Self {
    self.flags[FLAG_MEDIA_UNIT] = flag;
    self
  }

  fn image_size(mut self, units: u32) -> Self {
    self.image_size = Some(units);
    self
  }

  fn trailer(mut self, bytes: Vec<u8>) -> Self {
    self.trailer = bytes;
    self
  }

  fn table(mut self, entries: [(u32, u32); PARTITION_COUNT]) -> Self {
    self.table = Some(entries);
    self
  }

  fn build(&self) -> Vec<u8> {
    let unit = media_unit_size(self.flags[FLAG_MEDIA_UNIT]).expect("valid fixture media unit");
    let mut computed = [(0, 0); PARTITION_COUNT];
    let mut running = FIRST_PARTITION_OFFSET;
    let mut body = Vec::new();

    for (index, data) in &self.partitions {
      computed[*index] = ((running / unit) as u32, (data.len() as u64 / unit) as u32);
      running += data.len() as u64;
      body.extend_from_slice(data);
    }

    let table = self.table.unwrap_or(computed);
    let image_size = self.image_size.unwrap_or_else(|| {
      let used = (running / unit) as u32;
      *KNOWN_IMAGE_SIZES
        .iter()
        .find(|size| **size >= used)
        .unwrap_or(&used)
    });

    let mut header = [0; HEADER_SIZE];
    header[..0x100].copy_from_slice(&signature());
    header[MAGIC_OFFSET..MAGIC_OFFSET + NCSD_MAGIC.len()].copy_from_slice(NCSD_MAGIC);
    header[0x104..0x108].copy_from_slice(&image_size.to_le_bytes());
    header[0x108..0x110].copy_from_slice(&self.media_id.to_le_bytes());
    header[0x110..0x118].fill(1);
    header[EXHEADER_HASH_OFFSET..EXHEADER_HASH_OFFSET + EXHEADER_HASH_SIZE]
      .copy_from_slice(&exheader_hash());
    header[0x188..0x190].copy_from_slice(&self.flags);

    for (index, (offset, size)) in table.iter().enumerate() {
      let base = PARTITION_TABLE_OFFSET + index * 8;
      header[base..base + 4].copy_from_slice(&offset.to_le_bytes());
      header[base + 4..base + 8].copy_from_slice(&size.to_le_bytes());
    }

    for (index, id) in partition_ids().iter().enumerate() {
      let base = PARTITION_ID_TABLE_OFFSET + index * 8;
      header[base..base + 8].copy_from_slice(&id.to_le_bytes());
    }

    header[RESERVED_OFFSET..RESERVED_OFFSET + RESERVED_SIZE].copy_from_slice(&reserved());

    let mut image = Vec::new();
    image.extend_from_slice(&header);
    image.extend_from_slice(&self.card_info);
    image.extend_from_slice(&body);
    image.extend_from_slice(&self.trailer);
    image
  }
}

fn decode(image: &[u8]) -> Vec<DecodedArtifact> {
  N3dsCci.decode(image, None).unwrap()
}

fn image_header(image: &[u8]) -> NcsdHeader {
  NcsdHeader::parse(image).unwrap()
}

#[test]
fn detects_cartridge_images_and_rejects_foreign_data() {
  let valid = builder().partition(0, 0x2000).build();
  assert_eq!(
    N3dsCci.can_handle(&valid).unwrap(),
    CodecHandlingConfidence::Certain
  );
  for foreign in [
    Vec::new(),
    vec![0; FIRST_PARTITION_OFFSET as usize],
    builder().partition(0, 0x2000).media_type(0).build(),
    builder().partition(0, 0x2000).media_id(0).build(),
    builder().partition(0, 0x2000).media_platform(2).build(),
  ] {
    assert_eq!(
      N3dsCci.can_handle(&foreign).unwrap(),
      CodecHandlingConfidence::No
    );
  }
}

#[test]
fn rejects_overflowing_partition_offsets() {
  let mut table = [(0, 0); PARTITION_COUNT];
  table[0] = (u32::MAX, 0x10);
  let image = builder()
    .partition(0, 0x2000)
    .media_unit_flag(32)
    .table(table)
    .build();
  assert!(N3dsCci.decode(&image, None).is_err());
}

#[test]
fn decodes_only_partitions_and_round_trips() {
  for image in [
    builder().partition(0, 0x2000).build(),
    builder().partition(0, 0x4000).partition(1, 0x2000).build(),
    builder().partition(0, 0x4000).media_unit_flag(1).build(),
    builder()
      .partition(0, 0x2000)
      .image_size(0x40)
      .trailer(vec![0xFF; 0x2000])
      .build(),
  ] {
    let artifacts = decode(&image);
    assert_eq!(
      artifacts.len(),
      image_header(&image)
        .layout(image.len())
        .unwrap()
        .partitions
        .len()
    );
    assert_eq!(artifacts[0].name, partition_name(0));
    assert_eq!(
      N3dsCci.encode(image.clone(), &artifacts, None).unwrap(),
      image
    );
  }
}

#[test]
fn changes_partition_sizes_and_declared_capacity() {
  let image = builder()
    .partition(0, 0x2000)
    .partition(1, 0x2000)
    .image_size(0x50)
    .build();
  let mut artifacts = decode(&image);
  artifacts[0].data.extend_from_slice(&[0xAA; 0x400]);
  artifacts[1].data.truncate(0x1E00);
  let rebuilt = N3dsCci.encode(image.clone(), &artifacts, None).unwrap();
  let layout = image_header(&rebuilt).layout(rebuilt.len()).unwrap();
  assert_eq!(layout.partitions[0].size, 0x2400);
  assert_eq!(layout.partitions[1].offset, FIRST_PARTITION_OFFSET + 0x2400);
  assert_eq!(decode(&rebuilt)[0].data, artifacts[0].data);
  assert_eq!(decode(&rebuilt)[1].data, artifacts[1].data);
  assert_eq!(
    image_header(&rebuilt).image_size,
    image_header(&image).image_size
  );

  let tight = builder().partition(0, 0x2000).image_size(0x30).build();
  let mut artifacts = decode(&tight);
  artifacts[0].data.extend_from_slice(&[0; UNIT]);
  let grown = N3dsCci.encode(tight, &artifacts, None).unwrap();
  assert_eq!(image_header(&grown).image_size, 0x31);
  assert_eq!(decode(&grown)[0].data, artifacts[0].data);
}

#[test]
fn preserves_opaque_bytes_when_capacity_grows() {
  let image = builder()
    .partition(0, 0x2000)
    .image_size(0x40)
    .trailer(vec![0xFF; 0x2000])
    .build();
  let mut artifacts = decode(&image);
  artifacts[0].data.extend_from_slice(&[0; UNIT]);
  let grown = N3dsCci.encode(image.clone(), &artifacts, None).unwrap();
  assert_eq!(image_header(&grown).image_size, 0x41);
  assert_eq!(
    &grown[HEADER_SIZE..FIRST_PARTITION_OFFSET as usize],
    &image[HEADER_SIZE..FIRST_PARTITION_OFFSET as usize]
  );
  assert_eq!(
    &grown[grown.len() - 0x2000..],
    &image[image.len() - 0x2000..]
  );
  assert_eq!(&grown[..0x100], &image[..0x100]);
}

#[test]
fn rejects_missing_extra_and_invalid_pristine() {
  let image = builder().partition(0, 0x2000).partition(1, 0x2000).build();
  let artifacts = decode(&image);
  assert!(
    N3dsCci
      .encode(image.clone(), &artifacts[..1], None)
      .is_err()
  );
  let mut extra = decode(&image);
  extra.push(DecodedArtifact {
    name: "cardinfo.bin".to_owned(),
    data: vec![0],
  });
  assert!(N3dsCci.encode(image, &extra, None).is_err());
  assert!(N3dsCci.encode(Vec::new(), &artifacts, None).is_err());
}

#[test]
fn rejects_empty_partition_replacement() {
  let image = builder().partition(0, 0x2000).build();
  let mut partitions = decode(&image);
  partitions[0].data.clear();
  assert!(N3dsCci.encode(image, &partitions, None).is_err());
}
