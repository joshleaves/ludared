//! Allocate growing files without moving directory trees or other fixed blocks.
use super::metadata::{DataExtent, FileLayout};
use super::rebuild::refresh_tag;
use super::volume::{
  TAG_ANCHOR, TAG_FILE_ENTRY, TAG_LOGICAL_VOLUME, TAG_PARTITION, UdfReading, check_tag, u16_at,
  u32_at,
};
use crate::codecs::DecodedArtifact;
use crate::codecs::cdrom::common::BLOCK_SIZE;
use crate::codecs::errors::CodecError;
use std::collections::{BTreeMap, BTreeSet};

fn error(message: &str) -> CodecError {
  CodecError::Message(format!("UDF {message}"))
}

fn block_mut(image: &mut [u8], block: usize) -> Result<&mut [u8], CodecError> {
  let start = block
    .checked_mul(BLOCK_SIZE)
    .ok_or_else(|| error("block offset overflow"))?;
  image
    .get_mut(start..)
    .and_then(|bytes| bytes.get_mut(..BLOCK_SIZE))
    .ok_or_else(|| error("descriptor outside the image"))
}

fn put(bytes: &mut [u8], offset: usize, value: usize) -> Result<(), CodecError> {
  bytes[offset..offset + 4].copy_from_slice(&u32::try_from(value)?.to_le_bytes());
  Ok(())
}

fn set_location(bytes: &mut [u8], block: usize) -> Result<(), CodecError> {
  put(bytes, 12, block)?;
  refresh_tag(bytes)
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "All extents have been checked against the length of the image in memory."
)]
fn blocks(extent: &DataExtent) -> std::ops::Range<usize> {
  let start = (extent.offset / BLOCK_SIZE as u64) as usize;
  start..start + extent.length.div_ceil(BLOCK_SIZE)
}

// A recorded extent has a 30-bit length. Split only on block boundaries,
// keeping the short/long descriptor format and any implementation-use bytes.
pub(super) fn allocate(
  image: &mut [u8],
  file: &mut FileLayout,
  start: usize,
  length: usize,
  base: usize,
) -> Result<(), CodecError> {
  const MAX: usize = (1 << 30) - BLOCK_SIZE;
  if start < base && !file.file_entry_offsets.is_empty() && length != 0 {
    return Err(error("allocation before the partition"));
  }
  let mut extents = Vec::new();
  for offset in (0..length).step_by(MAX) {
    extents.push(DataExtent {
      offset: (start * BLOCK_SIZE + offset) as u64,
      length: MAX.min(length - offset),
    });
  }
  for &offset in &file.file_entry_offsets {
    let entry = block_mut(image, usize::try_from(offset)? / BLOCK_SIZE)?;
    check_tag(entry, TAG_FILE_ENTRY)?;
    let stride = match u16_at(entry, 34)? & 7 {
      0 => 8,
      1 => 16,
      _ => return Err(error("unknown allocation descriptor format")),
    };
    let ad = 176 + u32_at(entry, 168)? as usize;
    let old_len = u32_at(entry, 172)? as usize;
    let new_len = stride * extents.len();
    if ad + new_len > BLOCK_SIZE {
      return Err(error("allocation descriptors exceed the File Entry"));
    }
    if new_len > old_len
      && entry[ad + old_len..ad + new_len]
        .iter()
        .any(|&byte| byte != 0)
    {
      return Err(error(
        "new allocation descriptors would overwrite opaque File Entry data",
      ));
    }
    for (index, extent) in extents.iter().enumerate() {
      put(entry, ad + index * stride, extent.length)?;
      put(entry, ad + index * stride + 4, blocks(extent).start - base)?;
    }
    if old_len > new_len {
      entry[ad + new_len..ad + old_len].fill(0);
    }
    put(entry, 172, new_len)?;
    entry[64..72].copy_from_slice(&(length.div_ceil(BLOCK_SIZE) as u64).to_le_bytes());
    if old_len != new_len {
      entry[10..12].copy_from_slice(&u16::try_from(ad + new_len - 16)?.to_le_bytes());
    }
    refresh_tag(entry)?;
  }
  file.extents = extents;
  Ok(())
}

pub(super) fn place(
  image: &mut Vec<u8>,
  udf: &UdfReading,
  files: &mut [FileLayout],
  supplied: &BTreeMap<&str, &DecodedArtifact>,
  bridge: bool,
) -> Result<(), CodecError> {
  let base = udf.partition_start as usize;
  let end = base + udf.partition_length as usize;
  let original_blocks = image.len() / BLOCK_SIZE;
  // The primary anchor cannot move. Insert new blocks immediately before
  // the trailing VDS and anchors unless the partition ends before block 256.
  let trailing_files = bridge
    && files
      .iter()
      .flat_map(|f| &f.extents)
      .any(|extent| extent.length != 0 && blocks(extent).end > end);
  let append = if end <= 256 || trailing_files {
    original_blocks
  } else {
    end
  };
  let mut next = 0;
  let mut plans = Vec::new();
  files.sort_by_key(|file| file.extents.first().map_or(u64::MAX, |e| e.offset));
  let movable = !bridge && !udf.has_space_map && files.iter().all(|f| f.extents.len() == 1);
  let allocations: Vec<_> = files
    .iter()
    .flat_map(|f| f.extents.iter().map(blocks))
    .collect();
  let mut cursor = append;
  for (index, file) in files.iter().enumerate() {
    let len = supplied[file.artifact.as_str()].data.len();
    let capacity = file.extents.iter().map(|e| e.length).sum::<usize>();
    let old = file.extents.first().map_or(append, |e| blocks(e).start);
    if len <= capacity && (!movable || old >= next) {
      continue;
    }
    let size = len.max(capacity);
    let count = size.div_ceil(BLOCK_SIZE);
    let candidate = old.max(next);
    let fits = movable
      && cursor == append
      && (candidate + count <= end || append == end)
      && (candidate..(candidate + count).min(end)).all(|b| {
        allocations.iter().any(|r| r.contains(&b))
          || image[b * BLOCK_SIZE..(b + 1) * BLOCK_SIZE]
            .iter()
            .all(|&v| v == 0)
      });
    let start = if !movable
      && file.extents.len() == 1
      && count == blocks(&file.extents[0]).len()
      && old >= base
    {
      old
    } else if fits {
      next = candidate + count;
      cursor = cursor.max(next);
      candidate
    } else if !movable
      && old >= base
      && file.extents.len() == 1
      && blocks(&file.extents[0]).end == cursor
      && cursor == end
    {
      cursor = old + count;
      old
    } else {
      let start = cursor;
      cursor += count;
      start
    };
    plans.push((index, start, size));
  }
  let mut released = BTreeSet::new();
  if udf.has_space_map {
    for &(index, start, size) in &plans {
      let file = &files[index];
      for block in file.extents.iter().flat_map(blocks) {
        if !(start..start + size.div_ceil(BLOCK_SIZE)).contains(&block)
          && (base..end).contains(&block)
        {
          released.insert(block - base);
        }
      }
    }
  }
  let new_end = if cursor > append { cursor } else { end };
  let (new_end, freed) = extend(image, udf, append, new_end, &released)?;
  // Move later allocations first so a preceding file never destroys their slack.
  for (index, start, size) in plans.into_iter().rev() {
    let file = &mut files[index];
    if let [extent] = file.extents.as_slice()
      && extent.length != 0
    {
      let range = blocks(extent);
      let destination = start * BLOCK_SIZE;
      let old_bytes = range.len() * BLOCK_SIZE;
      image.copy_within(
        range.start * BLOCK_SIZE..range.end * BLOCK_SIZE,
        destination,
      );
      if range.start < start {
        image[range.start * BLOCK_SIZE..range.end.min(start) * BLOCK_SIZE].fill(0);
      }
      if size > old_bytes {
        image[destination + old_bytes..destination + size].fill(0);
      }
    } else {
      super::rebuild::write_file_extents(image, file, &[])?;
    }
    allocate(image, file, start, size, base)?;
  }
  update_partition_length(
    image,
    udf.partition_start,
    udf.partition_length,
    u32::try_from(new_end - base)?,
    freed,
  )?;
  Ok(())
}

fn sequences(image: &[u8]) -> Result<Vec<usize>, CodecError> {
  let anchor = &image[256 * BLOCK_SIZE..257 * BLOCK_SIZE];
  check_tag(anchor, TAG_ANCHOR)?;
  let mut blocks = BTreeSet::new();
  for offset in [16, 24] {
    let count = (u32_at(anchor, offset)? as usize).div_ceil(BLOCK_SIZE);
    let start = u32_at(anchor, offset + 4)? as usize;
    if count > 256 {
      return Err(error("volume descriptor sequence is too large"));
    }
    for block in start..start + count {
      let descriptor = image
        .get(block * BLOCK_SIZE..)
        .ok_or_else(|| error("volume descriptor outside the image"))?;
      blocks.insert(block);
      if u16_at(descriptor, 0)? == 8 {
        break;
      }
    }
  }
  Ok(blocks.into_iter().collect())
}

pub(super) fn extend(
  image: &mut Vec<u8>,
  udf: &UdfReading,
  append: usize,
  end: usize,
  released: &BTreeSet<usize>,
) -> Result<(usize, usize), CodecError> {
  let base = udf.partition_start as usize;
  let old_end = base + udf.partition_length as usize;
  if end <= old_end {
    return Ok((old_end, 0));
  }
  let original_blocks = image.len() / BLOCK_SIZE;
  let descriptors = sequences(image)?;
  let mut partitions = Vec::new();
  for &block in &descriptors {
    let descriptor = block_mut(image, block)?;
    if u16_at(descriptor, 0)? == TAG_PARTITION && u32_at(descriptor, 188)? == udf.partition_start {
      check_tag(descriptor, TAG_PARTITION)?;
      partitions.push(block);
    }
  }
  let Some(&first) = partitions.first() else {
    return Err(error("missing partition descriptor"));
  };
  let header = block_mut(image, first)?[56..96].to_vec();
  let mut new_end = end;
  let mut maps = Vec::new();
  for field in [8, 32] {
    let bytes = u32_at(&header, field)? as usize;
    if bytes == 0 {
      continue;
    }
    let block = base + u32_at(&header, field + 4)? as usize;
    if block + bytes.div_ceil(BLOCK_SIZE) > old_end {
      return Err(error("bitmap outside partition"));
    }
    maps.push((field, block, bytes));
  }
  let mut moved = BTreeMap::new();
  // A larger bitmap also needs bits for its own new blocks.
  loop {
    let mut next = end;
    for &(field, _, bytes) in &maps {
      let required = (24 + (new_end - base).div_ceil(8)).div_ceil(BLOCK_SIZE);
      if required > bytes.div_ceil(BLOCK_SIZE) {
        moved.insert(field, (next, required));
        next += required;
      }
    }
    if new_end == next {
      break;
    }
    new_end = next;
  }
  let mut freed = released.clone();
  for &(field, block, bytes) in &maps {
    if moved.contains_key(&field) {
      freed.extend(block - base..block - base + bytes.div_ceil(BLOCK_SIZE));
    }
  }
  let delta = new_end - append;
  // If N-256 is inside the old partition, leave room for its replacement
  // outside every new allocation, even on an image with no trailing padding.
  let secondary = original_blocks - 257;
  let extra = if secondary < append
    && secondary != 256
    && check_tag(block_mut(image, secondary)?, TAG_ANCHOR).is_ok()
  {
    257
  } else {
    0
  };
  let new_blocks = original_blocks + delta + extra;
  u32::try_from(new_blocks)?;
  let trailing = trailing_anchors(image);
  image.resize(new_blocks * BLOCK_SIZE, 0);
  image.copy_within(
    append * BLOCK_SIZE..original_blocks * BLOCK_SIZE,
    new_end * BLOCK_SIZE,
  );
  image[append * BLOCK_SIZE..new_end * BLOCK_SIZE].fill(0);
  relocate_tail(
    image,
    original_blocks,
    append,
    delta,
    &descriptors,
    trailing,
  )?;
  let count = new_end - base;
  let mut fields = header.clone();
  for &(field, block, bytes) in &maps {
    let (destination, capacity) = moved
      .get(&field)
      .copied()
      .unwrap_or_else(|| (block, bytes.div_ceil(BLOCK_SIZE)));
    let size = count.div_ceil(8);
    if destination != block {
      image.copy_within(
        block * BLOCK_SIZE..block * BLOCK_SIZE + bytes,
        destination * BLOCK_SIZE,
      );
      put(&mut fields, field + 4, destination - base)?;
    }
    if 24 + size > bytes {
      put(&mut fields, field, capacity * BLOCK_SIZE)?;
    }
    let bitmap = &mut image[destination * BLOCK_SIZE..(destination + capacity) * BLOCK_SIZE];
    check_tag(bitmap, 264)?;
    if u32_at(bitmap, 16)? != udf.partition_length
      || 24 + (udf.partition_length as usize).div_ceil(8) > bytes
    {
      return Err(error("invalid free-space descriptors in partition bitmap"));
    }
    put(bitmap, 16, count)?;
    put(bitmap, 20, size)?;
    for bit in udf.partition_length as usize..size * 8 {
      bitmap[24 + bit / 8] &= !(1 << (bit % 8));
    }
    if field == 8 || u32_at(&header, 8)? == 0 && u32_at(&header, 0)? == 0 {
      for &bit in &freed {
        bitmap[24 + bit / 8] |= 1 << (bit % 8);
      }
    }
    if u16_at(bitmap, 10)? > 8 {
      bitmap[10..12].copy_from_slice(&u16::try_from(8 + size)?.to_le_bytes());
    }
    set_location(bitmap, destination - base)?;
  }
  if !freed.is_empty() && u32_at(&header, 8)? == 0 {
    let table = if u32_at(&header, 0)? != 0 { 0 } else { 24 };
    if u32_at(&header, table)? != 0 {
      let block = base + u32_at(&header, table + 4)? as usize;
      release_to_table(block_mut(image, block)?, &freed)?;
    }
  }
  for block in partitions {
    let pd = block_mut(
      image,
      if block >= append {
        block + delta
      } else {
        block
      },
    )?;
    pd[56..96].copy_from_slice(&fields);
    refresh_tag(pd)?;
  }
  let free_count = if !maps.is_empty() || u32_at(&header, 0)? != 0 || u32_at(&header, 24)? != 0 {
    freed.len()
  } else {
    0
  };
  Ok((new_end, free_count))
}

pub(super) fn update_partition_length(
  image: &mut [u8],
  start: u32,
  old: u32,
  new: u32,
  freed: usize,
) -> Result<(), CodecError> {
  if new <= old {
    return Ok(());
  }
  let mut found = false;
  for block in sequences(image)? {
    let descriptor = block_mut(image, block)?;
    if u16_at(descriptor, 0)? != TAG_PARTITION || u32_at(descriptor, 188)? != start {
      continue;
    }
    check_tag(descriptor, TAG_PARTITION)?;
    if u32_at(descriptor, 192)? != old {
      return Err(error("partition length differs between descriptors"));
    }
    put(descriptor, 192, new as usize)?;
    refresh_tag(descriptor)?;
    found = true;
  }
  if !found {
    return Err(error("missing partition descriptor"));
  }
  update_integrity(image, new as usize, freed)
}

fn release_to_table(table: &mut [u8], freed: &BTreeSet<usize>) -> Result<(), CodecError> {
  check_tag(table, 263)?;
  let len = u32_at(table, 36)? as usize;
  let entries = table
    .get(40..40 + len)
    .ok_or_else(|| error("invalid free-space table length"))?;
  let mut ranges = Vec::new();
  if !len.is_multiple_of(8) {
    return Err(error("invalid free-space table entries"));
  }
  for ad in entries.as_chunks::<8>().0 {
    let start = u32_at(ad, 4)? as usize;
    let length = u32_at(ad, 0)?;
    if length >> 30 == 3 {
      return Err(error("continued free-space table"));
    }
    ranges.push(start..start + ((length & 0x3fff_ffff) as usize).div_ceil(BLOCK_SIZE));
  }
  ranges.extend(freed.iter().map(|&b| b..b + 1));
  ranges.sort_by_key(|r| r.start);
  let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
  for range in ranges {
    if let Some(last) = merged.last_mut()
      && last.end == range.start
      && range.end - last.start < (1 << 30) / BLOCK_SIZE
    {
      last.end = range.end;
    } else {
      merged.push(range);
    }
  }
  let bytes = merged.len() * 8;
  if 40 + bytes > table.len() {
    return Err(error("free-space table exceeds its descriptor"));
  }
  table[40..40 + len].fill(0);
  for (i, range) in merged.iter().enumerate() {
    put(table, 40 + 8 * i, range.len() * BLOCK_SIZE)?;
    put(table, 44 + 8 * i, range.start)?;
  }
  put(table, 36, bytes)?;
  table[10..12].copy_from_slice(&u16::try_from(24 + bytes)?.to_le_bytes());
  refresh_tag(table)
}

// mkisofs can fill the end of the image with consecutive copies of the
// anchor. Only follow valid, self-locating descriptors back from the end.
pub(super) fn trailing_anchors(image: &[u8]) -> std::ops::Range<usize> {
  let blocks = image.as_chunks::<BLOCK_SIZE>().0;
  let mut start = blocks.len();
  while start > 257 {
    let old = start - 1;
    let block = &blocks[old];
    if check_tag(block, TAG_ANCHOR).is_err()
      || u32_at(block, 12).ok().map(|n| n as usize) != Some(old)
    {
      break;
    }
    start = old;
  }
  start..blocks.len()
}

// Absolute addresses are used outside the partition. Inside it, addresses
// remain relative to an unchanged partition start.
fn relocate_tail(
  image: &mut [u8],
  old_blocks: usize,
  split: usize,
  delta: usize,
  descriptors: &[usize],
  trailing: std::ops::Range<usize>,
) -> Result<(), CodecError> {
  let growth = image.len() / BLOCK_SIZE - old_blocks;
  if delta == 0 {
    return Ok(());
  }
  let moved = |block: usize| if block >= split { block + delta } else { block };
  let mut anchors = BTreeSet::from([
    256,
    old_blocks - 1,
    old_blocks - 257,
  ]);
  anchors.extend(trailing);
  for old in anchors {
    let source = moved(old);
    let anchor = block_mut(image, source)?;
    if check_tag(anchor, TAG_ANCHOR).is_err() || u32_at(anchor, 12)? as usize != old {
      continue;
    }
    let dest = if old != 256 && (old == old_blocks - 1 || old == old_blocks - 257) {
      old + growth
    } else {
      source
    };
    if dest != source {
      if block_mut(image, dest)?.iter().any(|&v| v != 0) {
        return Err(error("secondary anchor would overwrite data"));
      }
      image.copy_within(
        source * BLOCK_SIZE..(source + 1) * BLOCK_SIZE,
        dest * BLOCK_SIZE,
      );
      block_mut(image, source)?.fill(0);
    }
    let anchor = block_mut(image, dest)?;
    for offset in [20, 28] {
      let block = u32_at(anchor, offset)? as usize;
      put(anchor, offset, moved(block))?;
    }
    set_location(anchor, dest)?;
  }
  let mut integrity = BTreeSet::new();
  for &old in descriptors {
    let block = moved(old);
    let descriptor = block_mut(image, block)?;
    let tag = u16_at(descriptor, 0)?;
    if tag == 0 {
      continue;
    }
    if tag == TAG_LOGICAL_VOLUME {
      check_tag(descriptor, tag)?;
      let start = u32_at(descriptor, 436)? as usize;
      let count = (u32_at(descriptor, 432)? as usize).div_ceil(BLOCK_SIZE);
      if count > old_blocks {
        return Err(error("invalid integrity sequence length"));
      }
      integrity.extend(start..start + count);
      put(descriptor, 436, moved(start))?;
    }
    if tag == 7 {
      check_tag(descriptor, tag)?;
      let count = u32_at(descriptor, 20)? as usize;
      for i in 0..count {
        let start = u32_at(descriptor, 28 + 8 * i)? as usize;
        put(descriptor, 28 + 8 * i, moved(start))?;
      }
    }
    if block != old || matches!(tag, 7 | TAG_LOGICAL_VOLUME) {
      set_location(descriptor, block)?;
    }
  }
  for old in integrity {
    if moved(old) != old {
      let entry = block_mut(image, moved(old))?;
      if matches!(u16_at(entry, 0)?, 8 | 9) {
        let next = u32_at(entry, 36)? as usize;
        put(entry, 36, moved(next))?;
        set_location(entry, moved(old))?;
      }
    }
  }
  Ok(())
}

fn update_integrity(image: &mut [u8], count: usize, freed: usize) -> Result<(), CodecError> {
  let mut seen = BTreeSet::new();
  for block in sequences(image)? {
    let lvd = block_mut(image, block)?;
    if u16_at(lvd, 0)? != TAG_LOGICAL_VOLUME {
      continue;
    }
    let mut start = u32_at(lvd, 436)? as usize;
    let mut bytes = u32_at(lvd, 432)? as usize;
    while bytes != 0 && seen.insert(start) {
      let range = start..start + bytes.div_ceil(BLOCK_SIZE);
      bytes = 0;
      for position in range {
        let descriptor = block_mut(image, position)?;
        if u16_at(descriptor, 0)? != 9 {
          break;
        }
        check_tag(descriptor, 9)?;
        if u32_at(descriptor, 72)? != 1 {
          return Err(error("invalid integrity partition count"));
        }
        let free = u32_at(descriptor, 80)?;
        if free != u32::MAX {
          put(descriptor, 80, free as usize + freed)?;
        }
        if u32_at(descriptor, 84)? != u32::MAX {
          put(descriptor, 84, count)?;
        }
        bytes = u32_at(descriptor, 32)? as usize;
        start = u32_at(descriptor, 36)? as usize;
        refresh_tag(descriptor)?;
        if bytes != 0 {
          break;
        }
      }
    }
  }
  Ok(())
}

// For mixed bridges only the file records change. Keep the ISO directories
// and path tables fixed so that UDF-only allocations remain addressable.
pub(super) fn sync_iso(
  image: &mut [u8],
  files: &[FileLayout],
  supplied: &BTreeMap<&str, &DecodedArtifact>,
) -> Result<(), CodecError> {
  use super::iso_volume;
  use crate::codecs::cdrom::filesystem::iso9660::OutOfBoundsEntries;
  let reading = iso_volume::read_layout(image, OutOfBoundsEntries::Preserve)?;
  let mut layout = reading.layout;
  let mut changes = BTreeMap::new();
  for directory in &mut layout.directories {
    let mut changed = false;
    for record in directory.records.iter_mut().filter(|r| r.is_file()) {
      let name = if directory.path.is_empty() {
        record.artifact_name().to_owned()
      } else {
        format!("{}/{}", directory.path, record.artifact_name())
      };
      let Some(file) = files.iter().find(|f| f.iso_name.as_deref() == Some(&name)) else {
        continue;
      };
      let length = u32::try_from(supplied[file.artifact.as_str()].data.len())?;
      let extent = u32::try_from(blocks(&file.extents[0]).start)?;
      if record.extent == extent && record.length == length {
        continue;
      }
      changes.insert((record.extent, record.length), (extent, length));
      record.length = length;
      record.extent = extent;
      changed = true;
    }
    if changed {
      let data = iso_volume::serialize_directory(directory)?;
      let start = directory.extent as usize * BLOCK_SIZE;
      image
        .get_mut(start..start + data.len())
        .ok_or_else(|| error("bridge directory outside image"))?
        .copy_from_slice(&data);
    }
  }
  let size = layout
    .volume_space_size
    .max(u32::try_from(image.len() / BLOCK_SIZE)?);
  let mut trees = Vec::new();
  for number in iso_volume::DESCRIPTOR_SECTOR as usize.. {
    let descriptor = block_mut(image, number)?;
    match descriptor[0] {
      255 => break,
      1 | 2 => {
        if number != iso_volume::DESCRIPTOR_SECTOR as usize {
          if u16_at(descriptor, 128)? as usize != BLOCK_SIZE {
            return Err(error("unsupported supplementary ISO block size"));
          }
          trees.push((u32_at(descriptor, 158)?, u32_at(descriptor, 166)?));
        }
        descriptor[80..84].copy_from_slice(&size.to_le_bytes());
        descriptor[84..88].copy_from_slice(&size.to_be_bytes());
      }
      _ => {}
    }
  }
  // Supplementary trees (e.g. Joliet) can name the same data differently.
  // Match their records by original physical extent and length.
  let mut seen: BTreeSet<_> = layout
    .directories
    .iter()
    .map(|directory| directory.extent)
    .collect();
  while let Some((sector, length)) = trees.pop() {
    if !seen.insert(sector) {
      continue;
    }
    let start = sector as usize * BLOCK_SIZE;
    let directory = image
      .get_mut(start..start + length as usize)
      .ok_or_else(|| error("supplementary ISO directory outside image"))?;
    for block in directory.chunks_mut(BLOCK_SIZE) {
      let mut rest = block;
      while let Some(&size) = rest.first().filter(|&&size| size != 0) {
        let (record, tail) = rest
          .split_at_mut_checked(usize::from(size))
          .filter(|(r, _)| r.len() >= 34)
          .ok_or_else(|| error("invalid supplementary ISO record"))?;
        rest = tail;
        let key = (u32_at(record, 2)?, u32_at(record, 10)?);
        if record[25] & 2 != 0 {
          trees.push(key);
        } else if let Some((extent, length)) = changes.get(&key) {
          record[2..6].copy_from_slice(&extent.to_le_bytes());
          record[6..10].copy_from_slice(&extent.to_be_bytes());
          record[10..14].copy_from_slice(&length.to_le_bytes());
          record[14..18].copy_from_slice(&length.to_be_bytes());
        }
      }
    }
  }
  Ok(())
}
