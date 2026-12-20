//! NCCH metadata required to rebuild an image: every header field, the region
//! hashes, and the layout the regions sit in.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NcchVariant {
  Cxi,
  Cfa,
}

/// The kind of a variable section in the NCCH image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NcchVariableSectionKind {
  Exheader,
  AccessDescriptor,
  LogoRegion,
  PlainRegion,
  Exefs,
  Romfs,
  Padding,
}

pub(crate) fn section_name(kind: NcchVariableSectionKind) -> String {
  match kind {
    NcchVariableSectionKind::Exheader => "exheader.bin".to_owned(),
    NcchVariableSectionKind::AccessDescriptor => "access_descriptor.bin".to_owned(),
    NcchVariableSectionKind::LogoRegion => "logo_region.bin".to_owned(),
    NcchVariableSectionKind::PlainRegion => "plain_region.bin".to_owned(),
    NcchVariableSectionKind::Exefs => "exefs.bin".to_owned(),
    NcchVariableSectionKind::Romfs => "romfs.bin".to_owned(),
    NcchVariableSectionKind::Padding => "padding".to_owned(),
  }
}

/// One section of an NCCH image, with its kind, offset, and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NcchSection {
  /// The kind of this section.
  pub kind: NcchVariableSectionKind,
  /// Where the section sits, in bytes from the start of the image.
  pub offset: u64,
  /// The size of the section in bytes.
  pub size: u64,
}
