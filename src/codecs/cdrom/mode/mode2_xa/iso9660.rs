use super::{
  Codec, CodecError, DecodedArtifact, FORM1_USER_SIZE, FORM2_USER_SIZE, LEAD_IN_FRAMES,
  Mode2XaCodecArgs, RAW_SECTOR_SIZE, SUBHEADER_SIZE, ecc_tables, encode_sector, is_form2,
};
use crate::codecs::cdrom::filesystem::iso9660::Iso9660;
use crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries;
use crate::codecs::cdrom::filesystem::iso9660::metadata::IsoMetadata;
use crate::codecs::cdrom::filesystem::iso9660::volume as iso_volume;
use std::collections::{HashMap, HashSet};

const EXTRA: usize = FORM2_USER_SIZE - FORM1_USER_SIZE;

fn err(message: impl Into<String>) -> CodecError {
  CodecError::Message(message.into())
}

fn sectors(length: usize) -> usize {
  length.div_ceil(FORM1_USER_SIZE)
}

fn iso_metadata(data: &[u8]) -> Result<IsoMetadata, CodecError> {
  let reading = iso_volume::read_layout(data, OutOfBoundsEntries::Preserve)?;
  Ok(IsoMetadata {
    volume_identifier: reading.volume_identifier,
    file_order: reading.files.into_iter().map(|file| file.name).collect(),
    layout: reading.layout,
  })
}

// Canonical mastering convention observed in Fuuraiki.
fn default_file_submode(last: bool) -> u8 {
  if last { 0x89 } else { 0x08 }
}

fn default_iso_submode(index: usize, metadata: &IsoMetadata) -> u8 {
  if index == 16 {
    return 0x09;
  }
  if index == 17 {
    return 0x89;
  }
  let table = &metadata.layout.path_table;
  let table_sectors = sectors(table.size());
  for start in [
    table.l_sector,
    table.m_sector,
    table.optional_l_sector,
    table.optional_m_sector,
  ] {
    if start != 0 && index >= start as usize && index < start as usize + table_sectors {
      return 0x89;
    }
  }
  for directory in &metadata.layout.directories {
    let start = directory.extent as usize;
    let count = sectors(directory.length as usize);
    if count != 0 && index == start + count - 1 {
      return 0x89;
    }
  }
  0x08
}

// A file's logical ISO extent always counts 2048-byte blocks, including Form 2.
fn file_ranges(
  metadata: &IsoMetadata,
  image_sectors: usize,
) -> Result<Vec<(String, usize, usize)>, CodecError> {
  let mut ranges = Vec::new();
  let mut used = HashSet::new();
  for directory in &metadata.layout.directories {
    for record in &directory.records {
      if !record.is_file() {
        continue;
      }
      let name = if directory.path.is_empty() {
        record.artifact_name().to_owned()
      } else {
        format!("{}/{}", directory.path, record.artifact_name())
      };
      if !used.insert(name.clone()) {
        return Err(err(format!("Duplicate ISO file: {name}")));
      }
      let start = record.extent as usize;
      let count = sectors(record.length as usize);
      if start >= image_sectors {
        continue;
      } // Out-of-bounds file: ISO codec preserves its record.
      if start
        .checked_add(count)
        .is_none_or(|end| end > image_sectors)
      {
        return Err(err(format!("File {name} crosses the image boundary")));
      }
      ranges.push((name, start, count));
    }
  }
  let mut occupied = HashSet::new();
  for (name, start, count) in &ranges {
    for index in *start..*start + *count {
      if !occupied.insert(index) {
        return Err(err(format!(
          "Overlapping ISO file extent: {name}, sector {index}"
        )));
      }
    }
  }
  Ok(ranges)
}

pub(super) fn decode_xa_iso9660(
  user_data: &[u8],
  xa_data: &HashMap<usize, [u8; EXTRA]>,
  xa_subheaders: &[u8],
) -> Result<Vec<DecodedArtifact>, CodecError> {
  if !user_data.len().is_multiple_of(FORM1_USER_SIZE)
    || xa_subheaders.len() != user_data.len() / FORM1_USER_SIZE * SUBHEADER_SIZE
  {
    return Err(err("XA data/subheader length mismatch"));
  }
  let count = user_data.len() / FORM1_USER_SIZE;
  let mut iso = Iso9660.decode(user_data, None)?;
  let metadata = iso_metadata(user_data)?;
  let ranges = file_ranges(&metadata, count)?;
  for (name, start, n) in &ranges {
    let file = iso
      .iter_mut()
      .find(|artifact| artifact.name == *name)
      .ok_or_else(|| err(format!("ISO file artifact missing: {name}")))?;
    let headers = &xa_subheaders.as_chunks::<4>().0[*start..*start + *n];
    if headers
      .iter()
      .all(|h| !is_form2(h) && h[0] == headers[0][0])
    {
      continue;
    }
    let mut expanded = Vec::with_capacity(file.data.len() + n * EXTRA);
    let file_number = xa_subheaders[start * 4];
    for local in 0..*n {
      let index = start + local;
      let sub = &xa_subheaders[index * 4..index * 4 + 4];
      if sub[0] != file_number {
        return Err(err(format!(
          "File number varies inside {name} at sector {index}"
        )));
      }
      let offset = local * FORM1_USER_SIZE;
      let end = (offset + FORM1_USER_SIZE).min(file.data.len());
      if offset < end {
        expanded.extend_from_slice(&file.data[offset..end]);
      }
      if is_form2(sub) {
        let extra = xa_data
          .get(&index)
          .ok_or_else(|| err(format!("Missing Form 2 data at {index}")))?;
        // Preserve the 276-byte extension after the full 2048-byte sector prefix.
        // ISO9660 files with a partial final Form 2 sector cannot be represented losslessly here.
        if end != offset + FORM1_USER_SIZE {
          return Err(err(format!(
            "Partial final Form 2 sector in {name} is unsupported"
          )));
        }
        expanded.extend_from_slice(extra);
      }
    }
    file.data = expanded;
  }
  Ok(iso)
}

fn payload_size(sub: [u8; 3]) -> usize {
  if sub[1] & 0x20 == 0 {
    FORM1_USER_SIZE
  } else {
    FORM2_USER_SIZE
  }
}

// Find the shortest repeating prefix in linear time. Require two complete
// observations, except for a single sector which defines a homogeneous file.
fn period(subs: &[[u8; 3]]) -> Option<usize> {
  let mut prefix = vec![0; subs.len()];
  for i in 1..subs.len() {
    let mut matched = prefix[i - 1];
    while matched > 0 && subs[matched] != subs[i] {
      matched = prefix[matched - 1];
    }
    prefix[i] = matched + usize::from(subs[matched] == subs[i]);
  }
  let length = subs.len() - prefix.last()?;
  (length == 1 || length <= subs.len() / 2).then_some(length)
}

fn resized_headers(
  original: &[[u8; 3]],
  bytes: usize,
  name: &str,
) -> Result<Vec<[u8; 3]>, CodecError> {
  let mut subs = original.to_vec();
  let total: usize = subs.iter().copied().map(payload_size).sum();
  let last = subs
    .last_mut()
    .ok_or_else(|| err(format!("Missing XA headers for {name}")))?;
  if bytes <= total && bytes > total - payload_size(*last) {
    return Ok(subs);
  }
  // EOF and a terminal EOR belong to the end of the stream, not to the loop.
  let terminal = last[1] & 0x81;
  if bytes <= total {
    let mut remaining = bytes;
    subs.retain(|&sub| {
      let keep = remaining != 0;
      remaining = remaining.saturating_sub(payload_size(sub));
      keep
    });
    if let Some(last) = subs.last_mut() {
      last[1] |= terminal;
    }
    return Ok(subs);
  }
  last[1] &= !0x80;
  let stride = period(&subs)
    .or_else(|| {
      subs.last_mut()?[1] &= !1;
      period(&subs)
    })
    .ok_or_else(|| err(format!("Cannot resize irregular XA interleaving in {name}")))?;
  if subs.len() == 1 {
    subs[0][1] &= !1;
  }
  let mut left = bytes;
  let mut count = 0;
  while left != 0 {
    let sub = subs[count % stride];
    if count == subs.len() {
      subs.push(sub);
    }
    left = left.saturating_sub(payload_size(sub));
    count += 1;
  }
  subs.truncate(count);
  if let Some(last) = subs.last_mut() {
    last[1] |= terminal;
  }
  Ok(subs)
}

pub(super) fn encode_xa_iso9660(
  pristine_logical: Vec<u8>,
  xa_data: &HashMap<usize, [u8; EXTRA]>,
  subheaders: &[u8],
  artifacts: &[DecodedArtifact],
  args: &Mode2XaCodecArgs,
) -> Result<Vec<u8>, CodecError> {
  let original_metadata = iso_metadata(&pristine_logical)?;
  let old_count = pristine_logical.len() / FORM1_USER_SIZE;
  let mut covered = vec![false; old_count];
  let mut old_by_name = HashMap::new();
  for (name, start, n) in file_ranges(&original_metadata, old_count)? {
    covered[start..start + n].fill(true);
    old_by_name.insert(name, (start, n));
  }
  let overrides: Vec<_> = subheaders
    .as_chunks::<4>()
    .0
    .iter()
    .enumerate()
    .filter(|(index, sub)| {
      !covered[*index]
        && **sub
          != [
            0,
            0,
            default_iso_submode(*index, &original_metadata),
            0,
          ]
    })
    .collect();
  let mut logical_artifacts = Vec::new();
  let mut extra_by_file: HashMap<String, Vec<(usize, [u8; EXTRA])>> = HashMap::new();
  let mut sub_by_file: HashMap<String, Vec<[u8; 3]>> = HashMap::new();
  for artifact in artifacts {
    let name = &artifact.name;
    let mut logical = std::borrow::Cow::Borrowed(artifact.data.as_slice());
    let mut extras = Vec::new();
    let mut subs = Vec::new();
    if let Some(&(start, n)) = old_by_name.get(name)
      && n > 0
    {
      let headers = &subheaders.as_chunks::<4>().0[start..start + n];
      if headers.iter().any(|h| h[0] != headers[0][0]) {
        return Err(err(format!("File number varies inside {name}")));
      }
      let original: Vec<_> = headers.iter().map(|h| [h[1], h[2], h[3]]).collect();
      subs = resized_headers(&original, artifact.data.len(), name)?;
      if subs.iter().all(|&sub| payload_size(sub) == FORM1_USER_SIZE) {
        sub_by_file.insert(name.clone(), subs);
        logical_artifacts.push(crate::codecs::cdrom::filesystem::iso9660::IsoFile::from(
          artifact,
        ));
        continue;
      }
      let mut prefix_bytes = Vec::with_capacity(subs.len() * FORM1_USER_SIZE);
      let mut remaining = artifact.data.as_slice();
      for (local, sub) in subs.iter().enumerate() {
        let size = payload_size(*sub);
        if size == FORM2_USER_SIZE && remaining.len() < size {
          return Err(err(format!("Partial Form 2 payload unsupported: {name}")));
        }
        let (payload, rest) = remaining.split_at(size.min(remaining.len()));
        let (prefix, extra) = payload.split_at(payload.len().min(FORM1_USER_SIZE));
        prefix_bytes.extend_from_slice(prefix);
        if !extra.is_empty() {
          extras.push((
            local,
            extra
              .try_into()
              .map_err(|_| err("Invalid Form 2 payload"))?,
          ));
        }
        remaining = rest;
      }
      logical = std::borrow::Cow::Owned(prefix_bytes);
    }
    if !extras.is_empty() {
      extra_by_file.insert(name.clone(), extras);
    }
    if !subs.is_empty() {
      sub_by_file.insert(name.clone(), subs);
    }
    logical_artifacts.push(crate::codecs::cdrom::filesystem::iso9660::IsoFile {
      name,
      data: logical,
    });
  }
  // Use shift to preserve the relative order of physical regions when files grow.
  // The metadata is re-decoded after rebuilding to discover updated extents.
  let iso_args = r#"{"placement":"shift"}"#;
  let (rebuilt, _) =
    Iso9660::encode_with_opaque_moves(&pristine_logical, logical_artifacts, Some(iso_args))?;
  drop(pristine_logical);
  if !rebuilt.len().is_multiple_of(FORM1_USER_SIZE) {
    return Err(err("Rebuilt ISO has partial sectors"));
  }
  let count = rebuilt.len() / FORM1_USER_SIZE;
  let new_metadata = iso_metadata(&rebuilt)?;
  let ranges = file_ranges(&new_metadata, count)?;
  let mut headers = vec![[0u8, 0, 0x08, 0]; count];
  let mut form2_extras = HashMap::<usize, [u8; EXTRA]>::new();
  let mut covered = vec![false; count];
  for (index, header) in headers.iter_mut().enumerate() {
    header[2] = default_iso_submode(index, &new_metadata);
  }

  for (name, start, n) in &ranges {
    let number = old_by_name
      .get(name)
      .filter(|(_, count)| *count != 0)
      .map_or(0, |(sector, _)| subheaders[sector * 4]);
    let subs = sub_by_file.get(name);
    for local in 0..*n {
      let index = start + local;
      covered[index] = true;
      let triple = subs.and_then(|v| v.get(local)).copied().unwrap_or_else(|| {
        [
          0,
          default_file_submode(local + 1 == *n),
          0,
        ]
      });
      headers[index] = [
        number,
        triple[0],
        triple[1],
        triple[2],
      ];
    }
    if let Some(extras) = extra_by_file.get(name) {
      for (local, extra) in extras {
        form2_extras.insert(start + local, *extra);
      }
    }
  }

  // Sector overrides are anchored to physical locations. If ISO layout changed,
  // translating arbitrary non-file regions is ambiguous: refuse rather than corrupt.
  if (original_metadata.layout.image_sectors as usize != count
    || ranges
      .iter()
      .any(|(name, start, _)| old_by_name.get(name).is_some_and(|(old, _)| old != start)))
    && !overrides.is_empty()
  {
    return Err(err(
      "Cannot safely relocate absolute XA sector overrides after ISO layout changes",
    ));
  }
  for (index, header) in overrides {
    if index >= count || covered[index] {
      return Err(err(format!(
        "Invalid or overlapping sector override: {index}"
      )));
    }
    headers[index] = *header;
    if let Some(extra) = xa_data.get(&index) {
      form2_extras.insert(index, *extra);
    }
  }
  let (forward, backward) = ecc_tables();
  let mut output = Vec::with_capacity(count * RAW_SECTOR_SIZE);
  for (index, sub) in headers.iter().enumerate() {
    let index_u32 = u32::try_from(index).map_err(|_| err("Too many sectors"))?;
    let frame = args
      .start_lba
      .checked_add(index_u32)
      .and_then(|n| n.checked_add(LEAD_IN_FRAMES))
      .ok_or_else(|| err("Sector address overflow"))?;
    let logical = &rebuilt[index * FORM1_USER_SIZE..(index + 1) * FORM1_USER_SIZE];
    let sector = if is_form2(sub) {
      let mut payload = [0u8; FORM2_USER_SIZE];
      payload[..FORM1_USER_SIZE].copy_from_slice(logical);
      if let Some(extra) = form2_extras.get(&index) {
        payload[FORM1_USER_SIZE..].copy_from_slice(extra);
      }
      encode_sector(frame, sub, &payload, &forward, &backward)
    } else {
      encode_sector(frame, sub, logical, &forward, &backward)
    }
    .map_err(CodecError::Message)?;
    output.extend_from_slice(&sector);
  }
  Ok(output)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::codecs::cdrom::mode::mode2_xa::Mode2Xa;

  const SOURCE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testing/fixtures/cdrom/mode2_xa_golden.bin"
  ));

  #[test]
  fn exposes_only_real_files_when_a_sidecar_name_collides() {
    let args = Some(r#"{"filesystem":"iso9660"}"#);
    let mut raw = Mode2Xa.decode(SOURCE, None).unwrap();
    let data = &mut raw[0].data;
    // Keep the record sizes intact. The unused identifier bytes become system use.
    for (old, new) in [
      ("FORM2.BIN;1", "STREAM;1"),
      ("FORM1.BIN;1", "STREAM.XA;1"),
    ] {
      let start = data
        .windows(old.len())
        .position(|w| w == old.as_bytes())
        .unwrap();
      data[start - 1] = u8::try_from(new.len()).unwrap();
      data[start..start + old.len()].fill(0);
      data[start..start + new.len()].copy_from_slice(new.as_bytes());
    }
    let source = Mode2Xa.encode(SOURCE.to_vec(), &raw, None).unwrap();
    let files = Mode2Xa.decode(&source, args).unwrap();
    assert_eq!(files.iter().filter(|f| f.name == "XA/STREAM.XA").count(), 1);
    let rebuilt = Mode2Xa.encode(source, &files, args).unwrap();
    let decoded = Mode2Xa.decode(&rebuilt, args).unwrap();
    assert_eq!(decoded.len(), files.len());
    for (actual, expected) in decoded.iter().zip(&files) {
      assert_eq!(actual.name, expected.name);
      assert_eq!(actual.data, expected.data);
    }
  }

  #[test]
  fn shrinks_irregular_interleaving_to_a_known_prefix() {
    let audio = [1, 0x24, 0x11];
    let data = [2, 0x08, 0];
    let end = [2, 0x89, 0];
    let original = [
      audio,
      data,
      data,
      end,
    ];
    let kept = FORM2_USER_SIZE + FORM1_USER_SIZE;
    assert_eq!(
      resized_headers(&original, kept, "mixed").unwrap(),
      [audio, end]
    );
  }

  #[test]
  fn grows_a_form1_file_with_original_xa_headers() {
    let args = r#"{"filesystem":"iso9660"}"#;
    let mut artifacts = Mode2Xa.decode(SOURCE, Some(args)).unwrap();
    let file = artifacts
      .iter_mut()
      .find(|artifact| artifact.name == "XA/FORM1.BIN")
      .unwrap();
    file.data.extend(std::iter::repeat_n(0x5a, FORM1_USER_SIZE));
    let expected = file.data.clone();
    let rebuilt = Mode2Xa
      .encode(SOURCE.to_vec(), &artifacts, Some(args))
      .unwrap();
    let decoded = Mode2Xa.decode(&rebuilt, Some(args)).unwrap();
    assert_eq!(
      decoded
        .iter()
        .find(|artifact| artifact.name == "XA/FORM1.BIN")
        .unwrap()
        .data,
      expected
    );
  }

  #[test]
  fn resizes_form2_and_moves_terminal_flags() {
    let args = Some(r#"{"filesystem":"iso9660"}"#);
    let mut source = SOURCE.to_vec();
    for count in [4, 2, 1] {
      let mut files = Mode2Xa.decode(&source, args).unwrap();
      let file = files.iter_mut().find(|f| f.name == "XA/FORM2.BIN").unwrap();
      file.data = (1..=count).flat_map(|i| vec![i; FORM2_USER_SIZE]).collect();
      let expected = file.data.clone();
      source = Mode2Xa.encode(source, &files, args).unwrap();
      let decoded = Mode2Xa.decode(&source, args).unwrap();
      assert_eq!(
        decoded
          .iter()
          .find(|f| f.name == "XA/FORM2.BIN")
          .unwrap()
          .data,
        expected
      );
      let headers: Vec<_> = source
        .as_chunks::<RAW_SECTOR_SIZE>()
        .0
        .iter()
        .filter(|s| s[16] == 3)
        .map(|s| &s[16..20])
        .collect();
      assert_eq!(headers.len(), usize::from(count));
      for (i, header) in headers.iter().enumerate() {
        assert_eq!(
          *header,
          [
            3,
            1,
            if i + 1 == headers.len() { 0xa9 } else { 0x28 },
            0
          ]
        );
      }
    }
  }

  #[test]
  fn repeats_mixed_sectors_and_refuses_ambiguous_growth() {
    let a = [1, 0x24, 0x11];
    let b = [2, 0x08, 0];
    let end = [2, 0x89, 0];
    let pair = FORM1_USER_SIZE + FORM2_USER_SIZE;
    assert_eq!(
      resized_headers(&[a, b, a, end], 3 * pair, "mixed").unwrap(),
      [a, b, a, b, a, end]
    );
    assert_eq!(
      resized_headers(&[a, b, a, end], pair, "mixed").unwrap(),
      [a, end]
    );
    assert!(resized_headers(&[a, b, b, end], 3 * pair, "mixed").is_err());
  }

  #[test]
  fn grows_a_mixed_track_without_losing_form2_extensions() {
    let args = Some(r#"{"filesystem":"iso9660"}"#);
    let mut files = Mode2Xa.decode(SOURCE, args).unwrap();
    files
      .iter_mut()
      .find(|f| f.name == "XA/FORM2.BIN")
      .unwrap()
      .data
      .resize(4 * FORM2_USER_SIZE, 0x55);
    let mut source = Mode2Xa.encode(SOURCE.to_vec(), &files, args).unwrap();
    let (forward, backward) = ecc_tables();
    // Alternate complete Form 2 audio and Form 1 data with different channels.
    let mut sectors = source
      .as_chunks_mut::<RAW_SECTOR_SIZE>()
      .0
      .iter_mut()
      .enumerate()
      .filter(|(_, s)| s[16] == 3);
    for mode in [
      0x24,
      0x08,
      0x24,
      0x89,
    ] {
      let (index, sector) = sectors.next().unwrap();
      let sub = if mode == 0x24 {
        [3, 1, mode, 0x11]
      } else {
        [3, 2, mode, 0]
      };
      let data = vec![
        mode;
        if mode == 0x24 {
          FORM2_USER_SIZE
        } else {
          FORM1_USER_SIZE
        }
      ];
      *sector = encode_sector(
        LEAD_IN_FRAMES + u32::try_from(index).unwrap(),
        &sub,
        &data,
        &forward,
        &backward,
      )
      .unwrap();
    }
    let mut files = Mode2Xa.decode(&source, args).unwrap();
    let file = files.iter_mut().find(|f| f.name == "XA/FORM2.BIN").unwrap();
    file.data.extend(vec![0xa7; FORM2_USER_SIZE]);
    file.data.extend(vec![0xf3; FORM1_USER_SIZE]);
    let expected = file.data.clone();
    let rebuilt = Mode2Xa.encode(source, &files, args).unwrap();
    let mut decoded = Mode2Xa.decode(&rebuilt, args).unwrap();
    let file = decoded
      .iter_mut()
      .find(|f| f.name == "XA/FORM2.BIN")
      .unwrap();
    assert_eq!(file.data, expected);
    let headers: Vec<_> = rebuilt
      .as_chunks::<RAW_SECTOR_SIZE>()
      .0
      .iter()
      .filter(|s| s[16] == 3)
      .map(|s| &s[17..20])
      .collect();
    assert_eq!(
      headers,
      [
        [1, 0x24, 0x11],
        [2, 8, 0],
        [1, 0x24, 0x11],
        [2, 8, 0],
        [1, 0x24, 0x11],
        [2, 0x89, 0]
      ]
    );
    file.data.push(0);
    assert!(
      Mode2Xa
        .encode(rebuilt, &decoded, args)
        .unwrap_err()
        .to_string()
        .contains("Partial Form 2")
    );
  }
}
