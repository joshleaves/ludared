//! Nintendo 3DS CIA (CTR Importable Archive) codec.
//!
//! Exposes CIA contents and rebuilds the surrounding sections from the pristine.
//! The TMD hash tree is updated when content changes; its Nintendo signature
//! cannot be regenerated without the signing key.
//!
//! Format references:
//! - <https://www.3dbrew.org/wiki/CIA>
//! - <https://www.3dbrew.org/wiki/Title_metadata>

use std::ops::Range;

use crate::codecs::common::bytes::{
  read_u16_be as u16_be, read_u16_le as u16_le, read_u32_be as u32_be, read_u32_le as u32_le,
  read_u64_be as u64_be, read_u64_le as u64_le,
};
use crate::codecs::common::hash::sha256;
use crate::codecs::errors::CodecError;
use crate::codecs::nintendo::n3ds::common::align_up;
use crate::codecs::{Codec, CodecHandlingConfidence, CodecKind, DecodedArtifact, LudaredCodecArgs};

use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

const CODEC_ID: &str = "std/nintendo/3ds/container/cia";
const CODEC_NAME: &str = "Nintendo 3DS CIA installable package";
const CODEC_DESC: &str = r#"Nintendo 3DS CIA (CTR Importable Archive)

Extracts content0.bin, content1.bin, ... in TMD order. Rebuilding takes the
certificate chain, ticket, TMD, meta section, trailer and padding from the
pristine. Changed contents update their TMD sizes, SHA-256 hashes, hash tree,
the content region size and the archive layout. The TMD's Nintendo signature
then becomes invalid; this does not produce a stock-console-installable CIA.
Encrypted contents must remain unchanged. No arguments.
"#;

const HEADER_MIN_SIZE: usize = 0x2020;
const CONTENT_INDEX_OFFSET: usize = 0x20;
const CONTENT_INDEX_SIZE: usize = 0x2000;
const SECTION_ALIGN: u64 = 0x40;
const CONTENT_ENCRYPTED: u16 = 1;
const CERTCHAIN_NAME: &str = "certchain.bin";
const TICKET_NAME: &str = "ticket.bin";
const TMD_NAME: &str = "tmd.bin";
const META_NAME: &str = "meta.bin";
const TMD_CONTENT_COUNT_OFFSET: usize = 0x9E;
const TMD_CONTENT_INFO_OFFSET: usize = 0xC4;
const TMD_CONTENT_INFO_RECORD_COUNT: usize = 64;
const TMD_CONTENT_INFO_RECORD_SIZE: usize = 0x24;
const TMD_CONTENT_INFO_HASH_OFFSET: usize = 0xA4;
const TMD_CHUNK_RECORDS_OFFSET: usize = 0x9C4;
const TMD_CHUNK_RECORD_SIZE: usize = 0x30;

pub(crate) struct N3dsCia;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct N3dsCiaCodecArgs {}

impl LudaredCodecArgs for N3dsCiaCodecArgs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentMetadata {
  id: u32,
  index: u16,
  #[serde(rename = "type")]
  content_type: u16,
  size: u64,
  /// SHA-256 of the content, as recorded in the TMD chunk record.
  hash: String,
}

struct Layout {
  tmd: Range<usize>,
  records: Vec<ContentMetadata>,
  active: Vec<usize>,
  contents: Vec<Range<usize>>,
  content_end: usize,
}

fn content_name(index: usize) -> String {
  format!("content{index}.bin")
}

fn content_is_active(index_bytes: &[u8], index: u16) -> bool {
  let byte = usize::from(index) / 8;
  let bit = 7 - usize::from(index) % 8;
  index_bytes
    .get(byte)
    .is_some_and(|value| value & (1 << bit) != 0)
}

struct CiaHeader {
  archive_header_size: u32,

  version: u16,
  cert_size: u32,
  ticket_size: u32,
  tmd_size: u32,
  meta_size: u32,
  content_size: u64,
}

fn parse_header(data: &[u8]) -> Result<CiaHeader, CodecError> {
  let header = data.get(..HEADER_MIN_SIZE).ok_or_else(|| {
    CodecError::Message(format!(
      "CIA header is truncated: {} bytes (Minimum: {HEADER_MIN_SIZE})",
      data.len()
    ))
  })?;
  let archive_header_size = u32_le(header, 0x00)?;
  if archive_header_size < u32::try_from(HEADER_MIN_SIZE)? {
    return Err(CodecError::Message(format!(
      "CIA archive header size is {archive_header_size:#x} (expected at least {HEADER_MIN_SIZE:#x})"
    )));
  }
  Ok(CiaHeader {
    archive_header_size,

    version: u16_le(header, 0x06)?,
    cert_size: u32_le(header, 0x08)?,
    ticket_size: u32_le(header, 0x0C)?,
    tmd_size: u32_le(header, 0x10)?,
    meta_size: u32_le(header, 0x14)?,
    content_size: u64_le(header, 0x18)?,
  })
}

/// Returns the size of the TMD's signature type, signature and alignment bytes.
fn tmd_signature_data_size(tmd: &[u8]) -> Result<usize, CodecError> {
  let signature_type = u32_be(tmd, 0)?;
  // RSA-4096, RSA-2048 and ECC, in SHA-1 and SHA-256 variants.
  match signature_type {
    0x01_0000 | 0x01_0003 => Ok(0x4 + 0x200 + 0x3C),
    0x01_0001 | 0x01_0004 => Ok(0x4 + 0x100 + 0x3C),
    0x01_0002 | 0x01_0005 => Ok(0x4 + 0x3C + 0x40),
    _ => Err(CodecError::Message(format!(
      "CIA TMD signature type {signature_type:#x} is unknown"
    ))),
  }
}

/// Parses just enough of the TMD to size and order the contents.
fn parse_tmd_contents(tmd: &[u8]) -> Result<Vec<ContentMetadata>, CodecError> {
  let sig_size = tmd_signature_data_size(tmd)?;
  let count = u16_be(tmd, sig_size + TMD_CONTENT_COUNT_OFFSET)? as usize;
  let records_start = sig_size + TMD_CHUNK_RECORDS_OFFSET;
  let records_len = count
    .checked_mul(TMD_CHUNK_RECORD_SIZE)
    .ok_or_else(|| CodecError::Message("CIA TMD content record count overflows".to_owned()))?;
  let records_end = records_start
    .checked_add(records_len)
    .ok_or_else(|| CodecError::Message("CIA TMD content table overflows".to_owned()))?;
  if tmd.len() < records_end {
    return Err(CodecError::Message(format!(
      "CIA TMD is {} bytes, too short for its {count} content records (needs {records_end})",
      tmd.len()
    )));
  }

  let mut contents = Vec::with_capacity(count);
  let mut content_indices = std::collections::HashSet::with_capacity(count);
  for index in 0..count {
    let base = records_start + index * TMD_CHUNK_RECORD_SIZE;
    let content_index = u16_be(tmd, base + 0x4)?;
    if usize::from(content_index) >= CONTENT_INDEX_SIZE * 8 {
      return Err(CodecError::Message(format!(
        "CIA TMD content index {content_index} is outside the {}-bit content index",
        CONTENT_INDEX_SIZE * 8
      )));
    }
    if !content_indices.insert(content_index) {
      return Err(CodecError::Message(format!(
        "CIA TMD contains duplicate content index {content_index}"
      )));
    }
    contents.push(ContentMetadata {
      index: content_index,
      id: u32_be(tmd, base)?,
      content_type: u16_be(tmd, base + 0x6)?,
      size: u64_be(tmd, base + 0x8)?,
      hash: hex::encode(&tmd[base + 0x10..base + 0x30]),
    });
  }
  Ok(contents)
}

/// Updates the content hashes and the two TMD hash levels that cover them.
///
/// The RSA signature is deliberately not touched: no private signing key is
/// available here, and a caller opting in to content edits must not mistake a
/// refreshed SHA-256 tree for a valid Nintendo signature.
fn update_tmd_content_hashes(
  tmd: &mut [u8],
  records: &mut [ContentMetadata],
  active_record_indices: &[usize],
  contents: &[&[u8]],
  changed: &[bool],
) -> Result<(), CodecError> {
  if active_record_indices.len() != contents.len() || changed.len() != contents.len() {
    return Err(CodecError::Message(
      "CIA active content records and artifacts do not match".to_owned(),
    ));
  }
  let sig_size = tmd_signature_data_size(tmd)?;
  let chunk_records_start = sig_size
    .checked_add(TMD_CHUNK_RECORDS_OFFSET)
    .ok_or_else(|| CodecError::Message("CIA TMD content record offset overflows".to_owned()))?;
  let info_records_start = sig_size
    .checked_add(TMD_CONTENT_INFO_OFFSET)
    .ok_or_else(|| CodecError::Message("CIA TMD info record offset overflows".to_owned()))?;
  let info_records_size = TMD_CONTENT_INFO_RECORD_COUNT
    .checked_mul(TMD_CONTENT_INFO_RECORD_SIZE)
    .ok_or_else(|| CodecError::Message("CIA TMD info record size overflows".to_owned()))?;
  let info_records_end = info_records_start
    .checked_add(info_records_size)
    .ok_or_else(|| CodecError::Message("CIA TMD info record range overflows".to_owned()))?;
  if info_records_end != chunk_records_start || info_records_end > tmd.len() {
    return Err(CodecError::Message(
      "CIA TMD is too short for its content info records".to_owned(),
    ));
  }

  for ((record_index, content), modified) in active_record_indices.iter().zip(contents).zip(changed)
  {
    if !modified {
      continue;
    }
    let record = records.get_mut(*record_index).ok_or_else(|| {
      CodecError::Message(format!("CIA TMD content record {record_index} is missing"))
    })?;
    // TMD hashes cover plaintext, which we do not have for encrypted contents.
    if record.content_type & CONTENT_ENCRYPTED != 0 {
      return Err(CodecError::Message(format!(
        "CIA content {} is encrypted and cannot be replaced",
        record.index
      )));
    }
    let chunk_record_start = chunk_records_start
      .checked_add(
        record_index
          .checked_mul(TMD_CHUNK_RECORD_SIZE)
          .ok_or_else(|| {
            CodecError::Message("CIA TMD content record offset overflows".to_owned())
          })?,
      )
      .ok_or_else(|| CodecError::Message("CIA TMD content record offset overflows".to_owned()))?;
    let hash_start = chunk_record_start
      .checked_add(0x10)
      .ok_or_else(|| CodecError::Message("CIA TMD content hash offset overflows".to_owned()))?;
    let hash_end = hash_start
      .checked_add(0x20)
      .ok_or_else(|| CodecError::Message("CIA TMD content hash range overflows".to_owned()))?;
    let hash = sha256(content);
    let size = u64::try_from(content.len())?;
    tmd
      .get_mut(chunk_record_start + 0x8..chunk_record_start + 0x10)
      .ok_or_else(|| CodecError::Message("CIA TMD content record is truncated".to_owned()))?
      .copy_from_slice(&size.to_be_bytes());
    tmd
      .get_mut(hash_start..hash_end)
      .ok_or_else(|| CodecError::Message("CIA TMD content record is truncated".to_owned()))?
      .copy_from_slice(&hash);
    record.hash = hex::encode(hash);
    record.size = size;
  }

  let mut covered_chunk_records = vec![false; records.len()];
  for index in 0..TMD_CONTENT_INFO_RECORD_COUNT {
    let info_record_start = info_records_start + index * TMD_CONTENT_INFO_RECORD_SIZE;
    let first_chunk_record = usize::from(u16_be(tmd, info_record_start)?);
    let command_count = usize::from(u16_be(tmd, info_record_start + 2)?);
    if command_count == 0 {
      continue;
    }
    let end_chunk_record = first_chunk_record
      .checked_add(command_count)
      .filter(|end| *end <= records.len())
      .ok_or_else(|| {
        CodecError::Message(
          "CIA TMD content info record range exceeds its content table".to_owned(),
        )
      })?;
    for covered in &mut covered_chunk_records[first_chunk_record..end_chunk_record] {
      if *covered {
        return Err(CodecError::Message(
          "CIA TMD content info records cover a content record more than once".to_owned(),
        ));
      }
      *covered = true;
    }
    let hashed_start = chunk_records_start
      .checked_add(
        first_chunk_record
          .checked_mul(TMD_CHUNK_RECORD_SIZE)
          .ok_or_else(|| {
            CodecError::Message("CIA TMD content record range overflows".to_owned())
          })?,
      )
      .ok_or_else(|| CodecError::Message("CIA TMD content record range overflows".to_owned()))?;
    let hashed_end = chunk_records_start
      .checked_add(
        end_chunk_record
          .checked_mul(TMD_CHUNK_RECORD_SIZE)
          .ok_or_else(|| {
            CodecError::Message("CIA TMD content record range overflows".to_owned())
          })?,
      )
      .ok_or_else(|| CodecError::Message("CIA TMD content record range overflows".to_owned()))?;
    let hash = sha256(
      tmd
        .get(hashed_start..hashed_end)
        .ok_or_else(|| CodecError::Message("CIA TMD content records are truncated".to_owned()))?,
    );
    let hash_start = info_record_start + 4;
    tmd[hash_start..hash_start + hash.len()].copy_from_slice(&hash);
  }
  let covered_count = covered_chunk_records
    .iter()
    .filter(|covered| **covered)
    .count();
  if covered_count != records.len() {
    return Err(CodecError::Message(format!(
      "CIA TMD info records cover {covered_count} of {} content records",
      records.len()
    )));
  }

  let header_hash_start = sig_size + TMD_CONTENT_INFO_HASH_OFFSET;
  let header_hash_end = header_hash_start + 0x20;
  let hash = sha256(&tmd[info_records_start..info_records_end]);
  tmd
    .get_mut(header_hash_start..header_hash_end)
    .ok_or_else(|| CodecError::Message("CIA TMD header hash field is truncated".to_owned()))?
    .copy_from_slice(&hash);

  Ok(())
}

/// Section boundaries in physical order: `(name, offset, size)`, plus the
/// content region end.
type SectionLayout = (Vec<(&'static str, u64, u64)>, u64);

/// Computes the section boundaries of an archive in physical order.
fn section_layout(header: &CiaHeader, data_len: usize) -> Result<SectionLayout, CodecError> {
  // Sections start on the next 64-byte boundary after the archive header:
  // with the usual 0x2020 header, that is 0x2040.
  let mut position = align_up(u64::from(header.archive_header_size), SECTION_ALIGN)
    .ok_or_else(|| CodecError::Message("CIA header overflows the archive".to_owned()))?;
  let data_len = u64::try_from(data_len)
    .map_err(|_| CodecError::Message("CIA archive is impossibly large".to_owned()))?;
  let mut sections = Vec::new();
  let push = |name: &'static str,
              size: u64,
              position: &mut u64,
              sections: &mut Vec<(&'static str, u64, u64)>|
   -> Result<(), CodecError> {
    if size == 0 {
      return Ok(());
    }
    let offset = *position;
    let end = offset
      .checked_add(size)
      .ok_or_else(|| CodecError::Message(format!("CIA {name} section overflows a 64-bit size")))?;
    if end > data_len {
      return Err(CodecError::Message(format!(
        "CIA {name} section ends at {end:#x}, past the end of the {data_len}-byte archive"
      )));
    }
    sections.push((name, offset, size));
    *position = align_up(end, SECTION_ALIGN)
      .ok_or_else(|| CodecError::Message(format!("CIA {name} section overflows the archive")))?;
    Ok(())
  };

  push(
    CERTCHAIN_NAME,
    u64::from(header.cert_size),
    &mut position,
    &mut sections,
  )?;
  push(
    TICKET_NAME,
    u64::from(header.ticket_size),
    &mut position,
    &mut sections,
  )?;
  push(
    TMD_NAME,
    u64::from(header.tmd_size),
    &mut position,
    &mut sections,
  )?;
  // The content region is one aligned block; its inner layout comes from the TMD.
  let content_end = position
    .checked_add(header.content_size)
    .ok_or_else(|| CodecError::Message("CIA content region overflows a 64-bit size".to_owned()))?;
  if content_end > data_len {
    return Err(CodecError::Message(format!(
      "CIA content region ends at {content_end:#x}, past the end of the {data_len}-byte archive"
    )));
  }
  position = align_up(content_end, SECTION_ALIGN)
    .ok_or_else(|| CodecError::Message("CIA content region overflows the archive".to_owned()))?;
  push(
    META_NAME,
    u64::from(header.meta_size),
    &mut position,
    &mut sections,
  )?;

  Ok((sections, content_end))
}

impl N3dsCia {
  fn layout(data: &[u8], args: Option<&str>) -> Result<Layout, CodecError> {
    let _args = N3dsCiaCodecArgs::from_args(args)?;
    let header = parse_header(data)?;
    if header.tmd_size == 0 {
      return Err(CodecError::Message("CIA package has no TMD".to_owned()));
    }
    let (sections, content_end) = section_layout(&header, data.len())?;

    let (_, offset, size) = sections
      .iter()
      .find(|s| s.0 == TMD_NAME)
      .ok_or_else(|| CodecError::Message("CIA package has no TMD section".to_owned()))?;
    let tmd = usize::try_from(*offset)?..usize::try_from(offset + size)?;
    let records = parse_tmd_contents(&data[tmd.clone()])?;
    let bitmap = &data[CONTENT_INDEX_OFFSET..CONTENT_INDEX_OFFSET + CONTENT_INDEX_SIZE];
    let mut active = Vec::new();
    let mut contents = Vec::new();
    let mut position = content_end - header.content_size;
    for (index, record) in records.iter().enumerate() {
      if !content_is_active(bitmap, record.index) {
        continue;
      }
      let start = align_up(position, SECTION_ALIGN)
        .ok_or_else(|| CodecError::Message("CIA content alignment overflows".to_owned()))?;
      position = start
        .checked_add(record.size)
        .filter(|&end| end <= content_end)
        .ok_or_else(|| {
          CodecError::Message(format!(
            "CIA content {} exceeds the declared content region",
            record.id
          ))
        })?;
      active.push(index);
      contents.push(usize::try_from(start)?..usize::try_from(position)?);
    }
    Ok(Layout {
      tmd,
      records,
      active,
      contents,
      content_end: usize::try_from(content_end)?,
    })
  }
}

impl Codec for N3dsCia {
  fn id(&self) -> &str {
    CODEC_ID
  }

  fn name(&self) -> &str {
    CODEC_NAME
  }

  fn description(&self) -> &str {
    CODEC_DESC
  }

  fn kind(&self) -> CodecKind {
    CodecKind::Rebuild
  }

  fn can_handle(&self, data: &[u8]) -> Result<CodecHandlingConfidence, CodecError> {
    let Ok(header) = parse_header(data) else {
      return Ok(CodecHandlingConfidence::No);
    };
    if header.tmd_size == 0
      || usize::try_from(header.archive_header_size)
        .ok()
        .is_none_or(|size| size > data.len())
    {
      return Ok(CodecHandlingConfidence::No);
    }
    let Ok((sections, _)) = section_layout(&header, data.len()) else {
      return Ok(CodecHandlingConfidence::No);
    };

    // The TMD must parse and its content table must fit the content region.
    let Some((_, tmd_offset, _)) = sections.iter().find(|(name, _, _)| *name == TMD_NAME) else {
      return Ok(CodecHandlingConfidence::No);
    };
    let Ok(tmd_size) = usize::try_from(header.tmd_size) else {
      return Ok(CodecHandlingConfidence::No);
    };
    let Some(tmd) = usize::try_from(*tmd_offset).ok().and_then(|start| {
      start
        .checked_add(tmd_size)
        .and_then(|end| data.get(start..end))
    }) else {
      return Ok(CodecHandlingConfidence::No);
    };
    let Ok(contents) = parse_tmd_contents(tmd) else {
      return Ok(CodecHandlingConfidence::No);
    };
    let content_index = data
      .get(CONTENT_INDEX_OFFSET..CONTENT_INDEX_OFFSET + CONTENT_INDEX_SIZE)
      .ok_or_else(|| CodecError::Message("CIA content index is truncated".to_owned()))?;
    let active_size = contents
      .iter()
      .filter(|content| content_is_active(content_index, content.index))
      .try_fold(0u64, |size, content| {
        size
          .checked_add(content.size)
          .ok_or_else(|| CodecError::Message("CIA active content sizes overflow".to_owned()))
      })
      .ok();
    let Some(content_size) = active_size else {
      return Ok(CodecHandlingConfidence::No);
    };
    if content_size > header.content_size {
      return Ok(CodecHandlingConfidence::No);
    }

    if header.cert_size > 0 && header.ticket_size > 0 && header.version == 0x20 {
      Ok(CodecHandlingConfidence::Certain)
    } else {
      Ok(CodecHandlingConfidence::Likely)
    }
  }

  fn decode_name(&self, _: Option<&str>) -> Result<String, CodecError> {
    Ok("cia".to_owned())
  }

  fn decode(&self, data: &[u8], args: Option<&str>) -> Result<Vec<DecodedArtifact>, CodecError> {
    let layout = Self::layout(data, args)?;
    Ok(
      layout
        .contents
        .into_iter()
        .enumerate()
        .map(|(index, range)| DecodedArtifact {
          name: content_name(index),
          data: data[range].to_vec(),
        })
        .collect(),
    )
  }

  fn encode(
    &self,
    pristine: Vec<u8>,
    artifacts: &[DecodedArtifact],
    args: Option<&str>,
  ) -> Result<Vec<u8>, CodecError> {
    let mut layout = Self::layout(&pristine, args)?;
    let count = layout.contents.len();
    if artifacts.len() != count {
      return Err(CodecError::Message(format!(
        "Expected {count} CIA content artifacts, got {}",
        artifacts.len()
      )));
    }
    let mut contents = Vec::with_capacity(count);
    let mut changed = Vec::with_capacity(count);
    for (index, range) in layout.contents.iter().enumerate() {
      let name = content_name(index);
      let mut matches = artifacts.iter().filter(|a| a.name == name);
      let replacement = matches
        .next()
        .ok_or_else(|| CodecError::Message(format!("Missing {name}")))?;
      if matches.next().is_some() {
        return Err(CodecError::DuplicateArtifact(name));
      }
      contents.push(replacement.data.as_slice());
      changed.push(replacement.data != pristine[range.clone()]);
    }
    if !changed.contains(&true) {
      return Ok(pristine);
    }
    let start = layout.contents[0].start;
    let mut image = pristine[..start].to_vec();
    update_tmd_content_hashes(
      &mut image[layout.tmd],
      &mut layout.records,
      &layout.active,
      &contents,
      &changed,
    )?;
    for (i, bytes) in contents.iter().enumerate() {
      image.extend_from_slice(bytes);
      if let Some(next) = layout.contents.get(i + 1) {
        append_padding(&mut image, &pristine[layout.contents[i].end..next.start])?;
      }
    }
    // Preserve opaque bytes after the last content. Zero slack can absorb growth.
    let tail = &pristine[layout.contents[count - 1].end..layout.content_end];
    if tail.iter().any(|&b| b != 0) {
      image.extend_from_slice(tail);
    }
    image.resize(image.len().max(layout.content_end), 0);
    let size = u64::try_from(image.len() - start)?;
    image[0x18..0x20].copy_from_slice(&size.to_le_bytes());
    let suffix = layout
      .content_end
      .next_multiple_of(0x40)
      .min(pristine.len());
    append_padding(&mut image, &pristine[layout.content_end..suffix])?;
    image.extend_from_slice(&pristine[suffix..]);
    Ok(image)
  }
}

fn append_padding(image: &mut Vec<u8>, original: &[u8]) -> Result<(), CodecError> {
  let aligned = image
    .len()
    .checked_next_multiple_of(usize::try_from(SECTION_ALIGN)?)
    .ok_or_else(|| CodecError::Message("CIA alignment overflows".to_owned()))?;
  image.extend_from_slice(&original[..original.len().min(aligned - image.len())]);
  image.resize(aligned, 0);
  Ok(())
}
