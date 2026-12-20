use super::*;
use crate::codecs::nintendo::compression::lz10::Lz10;
use crate::codecs::{Codec, CodecHandlingConfidence, DecodedArtifact};

const SOURCE: &[u8] = include_bytes!(concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/src/testing/fixtures/nintendo/nintendo_darc.arc"
));

fn decode(source: &[u8]) -> Vec<DecodedArtifact> {
  Darc.decode(source, None).unwrap()
}

fn encode(source: &[u8], artifacts: &[DecodedArtifact]) -> Vec<u8> {
  Darc.encode(source.to_vec(), artifacts, None).unwrap()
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
      "files/hi.txt",
      "files/data/pattern.bin",
      "files/data/nested/noise.bin"
    ]
  );
  assert_eq!(artifacts[0].data, b"hello, darc & sarc!\n");
  assert_eq!(
    artifacts[1].data,
    b"\x01\x02\x03\x04\x05\x06\x07\x08".repeat(160)
  );
  assert_eq!(artifacts[2].data.len(), 777);
}

#[test]
fn round_trips_the_third_party_archive() {
  let artifacts = decode(SOURCE);
  let metadata = extract_metadata(SOURCE).unwrap();
  assert!(metadata.dot_entry);
  assert_eq!(
    metadata
      .entries
      .iter()
      .filter(|entry| entry.kind == EntryKind::Folder)
      .count(),
    2
  );
  assert_eq!(encode(SOURCE, &artifacts), SOURCE);
}

#[test]
fn rebuilds_a_big_endian_archive() {
  let parsed = parse(SOURCE).unwrap();
  let mut source = SOURCE.to_vec();
  source[4..6].reverse();
  source[6..8].reverse();
  for field in source[8..HEADER_SIZE].as_chunks_mut::<4>().0 {
    field.reverse();
  }
  let table = parsed.header.table_offset as usize;
  for field in source[table..table + parsed.entries.len() * ENTRY_SIZE]
    .as_chunks_mut::<4>()
    .0
  {
    field.reverse();
  }
  for character in source[parsed.name_area_start..parsed.name_area_start + parsed.name_area_len]
    .as_chunks_mut::<2>()
    .0
  {
    character.reverse();
  }
  let mut artifacts = decode(&source);
  assert_same_files(&artifacts, &decode(SOURCE));
  assert_eq!(encode(&source, &artifacts), source);
  artifacts[0].data.extend_from_slice(&[0x5a; 100]);
  assert_same_files(&decode(&encode(&source, &artifacts)), &artifacts);
}

#[test]
fn grows_and_shrinks_files() {
  let mut artifacts = decode(SOURCE);
  artifacts[0].data = vec![0xA5; 101];
  artifacts[1].data.truncate(17);
  let rebuilt = encode(SOURCE, &artifacts);
  assert_same_files(&decode(&rebuilt), &artifacts);
  assert_eq!(encode(&rebuilt, &artifacts), rebuilt);
  assert!(extract_metadata(&rebuilt).unwrap().dot_entry);
}

#[test]
fn same_size_replacement_keeps_offsets() {
  let mut artifacts = decode(SOURCE);
  artifacts[0].data.fill(0x5A);
  let before = extract_metadata(SOURCE).unwrap();
  let rebuilt = encode(SOURCE, &artifacts);
  let after = extract_metadata(&rebuilt).unwrap();
  assert_same_files(&decode(&rebuilt), &artifacts);
  for (before, after) in before.entries.iter().zip(&after.entries) {
    assert_eq!(before.data_offset, after.data_offset);
  }
}

#[test]
fn preserves_padding_and_trailing_bytes() {
  let mut source = SOURCE.to_vec();
  let metadata = extract_metadata(&source).unwrap();
  let mut files: Vec<_> = metadata
    .entries
    .iter()
    .filter(|entry| entry.kind == EntryKind::File)
    .collect();
  files.sort_by_key(|entry| entry.data_offset);
  let gap_start = files
    .windows(2)
    .map(|pair| {
      (
        pair[0].data_offset.unwrap() as usize + pair[0].size.unwrap() as usize,
        pair[1].data_offset.unwrap() as usize,
      )
    })
    .find(|(end, next)| end < next)
    .unwrap()
    .0;
  source[gap_start] = 0xA5;
  source.extend_from_slice(&[0xBC, 0, 0]);
  let artifacts = decode(&source);
  assert_eq!(encode(&source, &artifacts), source);

  let mut modified = decode(&source);
  modified[0].data.extend_from_slice(&[0x11; 100]);
  let rebuilt = encode(&source, &modified);
  assert_same_files(&decode(&rebuilt), &modified);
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
fn rejects_missing_extra_and_renamed_files() {
  let artifacts = decode(SOURCE);
  assert!(Darc.encode(SOURCE.to_vec(), &artifacts[..2], None).is_err());

  let mut extra = decode(SOURCE);
  extra.push(DecodedArtifact {
    name: "files/extra.bin".to_owned(),
    data: b"extra".to_vec(),
  });
  assert!(Darc.encode(SOURCE.to_vec(), &extra, None).is_err());

  let mut renamed = decode(SOURCE);
  renamed[0].name = "files/renamed.txt".to_owned();
  assert!(Darc.encode(SOURCE.to_vec(), &renamed, None).is_err());
}

#[test]
fn requires_a_valid_pristine_archive() {
  let artifacts = decode(SOURCE);
  assert!(Darc.encode(Vec::new(), &artifacts, None).is_err());
  assert!(
    Darc
      .encode(b"not a DARC".to_vec(), &artifacts, None)
      .is_err()
  );
}

#[test]
fn detects_valid_archives() {
  assert_eq!(
    Darc.can_handle(SOURCE).unwrap(),
    CodecHandlingConfidence::Certain
  );
  assert_eq!(
    Darc.can_handle(b"not a DARC").unwrap(),
    CodecHandlingConfidence::No
  );
}

#[test]
fn lz10_preset_rebuilds_the_nested_archive() {
  let preset = Lz10.preset_args("darc", None).unwrap();
  let compressed = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/nintendo/nintendo_darc.lz10"
  ));
  let artifacts = Lz10.decode(compressed, Some(&preset)).unwrap();
  assert_same_files(&artifacts, &decode(SOURCE));
  let rebuilt = Lz10
    .encode(compressed.to_vec(), &artifacts, Some(&preset))
    .unwrap();
  assert_same_files(&Lz10.decode(&rebuilt, Some(&preset)).unwrap(), &artifacts);
}
