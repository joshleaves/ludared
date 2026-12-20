//! Logical PlayStation STR/XA sector demultiplexer.
//!
//! This codec operates on the *cooked* payload stream produced by the outer
//! CD-ROM Mode 2 XA / ISO 9660 codecs, NOT on raw 2352-byte CD sectors.
//!
//! Outputs video.str and audio.xa. The original sector layout comes from the
//! pristine during rebuilding.
//! Padding sectors are assumed to contain 0x00 and are regenerated as zeros
//! during encoding; they do not produce a separate artifact.
//!
//! The source has no XA subheaders: classification is necessarily heuristic.
//! This implementation targets the observed Fuuraiki convention: Form1 video
//! sectors begin with 60 01 01 80, padding sectors are all zero, and remaining
//! sectors are Form2 audio. It rejects ambiguous/truncated inputs rather than
//! silently generating a misleading layout. It is NOT a generic STR parser.
//!
//! Rebuilding uses the two payload artifacts and zero-fills padding sectors. Sector
//! counts are fixed by the pristine layout; modifying a stream must preserve its number
//! of sectors. Changes to the outer XA sector subheaders are outside this
//! codec's scope.

use crate::codecs::errors::CodecError;
use crate::codecs::{Codec, CodecHandlingConfidence, CodecKind, DecodedArtifact};

pub(crate) struct StrXa;

const VIDEO_SIZE: usize = 2048;
const AUDIO_SIZE: usize = 2324;
const MAGIC: [u8; 4] = [
  0x60,
  0x01,
  0x01,
  0x80,
];
const PADDING: u8 = 0;
const VIDEO: u8 = 1;
const AUDIO: u8 = 2;

const CODEC_ID: &str = "std/sony/playstation/graphics/str_xa";
const CODEC_NAME: &str = "PlayStation STR/XA demultiplexer";
const CODEC_DESC: &str = r#"PlayStation STR/XA cooked-sector demultiplexer.

Input: concatenated Mode 2 XA user-data payloads, with 2048-byte Form1 video
sectors and 2324-byte Form2 audio sectors, as emitted by the outer CD-ROM codec.
This is NOT a raw 2352-byte STR file.

Artifacts:
  video.str    all 2048-byte video sectors in original order
  audio.xa     all 2324-byte audio payloads in original order

Padding sectors are assumed to be zero-filled and are regenerated as 0x00.

Detection is Fuuraiki-specific: 60 01 01 80 marks video, an all-zero 2048-byte
sector marks padding, and other 2324-byte payloads are treated as audio. Because
XA subheaders were removed by the outer codec, this cannot distinguish every
possible Form1 payload from Form2 audio. Do not apply to arbitrary STR files
without verifying their conventions.

Encoding uses the pristine sector interleaving and requires matching sector
counts; it does not reflow sectors or modify the outer XA subheaders. No arguments.
"#;

fn error(message: impl Into<String>) -> CodecError {
  CodecError::Message(message.into())
}

fn is_video(data: &[u8]) -> bool {
  data.starts_with(&MAGIC)
}

fn is_padding(data: &[u8]) -> bool {
  data.len() >= VIDEO_SIZE && data[..VIDEO_SIZE].iter().all(|&b| b == 0)
}

fn layout(data: &[u8]) -> Result<Vec<u8>, CodecError> {
  let mut layout = Vec::new();
  let mut offset = 0usize;

  while offset < data.len() {
    let rest = &data[offset..];
    let (kind, size) = if rest.len() >= VIDEO_SIZE && is_video(rest) {
      (VIDEO, VIDEO_SIZE)
    } else if is_padding(rest) {
      (PADDING, VIDEO_SIZE)
    } else if rest.len() >= AUDIO_SIZE {
      (AUDIO, AUDIO_SIZE)
    } else {
      return Err(error(format!(
        "Unrecognized or truncated STR/XA sector at byte {offset} ({} bytes remain)",
        rest.len()
      )));
    };

    layout.push(kind);
    offset += size;
  }

  if !layout.contains(&VIDEO) || !layout.contains(&AUDIO) {
    return Err(error(
      "Not a recognized interleaved STR/XA video/audio stream",
    ));
  }

  Ok(layout)
}

fn split(data: &[u8]) -> Result<Vec<DecodedArtifact>, CodecError> {
  let mut video = Vec::new();
  let mut audio = Vec::new();
  let mut rest = data;
  for kind in layout(data)? {
    let size = if kind == AUDIO {
      AUDIO_SIZE
    } else {
      VIDEO_SIZE
    };
    let (sector, tail) = rest.split_at(size);
    rest = tail;
    match kind {
      VIDEO => video.extend_from_slice(sector),
      AUDIO => audio.extend_from_slice(sector),
      _ => {}
    }
  }
  Ok(vec![
    DecodedArtifact {
      name: "video.str".into(),
      data: video,
    },
    DecodedArtifact {
      name: "audio.xa".into(),
      data: audio,
    },
  ])
}

fn join(mut pristine: Vec<u8>, artifacts: &[DecodedArtifact]) -> Result<Vec<u8>, CodecError> {
  if artifacts.len() != 2 {
    return Err(error(format!(
      "Expected exactly two STR/XA artifacts, got {}",
      artifacts.len()
    )));
  }

  let get = |name: &str| -> Result<&[u8], CodecError> {
    let mut matches = artifacts.iter().filter(|artifact| artifact.name == name);
    let artifact = matches
      .next()
      .ok_or_else(|| error(format!("Missing artifact: {name}")))?;
    if matches.next().is_some() {
      return Err(error(format!("Duplicate artifact: {name}")));
    }
    Ok(&artifact.data)
  };

  let layout = layout(&pristine)?;
  let video = get("video.str")?;
  let audio = get("audio.xa")?;

  let mut counts = [0usize; 3];
  for (index, &kind) in layout.iter().enumerate() {
    let count = counts
      .get_mut(kind as usize)
      .ok_or_else(|| error(format!("Invalid layout byte {kind} at sector {index}")))?;
    *count += 1;
  }

  for (name, actual, count, size) in [
    ("video.str", video.len(), counts[1], VIDEO_SIZE),
    ("audio.xa", audio.len(), counts[2], AUDIO_SIZE),
  ] {
    let expected = count
      .checked_mul(size)
      .ok_or_else(|| error("Sector count overflow"))?;
    if actual != expected {
      return Err(error(format!(
        "{name}: expected {expected} bytes from pristine, got {actual}"
      )));
    }
  }

  let mut video = video;
  let mut audio = audio;
  let mut target = pristine.as_mut_slice();
  for kind in layout {
    let size = if kind == AUDIO {
      AUDIO_SIZE
    } else {
      VIDEO_SIZE
    };
    let (sector, tail) = target.split_at_mut(size);
    target = tail;
    let stream = match kind {
      VIDEO => &mut video,
      AUDIO => &mut audio,
      _ => continue,
    };
    sector.copy_from_slice(&stream[..size]);
    *stream = &stream[size..];
  }
  Ok(pristine)
}

impl Codec for StrXa {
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
    if data.starts_with(&MAGIC) && layout(data).is_ok() {
      Ok(CodecHandlingConfidence::Certain)
    } else {
      Ok(CodecHandlingConfidence::No)
    }
  }

  fn decode_name(&self, _: Option<&str>) -> Result<String, CodecError> {
    Ok("str_xa".into())
  }

  fn decode(&self, data: &[u8], _: Option<&str>) -> Result<Vec<DecodedArtifact>, CodecError> {
    split(data)
  }

  fn encode(
    &self,
    pristine: Vec<u8>,
    artifacts: &[DecodedArtifact],
    _: Option<&str>,
  ) -> Result<Vec<u8>, CodecError> {
    join(pristine, artifacts)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn sample() -> Vec<u8> {
    let mut data = vec![0x33; VIDEO_SIZE];
    data[..4].copy_from_slice(&MAGIC);
    data.extend(vec![0x5a; AUDIO_SIZE]);
    data.extend(vec![0; VIDEO_SIZE]);
    data.extend(vec![0x44; VIDEO_SIZE]);
    let last = data.len() - VIDEO_SIZE;
    data[last..last + 4].copy_from_slice(&MAGIC);
    data
  }

  #[test]
  fn detects_sector_order() {
    assert_eq!(layout(&sample()).unwrap(), [1, 2, 0, 1]);
  }

  #[test]
  fn public_codec_uses_pristine_layout() {
    let source = sample();
    let artifacts = StrXa.decode(&source, None).unwrap();
    assert_eq!(
      artifacts
        .iter()
        .map(|artifact| artifact.name.as_str())
        .collect::<Vec<_>>(),
      [
        "video.str",
        "audio.xa"
      ]
    );
    assert_eq!(
      StrXa.encode(source.clone(), &artifacts, None).unwrap(),
      source
    );
  }

  #[test]
  fn refuses_modified_sector_counts() {
    let mut artifacts = split(&sample()).unwrap();
    artifacts[1].data.pop();
    assert!(join(sample(), &artifacts).is_err());
  }

  #[test]
  fn preserves_padding_when_replacing_audio() {
    let mut artifacts = split(&sample()).unwrap();
    artifacts[1].data.fill(0x71);
    let mut expected = sample();
    expected[VIDEO_SIZE..VIDEO_SIZE + AUDIO_SIZE].fill(0x71);
    assert_eq!(join(sample(), &artifacts).unwrap(), expected);
  }

  #[test]
  fn refuses_truncation() {
    let mut source = sample();
    source.pop();
    assert!(split(&source).is_err());
  }
}
