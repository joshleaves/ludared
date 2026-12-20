use super::*;
use crate::codecs::nintendo::compression::lz11::Lz11;
use crate::codecs::{Codec, CodecHandlingConfidence, DecodedArtifact};

const SOURCE: &[u8] = include_bytes!(concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/src/testing/fixtures/nintendo/nintendo_sarc.sarc"
));

fn decode(source: &[u8]) -> Vec<DecodedArtifact> {
  Sarc.decode(source, None).unwrap()
}

fn encode(source: &[u8], artifacts: &[DecodedArtifact]) -> Vec<u8> {
  Sarc.encode(source.to_vec(), artifacts, None).unwrap()
}

fn assert_same_files(actual: &[DecodedArtifact], expected: &[DecodedArtifact]) {
  assert_eq!(actual.len(), expected.len());
  for (actual, expected) in actual.iter().zip(expected) {
    assert_eq!(actual.name, expected.name);
    assert_eq!(actual.data, expected.data);
  }
}

#[test]
fn decodes_only_contained_files() {
  let artifacts = decode(SOURCE);
  let names: Vec<_> = artifacts
    .iter()
    .map(|artifact| artifact.name.as_str())
    .collect();
  assert_eq!(
    names,
    [
      "files/data/pattern.bin",
      "files/hi.txt",
      "files/data/nested/noise.bin"
    ]
  );
  assert_eq!(
    artifacts[0].data,
    b"\x01\x02\x03\x04\x05\x06\x07\x08".repeat(160)
  );
  assert_eq!(artifacts[1].data, b"hello, darc & sarc!\n");
  assert_eq!(artifacts[2].data.len(), 777);
}

#[test]
fn round_trips_the_third_party_archive() {
  let artifacts = decode(SOURCE);
  assert_eq!(encode(SOURCE, &artifacts), SOURCE);
}

#[test]
fn rebuilds_a_big_endian_archive() {
  let parsed = parse(SOURCE).unwrap();
  let mut source = SOURCE.to_vec();
  source[4..6].reverse();
  source[6..8].reverse();
  source[8..12].reverse();
  source[12..16].reverse();
  source[16..18].reverse();
  source[18..20].reverse();
  let sfat = parsed.header.sfat_offset;
  source[sfat + 4..sfat + 6].reverse();
  source[sfat + 6..sfat + 8].reverse();
  source[sfat + 8..sfat + 12].reverse();
  let nodes = sfat + parsed.header.sfat_header_size as usize;
  for field in source[nodes..nodes + parsed.nodes.len() * NODE_SIZE]
    .as_chunks_mut::<4>()
    .0
  {
    field.reverse();
  }
  let sfnt = parsed.header.sfnt_offset;
  source[sfnt + 4..sfnt + 6].reverse();
  source[sfnt + 6..sfnt + 8].reverse();
  let mut artifacts = decode(&source);
  assert_same_files(&artifacts, &decode(SOURCE));
  assert_eq!(encode(&source, &artifacts), source);
  artifacts[0].data.extend_from_slice(&[0x5a; 100]);
  assert_same_files(&decode(&encode(&source, &artifacts)), &artifacts);
}

#[test]
fn grows_and_shrinks_files() {
  let mut artifacts = decode(SOURCE);
  artifacts[0].data.truncate(19);
  artifacts[1].data = vec![0xA5; 301];
  let rebuilt = encode(SOURCE, &artifacts);
  assert_same_files(&decode(&rebuilt), &artifacts);
  assert_eq!(encode(&rebuilt, &artifacts), rebuilt);
  let old = extract_metadata(SOURCE).unwrap();
  let new = extract_metadata(&rebuilt).unwrap();
  for (old, new) in old.nodes.iter().zip(new.nodes) {
    assert_eq!(old.hash, new.hash);
    assert_eq!(old.attributes, new.attributes);
  }
}

#[test]
fn same_size_replacement_keeps_offsets() {
  let mut artifacts = decode(SOURCE);
  artifacts[0].data.fill(0x5A);
  let rebuilt = encode(SOURCE, &artifacts);
  let old = extract_metadata(SOURCE).unwrap();
  let new = extract_metadata(&rebuilt).unwrap();
  assert_same_files(&decode(&rebuilt), &artifacts);
  for (old, new) in old.nodes.iter().zip(new.nodes) {
    assert_eq!(old.data_start, new.data_start);
    assert_eq!(old.data_end, new.data_end);
  }
}

#[test]
fn preserves_padding_and_trailing_bytes() {
  let mut source = SOURCE.to_vec();
  let metadata = extract_metadata(&source).unwrap();
  let mut ranges: Vec<_> = metadata
    .nodes
    .iter()
    .map(|node| (node.data_start, node.data_end))
    .collect();
  ranges.sort_unstable();
  let gap = ranges
    .windows(2)
    .find(|pair| pair[0].1 < pair[1].0)
    .unwrap();
  let offset = metadata.data_offset as usize + gap[0].1 as usize;
  source[offset] = 0xA5;
  source.extend_from_slice(&[0xBC, 0, 0]);
  let artifacts = decode(&source);
  assert_eq!(encode(&source, &artifacts), source);

  let mut changed = decode(&source);
  changed[1].data.extend_from_slice(&[0x11; 300]);
  let rebuilt = encode(&source, &changed);
  assert_same_files(&decode(&rebuilt), &changed);
  assert!(rebuilt.ends_with(&[0xBC, 0, 0]));
  assert!(
    extract_metadata(&rebuilt)
      .unwrap()
      .gaps
      .iter()
      .any(|gap| { decode_hex(&gap.data, "gap").unwrap().contains(&0xA5) })
  );
}

#[test]
fn preserves_unnamed_nodes() {
  let mut source = SOURCE.to_vec();
  let header_size = Endian::Little.read_u16(&source, 0x04).unwrap() as usize;
  let sfat_header_size = Endian::Little
    .read_u16(&source, header_size + 0x04)
    .unwrap() as usize;
  let attributes_offset = header_size + sfat_header_size + 4;
  let attributes = Endian::Little.read_u32(&source, attributes_offset).unwrap() & !HAS_NAME;
  source[attributes_offset..attributes_offset + 4].copy_from_slice(&attributes.to_le_bytes());
  let artifacts = decode(&source);
  assert!(artifacts[0].name.starts_with("files/_sarc_unnamed_"));
  assert_eq!(encode(&source, &artifacts), source);
}

#[test]
fn rejects_missing_extra_and_renamed_files() {
  let artifacts = decode(SOURCE);
  assert!(Sarc.encode(SOURCE.to_vec(), &artifacts[..2], None).is_err());
  let mut extra = decode(SOURCE);
  extra.push(DecodedArtifact {
    name: "files/extra.bin".to_owned(),
    data: b"extra".to_vec(),
  });
  assert!(Sarc.encode(SOURCE.to_vec(), &extra, None).is_err());
  let mut renamed = decode(SOURCE);
  renamed[0].name = "files/renamed.bin".to_owned();
  assert!(Sarc.encode(SOURCE.to_vec(), &renamed, None).is_err());
}

#[test]
fn requires_a_valid_pristine_archive() {
  let artifacts = decode(SOURCE);
  assert!(Sarc.encode(Vec::new(), &artifacts, None).is_err());
  assert!(
    Sarc
      .encode(b"not a SARC".to_vec(), &artifacts, None)
      .is_err()
  );
}

#[test]
fn detects_valid_archives() {
  assert_eq!(
    Sarc.can_handle(SOURCE).unwrap(),
    CodecHandlingConfidence::Certain
  );
  assert_eq!(
    Sarc.can_handle(b"not a SARC").unwrap(),
    CodecHandlingConfidence::No
  );
}

#[test]
fn lz11_preset_rebuilds_the_nested_archive() {
  let preset = Lz11.preset_args("sarc", None).unwrap();
  let compressed = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/nintendo/nintendo_sarc.lz11"
  ));
  let artifacts = Lz11.decode(compressed, Some(&preset)).unwrap();
  assert_same_files(&artifacts, &decode(SOURCE));
  let rebuilt = Lz11
    .encode(compressed.to_vec(), &artifacts, Some(&preset))
    .unwrap();
  assert_same_files(&Lz11.decode(&rebuilt, Some(&preset)).unwrap(), &artifacts);
}
