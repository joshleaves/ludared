//! UDF filesystem extraction and reconstruction, including UDF Bridge images.
use log::trace;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

use crate::codecs::Codec;
use crate::codecs::CodecHandlingConfidence;
use crate::codecs::CodecKind;
use crate::codecs::DecodedArtifact;
use crate::codecs::LudaredCodecArgs;
use crate::codecs::cdrom::common::BLOCK_SIZE;
use crate::codecs::cdrom::common::block_offset;
use crate::codecs::cdrom::filesystem::iso9660::Iso9660;
use crate::codecs::cdrom::filesystem::iso9660::Placement;
use crate::codecs::cdrom::filesystem::iso9660::volume as iso_volume;
use crate::codecs::errors::CodecError;
use growth::update_partition_length;
use metadata::BridgeMetadata;
use metadata::DataExtent;
use metadata::FileLayout;
use metadata::IsoFileLayout;
use metadata::Metadata;
use metadata::validate_metadata;
use rebuild::refresh_tag;
use rebuild::relocate_file_entries;
use rebuild::update_file_entries;
use rebuild::validate_rebuilt_udf_files;
use rebuild::write_file_extents;
use volume::has_udf_vrs;
use volume::read_udf;
use volume::valid_anchor;
use volume::validate_bridge_allocations;

mod growth;
mod metadata;
mod rebuild;
mod volume;

#[cfg(test)]
mod tests;

const CODEC_ID: &str = "std/cdrom/filesystem/udf";
const CODEC_NAME: &str = "UDF filesystem image";
const CODEC_DESC: &str = r#"UDF filesystem image codec

Extracts a UDF file tree into file artifacts. Rebuild reads allocation and
bridge metadata from the pristine image.
For UDF Bridge images it also reads the parallel ISO 9660 tree, maps files by
their physical extents, and produces only one artifact for shared file data.
Unchanged images are rebuilt byte for byte. Files may shrink or grow.
The codec shifts adjacent files when possible. For fragmented files, fixed
structures or managed free space it can allocate new extents at the end of
the partition. Partition descriptors, integrity tables, anchors and ISO
file records follow the new layout.

Supported UDF revisions are 1.02 through 1.50. The revision recorded by the
image is preserved. This codec currently reads one physical partition map,
File Entries, and short or long recorded allocation descriptors. Allocation
extent continuation descriptors, inline file data, and virtual or sparable
partitions are not supported. Files may use multiple recorded extents.

Arguments (JSON):
  placement (default: "shift")
    For bridge images, "shift" prefers the original order, "relocate" allows
    new extents, and "preserve" keeps ISO extents fixed. Standalone UDF
    images do not use this option.

Example:
  {"placement":"preserve"}
"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UdfArgs {
  #[serde(default = "default_placement")]
  placement: Placement,
}

fn default_placement() -> Placement {
  Placement::Shift
}

impl LudaredCodecArgs for UdfArgs {}

pub(crate) struct Udf;

impl Udf {
  fn layout(data: &[u8], udf: &volume::UdfReading) -> Result<Metadata, CodecError> {
    let iso_reading = if Iso9660.can_handle(data)? == CodecHandlingConfidence::Certain {
      Some(iso_volume::read_layout(
        data,
        crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
      )?)
    } else {
      None
    };

    let mut bridge = None;
    let mut iso_file_layouts = Vec::new();
    let mut udf_files = Vec::new();

    if let Some(reading) = iso_reading.as_ref() {
      validate_bridge_allocations(data, udf, reading)?;
      for iso_file in &reading.files {
        let offset = block_offset(u64::from(iso_file.extent)).ok_or_else(|| {
          CodecError::Message("ISO 9660 file extent overflows its byte offset".to_owned())
        })?;
        let matching = udf
          .files
          .iter()
          .find(|file| file.shares_iso_range(offset, iso_file.length));
        let artifact_name = if let Some(file) = matching {
          file.path.clone()
        } else {
          format!("ISO9660/{}", iso_file.name)
        };

        iso_file_layouts.push(IsoFileLayout {
          name: iso_file.name.clone(),
          extent: offset,
          length: iso_file.length,
          artifact: artifact_name,
        });
      }

      for file in &udf.files {
        let iso_name = iso_file_layouts
          .iter()
          .find(|iso| iso.artifact == file.path)
          .map(|iso| iso.name.clone());

        udf_files.push(FileLayout {
          artifact: file.path.clone(),
          aliases: file.aliases.clone(),
          length: file.length,
          extents: file.extents.clone(),
          file_entry_offsets: file.file_entry_offsets.clone(),
          iso_name,
        });
      }

      let first = iso_file_layouts
        .iter()
        .map(|file| file.extent)
        .min()
        .unwrap_or(u64::MAX);
      let secondary = data.len() - 257 * BLOCK_SIZE;
      let use_udf_layout = reading.layout.secondary_descriptors
        || udf.has_space_map
        || udf.fixed_end > first
        || udf_files
          .iter()
          .any(|file| file.iso_name.is_none() || file.extents.len() != 1)
        || (secondary != 256 * BLOCK_SIZE
          && volume::check_tag(&data[secondary..secondary + BLOCK_SIZE], volume::TAG_ANCHOR)
            .is_ok());
      bridge = Some(BridgeMetadata {
        use_udf_layout,
        iso_files: iso_file_layouts.clone(),
      });

      for iso_file in &iso_file_layouts {
        if iso_file.artifact.starts_with("ISO9660/") {
          udf_files.push(FileLayout {
            artifact: iso_file.artifact.clone(),
            aliases: Vec::new(),
            length: iso_file.length,
            extents: vec![DataExtent {
              offset: iso_file.extent,
              length: iso_file.length.div_ceil(BLOCK_SIZE) * BLOCK_SIZE,
            }],
            file_entry_offsets: Vec::new(),
            iso_name: Some(iso_file.name.clone()),
          });
        }
      }
    } else {
      udf_files = udf
        .files
        .iter()
        .map(|file| FileLayout {
          artifact: file.path.clone(),
          aliases: file.aliases.clone(),
          length: file.length,
          extents: file.extents.clone(),
          file_entry_offsets: file.file_entry_offsets.clone(),
          iso_name: None,
        })
        .collect();
    }

    udf_files.sort_by_key(|file| {
      if file.file_entry_offsets.is_empty() {
        (true, 0)
      } else {
        (false, file.extents.first().map_or(u64::MAX, |e| e.offset))
      }
    });
    let metadata = Metadata {
      image_len: data.len(),
      revision: udf.revision,
      bridge,
      files: udf_files,
    };
    if !(0x0102..=0x0150).contains(&metadata.revision) {
      return Err(CodecError::Message(format!(
        "UDF metadata declares unsupported revision {:#06x}",
        metadata.revision
      )));
    }
    validate_metadata(&metadata)?;
    Ok(metadata)
  }
}

impl Codec for Udf {
  fn encode(
    &self,
    pristine: Vec<u8>,
    files: &[DecodedArtifact],
    args: Option<&str>,
  ) -> Result<Vec<u8>, CodecError> {
    let UdfArgs { placement } = UdfArgs::from_args(args)?;
    let original_udf = read_udf(&pristine)?;
    let metadata = Self::layout(&pristine, &original_udf)?;

    let supplied: BTreeMap<_, _> = files
      .iter()
      .map(|file| (file.name.as_str(), file))
      .collect();
    if supplied.len() != files.len() {
      return Err(CodecError::Message(
        "The artifacts contain duplicate names".to_owned(),
      ));
    }
    let expected: BTreeSet<_> = metadata
      .files
      .iter()
      .map(|file| file.artifact.as_str())
      .collect();
    let actual: BTreeSet<_> = supplied.keys().copied().collect();
    if actual != expected {
      return Err(CodecError::Message(format!(
        "The UDF metadata describes {} file artifacts, but encode received {}",
        expected.len(),
        actual.len()
      )));
    }

    let needs_growth = metadata.files.iter().any(|file| {
      supplied[file.artifact.as_str()].data.len()
        > file
          .extents
          .iter()
          .map(|extent| extent.length)
          .sum::<usize>()
    });
    let use_udf_layout = metadata
      .bridge
      .as_ref()
      .is_some_and(|bridge| match placement {
        Placement::Preserve => false,
        Placement::Shift => bridge.use_udf_layout,
        Placement::Relocate => true,
      });
    if let Some(bridge) = metadata.bridge.as_ref().filter(|_| !use_udf_layout) {
      let mut iso_artifacts = Vec::with_capacity(bridge.iso_files.len());

      for iso_file in &bridge.iso_files {
        let file = supplied.get(iso_file.artifact.as_str()).ok_or_else(|| {
          CodecError::Message(format!(
            "ISO 9660 metadata references missing artifact '{}'",
            iso_file.artifact
          ))
        })?;
        iso_artifacts.push(super::iso9660::IsoFile {
          name: &iso_file.name,
          data: file.data.as_slice().into(),
        });
      }

      let iso_args = match placement {
        Placement::Shift => Some(r#"{"placement":"shift"}"#),
        Placement::Relocate => Some(r#"{"placement":"relocate"}"#),
        Placement::Preserve => Some(r#"{"placement":"preserve"}"#),
      };

      let original_blocks = pristine.len() / BLOCK_SIZE;
      let (mut rebuilt, opaque_moves) =
        Iso9660::encode_with_opaque_moves(&pristine, iso_artifacts, iso_args)?;
      let rebuilt_iso = iso_volume::read_layout(
        &rebuilt,
        crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
      )?;
      let mut expected_files = metadata.files;
      let mut partition_end = relocate_file_entries(
        &mut rebuilt,
        &original_udf,
        &mut expected_files,
        &opaque_moves,
      )?;
      for file in &mut expected_files {
        let artifact = supplied[file.artifact.as_str()];
        if file.iso_name.is_none() {
          if file.file_entry_offsets.is_empty() {
            return Err(CodecError::Message(format!(
              "UDF file '{}' has no File Entry",
              file.artifact
            )));
          }
          write_file_extents(&mut rebuilt, file, &artifact.data)?;
        } else {
          let name = file.iso_name.as_deref().unwrap();
          let current = rebuilt_iso
            .files
            .iter()
            .find(|iso| iso.name == name)
            .ok_or_else(|| {
              CodecError::Message(format!("Rebuilt ISO 9660 image lost file '{name}'"))
            })?;
          if file.file_entry_offsets.is_empty() {
            continue;
          }
          let [extent] = file.extents.as_slice() else {
            return Err(CodecError::Message(format!(
              "Shared UDF file '{}' needs one recorded extent",
              file.artifact
            )));
          };
          let new_offset = u64::from(current.extent) * BLOCK_SIZE as u64;
          let new_capacity = extent.length.max(artifact.data.len());
          if new_offset != extent.offset || new_capacity != extent.length {
            growth::allocate(
              &mut rebuilt,
              file,
              current.extent as usize,
              new_capacity,
              original_udf.partition_start as usize,
            )?;
          }
          let blocks = u32::try_from(new_capacity.div_ceil(BLOCK_SIZE)).map_err(|_| {
            CodecError::Message("UDF allocation exceeds 32-bit block count".to_owned())
          })?;
          partition_end =
            partition_end.max(current.extent.checked_add(blocks).ok_or_else(|| {
              CodecError::Message("UDF partition end exceeds 32 bits".to_owned())
            })?);
        }
        if artifact.data.len() != file.length {
          update_file_entries(&mut rebuilt, file, artifact.data.len())?;
        }
      }

      update_partition_length(
        &mut rebuilt,
        original_udf.partition_start,
        original_udf.partition_length,
        partition_end - original_udf.partition_start,
        0,
      )?;
      if rebuilt.len() != pristine.len() {
        let new_blocks = rebuilt.len() / BLOCK_SIZE;
        for old in growth::trailing_anchors(&pristine) {
          let new = new_blocks - (original_blocks - old);
          let anchor = &mut rebuilt[new * BLOCK_SIZE..(new + 1) * BLOCK_SIZE];
          if volume::check_tag(anchor, volume::TAG_ANCHOR).is_ok()
            && volume::u32_at(anchor, 12)? as usize == old
          {
            anchor[12..16].copy_from_slice(&u32::try_from(new)?.to_le_bytes());
            refresh_tag(anchor)?;
          }
        }
      }

      let rebuilt_udf = read_udf(&rebuilt)?;
      let rebuilt_iso = iso_volume::read_layout(
        &rebuilt,
        crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
      )?;
      validate_bridge_allocations(&rebuilt, &rebuilt_udf, &rebuilt_iso)?;
      validate_rebuilt_udf_files(&expected_files, &supplied, &rebuilt_udf, &rebuilt)?;
      for iso_file in &bridge.iso_files {
        let expected = supplied.get(iso_file.artifact.as_str()).ok_or_else(|| {
          CodecError::Message(format!(
            "ISO 9660 metadata references missing artifact '{}'",
            iso_file.artifact
          ))
        })?;
        let actual = rebuilt_iso
          .files
          .iter()
          .find(|file| file.name == iso_file.name)
          .ok_or_else(|| {
            CodecError::Message(format!(
              "Rebuilt ISO 9660 image lost file '{}'",
              iso_file.name
            ))
          })?;
        if image_bytes_at(
          &rebuilt,
          u64::from(actual.extent) * BLOCK_SIZE as u64,
          actual.length,
          &actual.name,
        )? != expected.data
        {
          return Err(CodecError::Message(format!(
            "Rebuilt ISO 9660 file '{}' does not match artifact '{}'",
            iso_file.name, iso_file.artifact
          )));
        }
      }

      return Ok(rebuilt);
    }

    let mut image = pristine;
    let mut expected_files = metadata.files;
    if needs_growth {
      growth::place(
        &mut image,
        &original_udf,
        &mut expected_files,
        &supplied,
        use_udf_layout,
      )?;
    }
    if use_udf_layout
      && (image.len() != metadata.image_len
        || expected_files.iter().any(|file| {
          file.iso_name.is_some() && file.length != supplied[file.artifact.as_str()].data.len()
        }))
    {
      growth::sync_iso(&mut image, &expected_files, &supplied)?;
    }

    for file in &expected_files {
      let artifact = supplied.get(file.artifact.as_str()).ok_or_else(|| {
        CodecError::Message(format!(
          "UDF metadata references missing artifact '{}'",
          file.artifact
        ))
      })?;
      write_file_extents(&mut image, file, &artifact.data)?;
      if artifact.data.len() != file.length {
        update_file_entries(&mut image, file, artifact.data.len())?;
      }
    }

    let rebuilt_udf = read_udf(&image)?;
    if use_udf_layout {
      let iso = iso_volume::read_layout(
        &image,
        crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries::Preserve,
      )?;
      validate_bridge_allocations(&image, &rebuilt_udf, &iso)?;
      for file in &expected_files {
        if let Some(name) = &file.iso_name
          && !iso.files.iter().any(|f| {
            f.name == *name
              && image_bytes_at(
                &image,
                u64::from(f.extent) * BLOCK_SIZE as u64,
                f.length,
                name,
              )
              .is_ok_and(|bytes| bytes == supplied[file.artifact.as_str()].data)
          })
        {
          return Err(CodecError::Message(format!(
            "Rebuilt ISO file '{name}' does not match the supplied data"
          )));
        }
      }
    }
    validate_rebuilt_udf_files(&expected_files, &supplied, &rebuilt_udf, &image)?;

    Ok(image)
  }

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
    if has_udf_vrs(data) && valid_anchor(data) {
      Ok(CodecHandlingConfidence::Certain)
    } else {
      Ok(CodecHandlingConfidence::No)
    }
  }

  fn decode_name(&self, _: Option<&str>) -> Result<String, CodecError> {
    Ok("udf".to_owned())
  }

  fn decode(&self, data: &[u8], args: Option<&str>) -> Result<Vec<DecodedArtifact>, CodecError> {
    UdfArgs::from_args(args)?;
    trace!("Decoding UDF image");
    let metadata = Self::layout(data, &read_udf(data)?)?;
    metadata
      .files
      .into_iter()
      .map(|file| {
        let bytes = if file.file_entry_offsets.is_empty() {
          image_bytes_at(data, file.extents[0].offset, file.length, &file.artifact)?.to_vec()
        } else {
          volume::contents(data, &file.extents, file.length)
        };
        Ok(DecodedArtifact {
          name: file.artifact,
          data: bytes,
        })
      })
      .collect()
  }
}

fn image_bytes_at<'a>(
  image: &'a [u8],
  offset: u64,
  length: usize,
  name: &str,
) -> Result<&'a [u8], CodecError> {
  // Empty ISO records can carry a sentinel extent, e.g. 0xfffffff0.
  if length == 0 {
    return Ok(&[]);
  }
  let start = usize::try_from(offset)
    .map_err(|_| CodecError::Message(format!("File '{name}' offset does not fit this machine")))?;
  let end = start
    .checked_add(length)
    .ok_or_else(|| CodecError::Message(format!("File '{name}' range overflows")))?;
  image
    .get(start..end)
    .ok_or_else(|| CodecError::Message(format!("File '{name}' lies outside the input image")))
}
