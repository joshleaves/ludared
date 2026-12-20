//! UDF file writes and preservation of bytes outside logical file contents.
use std::collections::BTreeMap;

use super::metadata::FileLayout;
use super::volume::TAG_FILE_ENTRY;
use super::volume::UdfReading;
use super::volume::check_tag;
use super::volume::u16_at;
use super::volume::udf_crc16;
use crate::codecs::DecodedArtifact;
use crate::codecs::cdrom::common::BLOCK_SIZE;
use crate::codecs::cdrom::filesystem::iso9660::OpaqueMove;
use crate::codecs::errors::CodecError;

pub(super) fn validate_rebuilt_udf_files(
  metadata_files: &[FileLayout],
  supplied: &BTreeMap<&str, &DecodedArtifact>,
  rebuilt: &UdfReading,
  image: &[u8],
) -> Result<(), CodecError> {
  for layout in metadata_files
    .iter()
    .filter(|file| !file.file_entry_offsets.is_empty())
  {
    let expected = supplied[layout.artifact.as_str()];
    let actual = rebuilt
      .files
      .iter()
      .find(|file| file.path == layout.artifact || file.aliases.contains(&layout.artifact))
      .ok_or_else(|| {
        CodecError::Message(format!("Rebuilt UDF image lost file '{}'", layout.artifact))
      })?;
    let mut remaining = expected.data.as_slice();
    if actual.length != remaining.len()
      || actual.extents != layout.extents
      || !super::volume::chunks(image, &actual.extents, actual.length).all(|chunk| {
        let Some(rest) = remaining.strip_prefix(chunk) else {
          return false;
        };
        remaining = rest;
        true
      })
      || !remaining.is_empty()
    {
      return Err(CodecError::Message(format!(
        "Rebuilt UDF file '{}' does not match its artifact bytes and recorded allocation",
        layout.artifact
      )));
    }
  }
  Ok(())
}

fn moved_opaque_offset(offset: u64, opaque_moves: &[OpaqueMove]) -> Result<u64, CodecError> {
  for &OpaqueMove { old, new, length } in opaque_moves {
    let end = old
      .checked_add(length as u64)
      .ok_or_else(|| CodecError::Message("ISO opaque range overflows".to_owned()))?;
    if (old..end).contains(&offset) {
      return new
        .checked_add(offset - old)
        .ok_or_else(|| CodecError::Message("Moved UDF offset overflows".to_owned()));
    }
  }
  Err(CodecError::Message(format!(
    "UDF descriptor at byte {offset} is not in an ISO opaque region"
  )))
}

pub(super) fn relocate_file_entries(
  image: &mut [u8],
  original: &UdfReading,
  files: &mut [FileLayout],
  opaque_moves: &[OpaqueMove],
) -> Result<u32, CodecError> {
  let mut partition_end = original
    .partition_start
    .checked_add(original.partition_length)
    .ok_or_else(|| CodecError::Message("UDF partition end exceeds 32 bits".to_owned()))?;
  for source in &original.files {
    let file = files
      .iter_mut()
      .find(|file| file.artifact == source.path)
      .ok_or_else(|| CodecError::Message(format!("Missing UDF file '{}'", source.path)))?;
    let [old_entry] = source.file_entry_offsets.as_slice() else {
      return Err(CodecError::Message(format!(
        "UDF file '{}' needs one File Entry to relocate",
        source.path
      )));
    };
    let new_entry = moved_opaque_offset(*old_entry, opaque_moves)?;
    let entry_block = u32::try_from(new_entry / BLOCK_SIZE as u64)
      .map_err(|_| CodecError::Message("UDF File Entry block exceeds 32 bits".to_owned()))?;
    let relative = entry_block
      .checked_sub(original.partition_start)
      .ok_or_else(|| CodecError::Message("UDF File Entry moved before its partition".to_owned()))?;
    partition_end = partition_end.max(
      entry_block
        .checked_add(1)
        .ok_or_else(|| CodecError::Message("UDF partition end exceeds 32 bits".to_owned()))?,
    );
    let start = usize::try_from(new_entry)?;
    let descriptor = image.get_mut(start..start + BLOCK_SIZE).ok_or_else(|| {
      CodecError::Message("Moved UDF File Entry lies outside the image".to_owned())
    })?;
    check_tag(descriptor, TAG_FILE_ENTRY)?;
    descriptor[12..16].copy_from_slice(&relative.to_le_bytes());
    refresh_tag(descriptor)?;
    file.file_entry_offsets = vec![new_entry];

    for &old_identifier in &source.identifier_offsets {
      let new_identifier = moved_opaque_offset(old_identifier, opaque_moves)?;
      let start = usize::try_from(new_identifier)?;
      let block = u32::try_from(start / BLOCK_SIZE)
        .map_err(|_| CodecError::Message("UDF directory block exceeds 32 bits".to_owned()))?;
      let location = block.checked_sub(original.partition_start).ok_or_else(|| {
        CodecError::Message("UDF directory moved before its partition".to_owned())
      })?;
      let block_end = (start / BLOCK_SIZE + 1) * BLOCK_SIZE;
      let record = image.get_mut(start..block_end).ok_or_else(|| {
        CodecError::Message("Moved UDF identifier lies outside the image".to_owned())
      })?;
      check_tag(record, super::volume::TAG_FILE_IDENTIFIER)?;
      record[12..16].copy_from_slice(&location.to_le_bytes());
      record[24..28].copy_from_slice(&relative.to_le_bytes());
      refresh_tag(record)?;
    }
  }
  Ok(partition_end)
}

pub(super) fn write_file_extents(
  image: &mut [u8],
  file: &FileLayout,
  data: &[u8],
) -> Result<(), CodecError> {
  let mut cursor = 0usize;
  let mut old_remaining = file.length;
  for extent in &file.extents {
    let count = extent.length.min(data.len().saturating_sub(cursor));
    let old_count = extent.length.min(old_remaining);
    if count == 0 && old_count == 0 {
      continue;
    }
    let start = usize::try_from(extent.offset)
      .map_err(|_| CodecError::Message("UDF file offset does not fit this machine".to_owned()))?;
    let end = start
      .checked_add(count)
      .ok_or_else(|| CodecError::Message("UDF file range overflows the image".to_owned()))?;
    image
      .get_mut(start..end)
      .ok_or_else(|| CodecError::Message("UDF file range lies outside the image".to_owned()))?
      .copy_from_slice(&data[cursor..cursor + count]);
    if count < old_count {
      image
        .get_mut(end..start + old_count)
        .ok_or_else(|| CodecError::Message("UDF old file range lies outside the image".to_owned()))?
        .fill(0);
    }
    cursor += count;
    old_remaining -= old_count;
  }
  if cursor != data.len() {
    return Err(CodecError::Message(format!(
      "UDF file '{}' has {} bytes, but its recorded extents can hold {cursor}",
      file.artifact,
      data.len()
    )));
  }
  Ok(())
}

pub(super) fn update_file_entries(
  image: &mut [u8],
  file: &FileLayout,
  new_length: usize,
) -> Result<(), CodecError> {
  let new_length = u64::try_from(new_length)
    .map_err(|_| CodecError::Message("UDF file length does not fit in 64 bits".to_owned()))?;
  for &descriptor_offset in &file.file_entry_offsets {
    let start = usize::try_from(descriptor_offset)
      .map_err(|_| CodecError::Message("UDF File Entry offset does not fit".to_owned()))?;
    let end = start
      .checked_add(BLOCK_SIZE)
      .ok_or_else(|| CodecError::Message("UDF File Entry range overflows".to_owned()))?;
    let descriptor = image
      .get_mut(start..end)
      .ok_or_else(|| CodecError::Message("UDF File Entry lies outside the image".to_owned()))?;
    check_tag(descriptor, TAG_FILE_ENTRY)?;
    descriptor[56..64].copy_from_slice(&new_length.to_le_bytes());

    refresh_tag(descriptor)?;
  }
  Ok(())
}

pub(super) fn refresh_tag(descriptor: &mut [u8]) -> Result<(), CodecError> {
  let crc_length = usize::from(u16_at(descriptor, 10)?);
  let crc_data = descriptor.get(16..16 + crc_length).ok_or_else(|| {
    CodecError::Message("UDF descriptor CRC range lies outside the block".to_owned())
  })?;
  let crc = udf_crc16(crc_data);
  descriptor[8..10].copy_from_slice(&crc.to_le_bytes());
  descriptor[4] = descriptor[..4]
    .iter()
    .chain(descriptor[5..16].iter())
    .fold(0u8, |sum, byte| sum.wrapping_add(*byte));
  Ok(())
}
