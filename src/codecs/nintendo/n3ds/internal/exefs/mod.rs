//! Nintendo 3DS ExeFS (Executable Filesystem) codec.
//!
//! Extracts the files of an ExeFS image and rebuilds it. File hashes are
//! recomputed from the artifact bytes on rebuild; the original layout (file
//! offsets) is preserved when it still fits the (possibly edited) artifacts,
//! and recomputed with the makerom layout (sequential, 0x200-aligned)
//! otherwise.
//!
//! Format reference: <https://www.3dbrew.org/wiki/ExeFS>.

use crate::codecs::common::bytes::{read_field as field, read_u32_le as u32_le};
use crate::codecs::common::hash::sha256;
use crate::codecs::errors::CodecError;

use crate::codecs::{Codec, CodecHandlingConfidence, CodecKind, DecodedArtifact, LudaredCodecArgs};
use log::debug;
use log::trace;
use serde::Deserialize;

#[cfg(test)]
mod tests;

const CODEC_ID: &str = "std/nintendo/3ds/internal/exefs";
const CODEC_NAME: &str = "Nintendo 3DS ExeFS";
const CODEC_DESC: &str = r#"Nintendo 3DS ExeFS (Executable Filesystem)

Extracts one artifact per file, under its ExeFS name (.code, icon, banner, ...).
The original layout, reserved bytes and non-zero padding come from the pristine
image, so an unmodified rebuild stays byte-identical.

Rebuilding recomputes the SHA-256 file hashes from the artifact bytes, so
edited files stay consistent with the header. The original file offsets are
reused while the files and preserved gaps fit. Otherwise files are placed
sequentially on 0x200-byte boundaries without discarding non-zero gap bytes.

This codec works on cleartext ExeFS images. An ExeFS extracted from an
encrypted NCCH must be decrypted first; the codec does not perform the AES-CTR
encryption of the parent container.

No arguments.
"#;

const HEADER_SIZE: usize = 0x200;
const MAX_FILES: usize = 10;
const FILE_HEADER_SIZE: usize = 0x10;
const NAME_SIZE: usize = 8;
const RESERVED_OFFSET: usize = 0xA0;
const RESERVED_SIZE: usize = 0x20;
const HASHES_OFFSET: usize = 0xC0;
const HASH_SIZE: usize = 0x20;
const FILE_ALIGN: u64 = 0x200;

pub(crate) struct N3dsExeFs;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct N3dsExeFsCodecArgs {}

impl LudaredCodecArgs for N3dsExeFsCodecArgs {}

#[derive(Debug, Clone)]
struct FileHeader {
  name_raw: [u8; NAME_SIZE],
  name: String,
  offset: u64,
  size: u64,
}

/// Reads the fixed-size header shared by `can_handle` and `decode`.
///
/// Returns `None` when the header cannot be an ExeFS header at all; structural
/// oddities that still parse are reported through `issues`.
fn parse_file_headers(data: &[u8]) -> Option<(Vec<FileHeader>, [u8; RESERVED_SIZE])> {
  let header = data.get(..HEADER_SIZE)?;
  let reserved: [u8; RESERVED_SIZE] = field(header, RESERVED_OFFSET).ok()?;

  let mut files = Vec::new();
  let mut unused_seen = false;
  for index in 0..MAX_FILES {
    let base = index * FILE_HEADER_SIZE;
    let name_raw: [u8; NAME_SIZE] = field(header, base).ok()?;
    let offset = u32_le(header, base + 0x8).ok()?;
    let size = u32_le(header, base + 0xC).ok()?; // A zero-length file at offset zero may still have a non-empty name.
    let used = name_raw != [0; NAME_SIZE] || offset != 0 || size != 0;
    if !used {
      unused_seen = true;
      continue;
    }
    if unused_seen {
      // Used entries must be contiguous: a hole means this is not an ExeFS.
      return None;
    }

    // A used name is NUL-padded; the first NUL ends the name.
    let end = name_raw
      .iter()
      .position(|&byte| byte == 0)
      .unwrap_or(NAME_SIZE);
    let name = std::str::from_utf8(&name_raw[..end]).ok()?.to_owned();
    if name.is_empty() {
      return None;
    }

    files.push(FileHeader {
      name_raw,
      name,
      offset: u64::from(offset),
      size: u64::from(size),
    });
  }

  Some((files, reserved))
}

/// Checks that the files fit in `data_len` without overlapping, in header
/// order, and returns the end of the last file.
fn layout_end(files: &[FileHeader], data_len: u64) -> Option<u64> {
  let mut end = 0u64;
  for file in files {
    if file.offset < end {
      return None;
    }
    end = file.offset.checked_add(file.size)?;
  }
  if end > data_len {
    return None;
  }
  Some(end)
}

fn hash_slot(index: usize) -> usize {
  // Hashes are stored in reverse order: the first file's hash ends the header.
  HASHES_OFFSET + (MAX_FILES - 1 - index) * HASH_SIZE
}

fn name_artifact_error(name: &str) -> Option<CodecError> {
  if name.is_empty()
    || name.len() > NAME_SIZE
    || name == "."
    || name == ".."
    || name.contains('/')
    || name.contains('\\')
  {
    return Some(CodecError::Message(format!(
      "ExeFS file name {name:?} cannot be used as an artifact name (names must fit in {NAME_SIZE} bytes and cannot be paths or reserved names)"
    )));
  }
  None
}

fn has_duplicate_names(files: &[FileHeader]) -> bool {
  let mut names = std::collections::HashSet::with_capacity(files.len());
  files.iter().any(|file| !names.insert(file.name.as_str()))
}

fn read_pristine(data: &[u8]) -> Result<(Vec<FileHeader>, [u8; RESERVED_SIZE]), CodecError> {
  let Some((files, reserved)) = parse_file_headers(data) else {
    return Err(CodecError::Message(
      "Not an ExeFS image: the file headers are malformed".to_owned(),
    ));
  };
  if files.is_empty() {
    return Err(CodecError::Message(
      "Not an ExeFS image: the header declares no files".to_owned(),
    ));
  }
  if has_duplicate_names(&files) {
    return Err(CodecError::Message(
      "ExeFS header contains duplicate file names, which cannot produce unique artifacts"
        .to_owned(),
    ));
  }
  let body_len = data.len() - HEADER_SIZE;
  if layout_end(&files, body_len as u64).is_none() {
    return Err(CodecError::Message(
      "ExeFS files overlap or exceed the image size".to_owned(),
    ));
  }
  for file in &files {
    if let Some(error) = name_artifact_error(&file.name) {
      return Err(error);
    }
  }
  Ok((files, reserved))
}

impl Codec for N3dsExeFs {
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
    let Some((files, reserved)) = parse_file_headers(data) else {
      return Ok(CodecHandlingConfidence::No);
    };
    if files.is_empty()
      || has_duplicate_names(&files)
      || layout_end(&files, (data.len() - HEADER_SIZE) as u64).is_none()
    {
      return Ok(CodecHandlingConfidence::No);
    }
    if files
      .iter()
      .any(|file| name_artifact_error(&file.name).is_some())
    {
      return Ok(CodecHandlingConfidence::No);
    }

    // The strongest available proof: every file matches its recorded hash.
    // Retail ExeFS files are encrypted under different keys, so a mismatch is
    // common on raw container cuts and only lowers confidence.
    let hashes_match = files.iter().enumerate().all(|(index, file)| {
      let Some(body_start) = usize::try_from(file.offset).ok() else {
        return false;
      };
      let Ok(file_size) = usize::try_from(file.size) else {
        return false;
      };
      let Some(body_end) = body_start.checked_add(file_size) else {
        return false;
      };
      let Some(start) = HEADER_SIZE.checked_add(body_start) else {
        return false;
      };
      let Some(end) = HEADER_SIZE.checked_add(body_end) else {
        return false;
      };
      data.get(start..end).is_some_and(|bytes| {
        sha256(bytes) == field::<HASH_SIZE>(data, hash_slot(index)).unwrap_or([0; HASH_SIZE])
      })
    });
    if hashes_match {
      return Ok(CodecHandlingConfidence::Certain);
    }

    let canonical = reserved == [0; RESERVED_SIZE]
      && files.iter().all(|file| file.offset % FILE_ALIGN == 0)
      && files
        .iter()
        .all(|file| file.name_raw == canonical_name(&file.name));
    Ok(if canonical {
      CodecHandlingConfidence::Likely
    } else {
      CodecHandlingConfidence::Possible
    })
  }

  fn decode_name(&self, _: Option<&str>) -> Result<String, CodecError> {
    Ok("exefs".to_owned())
  }

  fn decode(&self, data: &[u8], args: Option<&str>) -> Result<Vec<DecodedArtifact>, CodecError> {
    trace!("Decoding Nintendo 3DS ExeFS image");
    let _args = N3dsExeFsCodecArgs::from_args(args)?;

    let (files, _) = read_pristine(data)?;
    let body = &data[HEADER_SIZE..];
    let mut artifacts = Vec::with_capacity(files.len());
    for file in files {
      let end = file.offset + file.size;
      artifacts.push(DecodedArtifact {
        name: file.name,
        data: body[usize::try_from(file.offset)?..usize::try_from(end)?].to_vec(),
      });
    }
    Ok(artifacts)
  }

  fn encode(
    &self,
    pristine: Vec<u8>,
    artifacts: &[DecodedArtifact],
    args: Option<&str>,
  ) -> Result<Vec<u8>, CodecError> {
    trace!("Encoding Nintendo 3DS ExeFS image");
    let _args = N3dsExeFsCodecArgs::from_args(args)?;

    let (original_files, reserved) = read_pristine(&pristine)?;
    let body = &pristine[HEADER_SIZE..];
    let files = artifacts;
    let mut contents: Vec<&[u8]> = Vec::with_capacity(original_files.len());
    for file in &original_files {
      let matching: Vec<&[u8]> = files
        .iter()
        .filter(|artifact| artifact.name == file.name)
        .map(|artifact| artifact.data.as_slice())
        .collect();
      match matching.as_slice() {
        [] => {
          return Err(CodecError::Message(format!(
            "Expected a {} artifact, found none",
            file.name
          )));
        }
        [bytes] => contents.push(bytes),
        _ => return Err(CodecError::DuplicateArtifact(file.name.clone())),
      }
    }
    for artifact in files {
      if !original_files.iter().any(|file| file.name == artifact.name) {
        return Err(CodecError::Message(format!(
          "Unexpected artifact: {}",
          artifact.name
        )));
      }
    }

    // Keep non-zero gaps whole when the preceding file changes size.
    let mut original_end = 0;
    let mut preserved_gaps = Vec::with_capacity(original_files.len());
    for file in &original_files {
      let gap = &body[original_end..usize::try_from(file.offset)?];
      preserved_gaps.push(if gap.iter().any(|&b| b != 0) {
        gap
      } else {
        &[]
      });
      original_end = usize::try_from(file.offset + file.size)?;
    }
    let trailing = &body[original_end..];

    // Reuse the decoded layout while it still fits the artifacts and gaps;
    // otherwise recompute it with the makerom alignment.
    let mut offsets: Vec<u64> = Vec::with_capacity(original_files.len());
    let mut end = 0u64;
    let mut reusable = true;
    for ((file, bytes), gap) in original_files.iter().zip(&contents).zip(&preserved_gaps) {
      if end
        .checked_add(gap.len() as u64)
        .is_none_or(|minimum| file.offset < minimum)
      {
        reusable = false;
        break;
      }
      offsets.push(file.offset);
      let Some(next_end) = file.offset.checked_add(bytes.len() as u64) else {
        reusable = false;
        break;
      };
      end = next_end;
    }
    if !reusable {
      offsets.clear();
      end = 0;
      for (index, (bytes, gap)) in contents.iter().zip(&preserved_gaps).enumerate() {
        let minimum = end
          .checked_add(gap.len() as u64)
          .ok_or_else(|| CodecError::Message("ExeFS gap offset overflows".to_owned()))?;
        let offset = if index == 0 {
          minimum
        } else {
          minimum
            .checked_add(FILE_ALIGN - 1)
            .map(|value| value / FILE_ALIGN * FILE_ALIGN)
            .ok_or_else(|| CodecError::Message("ExeFS file offset overflows".to_owned()))?
        };
        offsets.push(offset);
        end = offset
          .checked_add(bytes.len() as u64)
          .ok_or_else(|| CodecError::Message("ExeFS file end overflows".to_owned()))?;
      }
      debug!("ExeFS layout recomputed: the original offsets no longer fit");
    }

    let mut image = vec![0; HEADER_SIZE];
    image[RESERVED_OFFSET..RESERVED_OFFSET + RESERVED_SIZE].copy_from_slice(&reserved);
    for (index, ((file, bytes), offset)) in original_files
      .iter()
      .zip(&contents)
      .zip(&offsets)
      .enumerate()
    {
      let gap = preserved_gaps[index];
      image.resize(HEADER_SIZE + usize::try_from(*offset)? - gap.len(), 0);
      image.extend_from_slice(gap);
      let header = &mut image[..HEADER_SIZE];
      let base = index * FILE_HEADER_SIZE;
      header[base..base + NAME_SIZE].copy_from_slice(&file.name_raw);
      header[base + 0x8..base + 0xC].copy_from_slice(
        &u32::try_from(*offset)
          .map_err(|_| {
            CodecError::Message(format!(
              "ExeFS file {} offset does not fit the header",
              file.name
            ))
          })?
          .to_le_bytes(),
      );
      header[base + 0xC..base + 0x10].copy_from_slice(
        &u32::try_from(bytes.len())
          .map_err(|_| {
            CodecError::Message(format!(
              "ExeFS file {} size does not fit the header",
              file.name
            ))
          })?
          .to_le_bytes(),
      );

      header[hash_slot(index)..hash_slot(index) + HASH_SIZE].copy_from_slice(&sha256(bytes));

      image.extend_from_slice(bytes);
    }

    let alignment = usize::try_from(FILE_ALIGN)?;
    if pristine.len().is_multiple_of(alignment) {
      // Only all-zero slack may be consumed. Keep opaque trailers intact.
      if trailing.iter().any(|&byte| byte != 0) {
        image.extend_from_slice(trailing);
      }
      image.resize(
        pristine.len().max(image.len().next_multiple_of(alignment)),
        0,
      );
    } else {
      image.extend_from_slice(trailing);
    }
    Ok(image)
  }
}

/// The canonical 8-byte form of an ExeFS name: the name bytes, NUL-padded.
fn canonical_name(name: &str) -> [u8; NAME_SIZE] {
  let mut raw = [0u8; NAME_SIZE];
  let bytes = name.as_bytes();
  let len = bytes.len().min(NAME_SIZE);
  raw[..len].copy_from_slice(&bytes[..len]);
  raw
}
