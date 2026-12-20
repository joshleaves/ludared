//! Nintendo 3DS NCCH (CTR Executable Image) codec.
//!
//! Exposes the image's content regions and rebuilds them using the pristine
//! header and unclaimed bytes. Regions are carried whole: ExeFS and RomFS stay
//! opaque, encrypted or not.
//!
//! # Hashes and signatures
//!
//! Every region hash in the header covers *cleartext*, so a hash is only
//! recomputed for a region stored in plaintext (NCCH flags byte 7, NoCrypto
//! bit set). An encrypted region keeps its recorded hash, and replacing one is
//! refused rather than written with a stale hash. The RSA signatures — the
//! header's, the exheader's and the access descriptor's — are carried verbatim
//! and never verified or regenerated, so a rebuilt image is structurally valid
//! but not guaranteed to boot on retail hardware.
//!
//! If rebuilt regions outgrow the declared NCCH content size, the size field is
//! increased to cover the new layout. The existing header signature is kept.
//!
//! # Layout
//!
//! The header records where four regions sit, in media units, and fixes the
//! extended header at 0x200 with the access descriptor immediately after it.
//! Everything else — gaps between regions, trailing data — is unclaimed space.
//!
//! Decode omits unclaimed space. Rebuild reads every such interval from the
//! pristine image, preserving its bytes when regions move or change size.

use crate::codecs::common::bytes::{read_field as field, read_u32_le as u32_le};
use crate::codecs::errors::CodecError;
use crate::codecs::nintendo::n3ds::container::media_unit::media_unit_size;
use crate::codecs::{CodecHandlingConfidence, DecodedArtifact, LudaredCodecArgs};

use log::trace;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) mod metadata;

use metadata::{NcchSection, NcchVariableSectionKind, NcchVariant, section_name};

const HEADER_SIZE: usize = 0x200;
const MAGIC_OFFSET: usize = 0x100;
const NCCH_MAGIC: &[u8; 4] = b"NCCH";

/// The access descriptor's fixed size; it always follows the exheader.
const ACCESS_DESCRIPTOR_SIZE: u64 = 0x400;

const EXHEADER_SIZE_OFFSET: usize = 0x180;
const PLAIN_OFFSET: usize = 0x190;
const PLAIN_SIZE: usize = 0x194;
const LOGO_OFFSET: usize = 0x198;
const LOGO_SIZE: usize = 0x19C;
const EXEFS_OFFSET: usize = 0x1A0;
const EXEFS_SIZE: usize = 0x1A4;
const EXEFS_HASH_REGION_SIZE: usize = 0x1A8;
const ROMFS_OFFSET: usize = 0x1B0;
const ROMFS_SIZE: usize = 0x1B4;
const ROMFS_HASH_REGION_SIZE: usize = 0x1B8;

const FLAG_MEDIA_UNIT: usize = 6;
const FLAG_OTHER: usize = 7;
const OTHER_NO_CRYPTO: u8 = 0x4;

/// Parser/rebuilder shared by the public CXI and CFA variant codecs.
pub(crate) struct NcchEngine;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NcchCodecArgs {}
impl LudaredCodecArgs for NcchCodecArgs {}

#[cfg(test)]
pub(crate) mod testkit {
  use super::*;

  pub(crate) const UNIT: usize = 0x200;

  /// Builds a deterministic plaintext CXI or CFA for adapter tests.
  #[expect(
    clippy::cast_possible_truncation,
    reason = "Test-only NCCH fixture dimensions and byte patterns are deliberately narrowed to their on-disk fields."
  )]
  pub(crate) fn build(exheader_size: usize, regions: &[(&str, u32, u32)]) -> Vec<u8> {
    let unit = UNIT;
    let access_size = if exheader_size == 0 { 0 } else { 0x400 };
    let end = regions
      .iter()
      .map(|(_, offset, size)| (*offset as usize + *size as usize) * unit)
      .max()
      .unwrap_or(HEADER_SIZE + exheader_size + access_size)
      .max(HEADER_SIZE + exheader_size + access_size);
    let mut image = vec![0u8; end];
    image[0x100..0x104].copy_from_slice(NCCH_MAGIC);
    image[0x104..0x108].copy_from_slice(&((end / unit) as u32).to_le_bytes());
    image[0x108..0x110].copy_from_slice(&0x0004_0000_1234_5678u64.to_le_bytes());
    image[0x118..0x120].copy_from_slice(&0x0004_0000_1234_5678u64.to_le_bytes());
    image[0x180..0x184].copy_from_slice(&(exheader_size as u32).to_le_bytes());
    image[0x188] = 0; // 0x200-byte media units
    image[0x18F] = OTHER_NO_CRYPTO;

    for (name, offset, size) in regions {
      let (field, hash_region_field) = match *name {
        "plain.bin" => (PLAIN_OFFSET, None),
        "logo.bin" => (LOGO_OFFSET, None),
        "exefs.bin" => (EXEFS_OFFSET, Some(EXEFS_HASH_REGION_SIZE)),
        "romfs.bin" => (ROMFS_OFFSET, Some(ROMFS_HASH_REGION_SIZE)),
        _ => panic!("unknown test region {name}"),
      };
      image[field..field + 4].copy_from_slice(&offset.to_le_bytes());
      image[field + 4..field + 8].copy_from_slice(&size.to_le_bytes());
      if let Some(hash_field) = hash_region_field {
        image[hash_field..hash_field + 4].copy_from_slice(&1u32.to_le_bytes());
      }
      let start = *offset as usize * unit;
      let finish = start + *size as usize * unit;
      for (index, byte) in image[start..finish].iter_mut().enumerate() {
        *byte = (index as u8).wrapping_add(name.as_bytes()[0]);
      }
      let hash = match *name {
        "logo.bin" => Some((0x130, super::digest(&image[start..finish]))),
        "exefs.bin" => Some((
          0x1C0,
          super::digest(&image[start..start + unit.min(finish - start)]),
        )),
        "romfs.bin" => Some((
          0x1E0,
          super::digest(&image[start..start + unit.min(finish - start)]),
        )),
        _ => None,
      };
      if let Some((hash_offset, hash_bytes)) = hash {
        image[hash_offset..hash_offset + 0x20].copy_from_slice(&hash_bytes);
      }
    }
    if exheader_size > 0 {
      let exheader_end = HEADER_SIZE + exheader_size;
      let exheader_hash = super::digest(&image[HEADER_SIZE..exheader_end]);
      image[0x160..0x180].copy_from_slice(&exheader_hash);
    }
    image
  }
}

impl NcchEngine {
  /// Detects an NCCH image by its header.
  ///
  /// The bytes decide, never a file name: the 'NCCH' magic has to open the
  /// header, and the regions it declares have to sit inside the declared
  /// content size without overlapping. Region hashes are deliberately not
  /// checked here — they cover cleartext and would fail on encrypted content.
  pub(crate) fn can_handle(
    data: &[u8],
    expected: Option<NcchVariant>,
  ) -> Result<CodecHandlingConfidence, CodecError> {
    let Ok(header) = NcchHeader::parse(data) else {
      return Ok(CodecHandlingConfidence::No);
    };
    if data.len() as u64 > header.capacity()? {
      return Ok(CodecHandlingConfidence::No);
    }
    let variant = header.variant();
    if expected.is_some_and(|wanted| wanted != variant) {
      return Ok(CodecHandlingConfidence::No);
    }
    match header.layout(data) {
      Ok(layout)
        if layout
          .iter()
          .any(|(section, _)| section.kind != NcchVariableSectionKind::Padding) =>
      {
        Ok(if expected.is_some() {
          CodecHandlingConfidence::Certain
        } else {
          CodecHandlingConfidence::Likely
        })
      }
      _ => Ok(CodecHandlingConfidence::No),
    }
  }

  /// Extracts the content sections the header describes.
  pub(crate) fn decode(
    data: &[u8],
    args: Option<&str>,
    expected: Option<NcchVariant>,
  ) -> Result<Vec<DecodedArtifact>, CodecError> {
    trace!("Decoding Nintendo 3DS NCCH image");
    let _args = NcchCodecArgs::from_args(args)?;
    let variant = NcchHeader::parse(data)?.variant();
    if expected.is_some_and(|wanted| wanted != variant) {
      return Err(CodecError::Message(format!(
        "NCCH variant is {variant:?}, not the requested {expected:?}"
      )));
    }

    let header = NcchHeader::parse(data)?;
    let capacity = header.capacity()?;
    if data.len() as u64 > capacity {
      return Err(CodecError::Message(format!(
        "NCCH image is {} bytes, past its declared content size of {capacity:#x}",
        data.len()
      )));
    }
    let layout = header.layout(data)?;

    let mut artifacts = Vec::with_capacity(layout.len());
    for (section, bytes) in &layout {
      if section.kind != NcchVariableSectionKind::Padding {
        artifacts.push(DecodedArtifact {
          name: section_name(section.kind),
          data: bytes.to_vec(),
        });
      }
    }

    Ok(artifacts)
  }
  /// Rebuilds an image from its pristine layout and replacement content.
  pub(crate) fn encode(
    pristine: &[u8],
    artifacts: &[DecodedArtifact],
    expected: Option<NcchVariant>,
  ) -> Result<Vec<u8>, CodecError> {
    trace!("Encoding Nintendo 3DS NCCH image");
    let header = NcchHeader::parse(pristine)?;
    let capacity = header.capacity()?;
    if pristine.len() as u64 > capacity {
      return Err(CodecError::Message(format!(
        "NCCH image is {} bytes, past its declared content size of {capacity:#x}",
        pristine.len()
      )));
    }
    let original_layout = header.layout(pristine)?;
    let metadata_variant = header.variant();
    if expected.is_some_and(|wanted| wanted != metadata_variant) {
      return Err(CodecError::Message(format!(
        "NCCH metadata describes {metadata_variant:?}, not the requested {expected:?}"
      )));
    }

    let unit = header.media_unit()?;
    let no_crypto = header.flags[FLAG_OTHER] & OTHER_NO_CRYPTO != 0;
    let layout = Self::place(&original_layout, artifacts)?;
    let minimum_content_units = layout.image_len / unit + u64::from(layout.image_len % unit != 0);
    let minimum_content_units = u32::try_from(minimum_content_units).map_err(|_| {
      CodecError::Message(format!(
        "NCCH image would require {minimum_content_units} media units, too many for the header's content-size field"
      ))
    })?;
    let content_size = header.content_size.max(minimum_content_units);
    Self::validate_geometry(&layout, unit)?;
    let mut output_header: [u8; HEADER_SIZE] = field(pristine, 0)?;
    output_header[0x104..0x108].copy_from_slice(&content_size.to_le_bytes());
    for (placed, (_, original)) in layout.sections.iter().zip(&original_layout) {
      let (offset, hash) = match placed.kind {
        NcchVariableSectionKind::LogoRegion => (0x130, digest(placed.bytes)),
        NcchVariableSectionKind::Exheader if !no_crypto => {
          require_stored(&placed.name, placed.bytes, original)?;
          continue;
        }
        NcchVariableSectionKind::Exheader => (0x160, digest(placed.bytes)),
        NcchVariableSectionKind::Exefs | NcchVariableSectionKind::Romfs => {
          let (offset, units) = if placed.kind == NcchVariableSectionKind::Exefs {
            (0x1C0, header.exefs_hash_region_size)
          } else {
            (0x1E0, header.romfs_hash_region_size)
          };
          if units == 0 {
            continue;
          }
          if !no_crypto {
            require_stored(&placed.name, placed.bytes, original)?;
            continue;
          }
          (offset, superblock_hash(placed.bytes, units, unit)?)
        }
        _ => continue,
      };
      output_header[offset..offset + hash.len()].copy_from_slice(&hash);
    }
    Self::update_regions(&mut output_header, &layout.sections, unit)?;

    let image_len = usize::try_from(layout.image_len).map_err(|_| {
      CodecError::Message(format!(
        "NCCH image would be {} bytes, too large for this platform",
        layout.image_len
      ))
    })?;
    let mut image = Vec::with_capacity(image_len);
    image.extend_from_slice(&output_header);
    for section in &layout.sections {
      image.extend_from_slice(section.bytes);
    }

    Ok(image)
  }
}

/// The NCCH header, field by field.
struct NcchHeader {
  content_size: u32,
  exheader_size: u32,
  exefs_hash_region_size: u32,
  romfs_hash_region_size: u32,
  flags: [u8; 8],
  plain_offset: u32,
  plain_size: u32,
  logo_offset: u32,
  logo_size: u32,
  exefs_offset: u32,
  exefs_size: u32,
  romfs_offset: u32,
  romfs_size: u32,
}

impl NcchHeader {
  fn parse(data: &[u8]) -> Result<Self, CodecError> {
    let header = data.get(..HEADER_SIZE).ok_or_else(|| {
      CodecError::Message(format!(
        "NCCH header is truncated: {} bytes (Minimum: {HEADER_SIZE})",
        data.len()
      ))
    })?;

    if header.get(MAGIC_OFFSET..MAGIC_OFFSET + NCCH_MAGIC.len()) != Some(NCCH_MAGIC.as_slice()) {
      return Err(CodecError::Message(
        "Not an NCCH image: the 'NCCH' magic is missing at 0x100".to_owned(),
      ));
    }

    Ok(Self {
      content_size: u32_le(header, 0x104)?,
      exheader_size: u32_le(header, EXHEADER_SIZE_OFFSET)?,
      exefs_hash_region_size: u32_le(header, EXEFS_HASH_REGION_SIZE)?,
      romfs_hash_region_size: u32_le(header, ROMFS_HASH_REGION_SIZE)?,
      flags: field(header, 0x188)?,
      plain_offset: u32_le(header, PLAIN_OFFSET)?,
      plain_size: u32_le(header, PLAIN_SIZE)?,
      logo_offset: u32_le(header, LOGO_OFFSET)?,
      logo_size: u32_le(header, LOGO_SIZE)?,
      exefs_offset: u32_le(header, EXEFS_OFFSET)?,
      exefs_size: u32_le(header, EXEFS_SIZE)?,
      romfs_offset: u32_le(header, ROMFS_OFFSET)?,
      romfs_size: u32_le(header, ROMFS_SIZE)?,
    })
  }

  fn variant(&self) -> NcchVariant {
    if self.exheader_size > 0 {
      NcchVariant::Cxi
    } else {
      NcchVariant::Cfa
    }
  }

  fn media_unit(&self) -> Result<u64, CodecError> {
    media_unit_size(self.flags[FLAG_MEDIA_UNIT]).ok_or_else(|| {
      CodecError::Message(format!(
        "NCCH media unit size flag {} overflows a 64-bit size",
        self.flags[FLAG_MEDIA_UNIT]
      ))
    })
  }

  fn capacity(&self) -> Result<u64, CodecError> {
    u64::from(self.content_size)
      .checked_mul(self.media_unit()?)
      .ok_or_else(|| {
        CodecError::Message(format!(
          "NCCH content size {} media units overflows a 64-bit size",
          self.content_size
        ))
      })
  }

  /// The four regions the header places in media units, as (offset, size, name).
  fn declared_regions(&self) -> Vec<(u32, u32, &'static str)> {
    [
      (self.plain_offset, self.plain_size, "plain region"),
      (self.logo_offset, self.logo_size, "logo region"),
      (self.exefs_offset, self.exefs_size, "ExeFS"),
      (self.romfs_offset, self.romfs_size, "RomFS"),
    ]
    .into_iter()
    .filter(|(_, size, _)| *size > 0)
    .collect()
  }

  /// Works out every section of the image, padding included, in image order,
  /// each paired with the bytes it holds.
  ///
  /// The extended header sits at 0x200 with the access descriptor directly after
  /// it; the four unit-based regions sit where the header points. A region
  /// whose size is zero is absent, and the bytes no region claims become
  /// padding sections, so the sections cover the whole image.
  fn layout<'a>(&self, data: &'a [u8]) -> Result<Vec<(NcchSection, &'a [u8])>, CodecError> {
    let unit = self.media_unit()?;
    let mut regions: Vec<(u64, u64, &'static str)> = Vec::new();

    if self.exheader_size > 0 {
      regions.push((
        HEADER_SIZE as u64,
        u64::from(self.exheader_size),
        "exheader",
      ));
      regions.push((
        HEADER_SIZE as u64 + u64::from(self.exheader_size),
        ACCESS_DESCRIPTOR_SIZE,
        "access descriptor",
      ));
    }
    for (offset, size, name) in self.declared_regions() {
      regions.push((
        u64::from(offset)
          .checked_mul(unit)
          .ok_or_else(|| overflow("offset", name))?,
        u64::from(size)
          .checked_mul(unit)
          .ok_or_else(|| overflow("size", name))?,
        name,
      ));
    }
    regions.sort_by_key(|(offset, _, _)| *offset);

    let mut sections = Vec::new();
    let mut cursor = HEADER_SIZE as u64;

    for (offset, size, name) in regions {
      if offset < cursor {
        return Err(CodecError::Message(format!(
          "NCCH section starts at {offset:#x}, overlapping the section before it"
        )));
      }
      if offset > data.len() as u64 {
        return Err(CodecError::Message(format!(
          "NCCH {name} runs past the end of the {}-byte image",
          data.len()
        )));
      }
      if offset > cursor {
        sections.push((
          NcchSection {
            kind: NcchVariableSectionKind::Padding,
            offset: cursor,
            size: offset - cursor,
          },
          &data[usize::try_from(cursor)?..usize::try_from(offset)?],
        ));
      }
      let end = offset
        .checked_add(size)
        .ok_or_else(|| overflow("end", name))?;
      if end > data.len() as u64 {
        return Err(CodecError::Message(format!(
          "NCCH {name} runs past the end of the {}-byte image",
          data.len()
        )));
      }

      let kind = match name {
        "exheader" => NcchVariableSectionKind::Exheader,
        "access descriptor" => NcchVariableSectionKind::AccessDescriptor,
        "logo region" => NcchVariableSectionKind::LogoRegion,
        "plain region" => NcchVariableSectionKind::PlainRegion,
        "ExeFS" => NcchVariableSectionKind::Exefs,
        _ => NcchVariableSectionKind::Romfs,
      };
      sections.push((
        NcchSection { kind, offset, size },
        &data[usize::try_from(offset)?..usize::try_from(end)?],
      ));
      cursor = end;
    }

    if cursor < data.len() as u64 {
      sections.push((
        NcchSection {
          kind: NcchVariableSectionKind::Padding,
          offset: cursor,
          size: data.len() as u64 - cursor,
        },
        &data[usize::try_from(cursor)?..],
      ));
    }

    if sections
      .iter()
      .all(|(section, _)| section.kind == NcchVariableSectionKind::Padding)
    {
      return Err(CodecError::Message(
        "NCCH image declares no regions".to_owned(),
      ));
    }

    Ok(sections)
  }
}

/// A section placed at its final offset, with the bytes it contributes.
struct PlacedSection<'a> {
  kind: NcchVariableSectionKind,
  name: String,
  position: u64,
  size: u64,
  bytes: &'a [u8],
}

/// The final layout of a rebuild and the image length it covers.
struct NcchLayout<'a> {
  sections: Vec<PlacedSection<'a>>,
  image_len: u64,
}

impl NcchEngine {
  fn place<'a>(
    original: &[(NcchSection, &'a [u8])],
    artifacts: &'a [DecodedArtifact],
  ) -> Result<NcchLayout<'a>, CodecError> {
    let mut files = BTreeMap::new();
    for file in artifacts {
      if files
        .insert(file.name.as_str(), file.data.as_slice())
        .is_some()
      {
        return Err(CodecError::DuplicateArtifact(file.name.clone()));
      }
    }
    let mut sections = Vec::with_capacity(original.len());
    let mut position = HEADER_SIZE as u64;
    for (section, original_bytes) in original {
      let name = section_name(section.kind);
      let bytes = if section.kind == NcchVariableSectionKind::Padding {
        *original_bytes
      } else {
        let bytes = files
          .remove(name.as_str())
          .ok_or_else(|| CodecError::Message(format!("Expected a {name} artifact, found none")))?;
        if bytes.is_empty() {
          return Err(CodecError::Message(format!("NCCH {name} is empty")));
        }
        bytes
      };
      if matches!(
        section.kind,
        NcchVariableSectionKind::Exheader | NcchVariableSectionKind::AccessDescriptor
      ) && bytes.len() != original_bytes.len()
      {
        return Err(CodecError::Message(format!(
          "NCCH {name} has a fixed size of {} bytes",
          original_bytes.len()
        )));
      }
      let size = bytes.len() as u64;
      let next = position
        .checked_add(size)
        .ok_or_else(|| overflow("size", &name))?;
      sections.push(PlacedSection {
        kind: section.kind,
        name,
        position,
        size,
        bytes,
      });
      position = next;
    }
    if let Some(name) = files.keys().next() {
      return Err(CodecError::Message(format!("Unexpected artifact: {name}")));
    }
    Ok(NcchLayout {
      sections,
      image_len: position,
    })
  }

  /// Checks the fixed regions, the media-unit alignment and the declared size.
  fn validate_geometry(layout: &NcchLayout<'_>, unit: u64) -> Result<(), CodecError> {
    let mut regions = 0usize;
    for section in &layout.sections {
      if !matches!(
        section.kind,
        NcchVariableSectionKind::LogoRegion
          | NcchVariableSectionKind::PlainRegion
          | NcchVariableSectionKind::Exefs
          | NcchVariableSectionKind::Romfs
      ) {
        continue;
      }
      if section.size == 0 {
        return Err(CodecError::Message(format!(
          "NCCH {} is empty, which no region can be",
          section.name
        )));
      }
      for (value, what) in [
        (section.position, "offset"),
        (section.size, "size"),
      ] {
        if value % unit != 0 {
          return Err(CodecError::Message(format!(
            "NCCH section {what} is {value:#x}, not a whole number of {unit:#x}-byte media units"
          )));
        }
        if value / unit > u64::from(u32::MAX) {
          return Err(CodecError::Message(format!(
            "NCCH section {what} is {value:#x}, too large for the header's media-unit field"
          )));
        }
      }
      regions += 1;
    }

    if regions == 0 {
      return Err(CodecError::Message(
        "NCCH metadata describes no regions".to_owned(),
      ));
    }

    Ok(())
  }

  fn update_regions(
    header: &mut [u8; HEADER_SIZE],
    placed: &[PlacedSection<'_>],
    unit: u64,
  ) -> Result<(), CodecError> {
    for (offset, size, kind) in [
      (
        PLAIN_OFFSET,
        PLAIN_SIZE,
        NcchVariableSectionKind::PlainRegion,
      ),
      (LOGO_OFFSET, LOGO_SIZE, NcchVariableSectionKind::LogoRegion),
      (EXEFS_OFFSET, EXEFS_SIZE, NcchVariableSectionKind::Exefs),
      (ROMFS_OFFSET, ROMFS_SIZE, NcchVariableSectionKind::Romfs),
    ] {
      let section = placed.iter().find(|section| section.kind == kind);
      let offset_units = match section {
        Some(section) => units(section.position, unit, "offset")?,
        None => 0,
      };
      let size_units = match section {
        Some(section) => units(section.size, unit, "size")?,
        None => 0,
      };
      header[offset..offset + 4].copy_from_slice(&offset_units.to_le_bytes());
      header[size..size + 4].copy_from_slice(&size_units.to_le_bytes());
    }

    Ok(())
  }
}

/// A byte count as a count of whole media units that fit the header field.
fn units(value: u64, unit: u64, what: &str) -> Result<u32, CodecError> {
  u32::try_from(value / unit).map_err(|_| {
    CodecError::Message(format!(
      "NCCH section {what} is {value:#x}, too large for the header's media-unit field"
    ))
  })
}

/// The SHA-256 of a region's bytes.
fn digest(bytes: &[u8]) -> [u8; 0x20] {
  let mut hasher = Sha256::new();
  hasher.update(bytes);
  hasher.finalize().into()
}

/// The hash of the first `hash_region_size` media units of a region, clamped
/// to what the region actually holds.
fn superblock_hash(
  bytes: &[u8],
  hash_region_size: u32,
  unit: u64,
) -> Result<[u8; 0x20], CodecError> {
  let covered = u64::from(hash_region_size).min(bytes.len() as u64 / unit) * unit;
  Ok(digest(&bytes[..usize::try_from(covered)?]))
}

/// Refuses a rebuild that changes a region stored as ciphertext: its recorded
/// hash covers bytes this codec cannot see, so a change would leave it stale.
fn require_stored(name: &str, bytes: &[u8], recorded: &[u8]) -> Result<(), CodecError> {
  if bytes != recorded {
    return Err(CodecError::Message(format!(
      "NCCH {name} is encrypted: its hash covers the decrypted bytes, so it cannot be \
       replaced or resized without decryption"
    )));
  }

  Ok(())
}

fn overflow(field: &str, name: &str) -> CodecError {
  CodecError::Message(format!("NCCH {name} {field} overflows a 64-bit size"))
}

#[cfg(test)]
mod tests;
