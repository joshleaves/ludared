//! NCSD metadata read from the pristine CCI image.

pub(crate) fn partition_name(index: usize) -> String {
  format!("partition{index}.ncch")
}

pub(crate) fn partition_index(name: &str) -> Option<usize> {
  name
    .strip_prefix("partition")?
    .strip_suffix(".ncch")?
    .parse()
    .ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PartitionMetadata {
  pub index: usize,
  pub offset: u32,
  pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NcsdMetadata {
  /// Preserved verbatim; cannot be recomputed without Nintendo's private key.
  pub signature: String,

  pub image_size: u32,
  pub media_id: u64,
  pub partition_fs_types: [u8; 8],
  pub partition_crypto_types: [u8; 8],
  pub flags: [u8; 8],
  pub exheader_hash: String,
  pub additional_header_size: u32,
  pub sector_zero_offset: u32,
  pub partition_ids: [u64; 8],
  pub header_reserved: String,

  /// Original layout; offsets and sizes are recalculated on rebuild.
  pub partitions: Vec<PartitionMetadata>,
}
