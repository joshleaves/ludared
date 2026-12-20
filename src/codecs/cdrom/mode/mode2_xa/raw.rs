use super::CodecError;
use super::DecodedArtifact;
use super::FORM1_USER_SIZE;
use super::FORM2_USER_SIZE;
use super::LEAD_IN_FRAMES;
use super::Mode2XaCodecArgs;
use super::RAW_SECTOR_SIZE;
use super::SUBHEADER_SIZE;
use super::ecc_tables;
use super::encode_sector;
use super::is_form2;

pub(super) fn payload_size(subheader: &[u8]) -> usize {
  if is_form2(subheader) {
    FORM2_USER_SIZE
  } else {
    FORM1_USER_SIZE
  }
}

pub(super) fn encode_xa_raw(
  artifacts: &[DecodedArtifact],
  original_subheaders: &[u8],
  mode2_xa_args: &Mode2XaCodecArgs,
) -> Result<Vec<u8>, CodecError> {
  if artifacts.len() != 1 || artifacts[0].name != "data.bin" {
    return Err(CodecError::Message(
      "Expected only data.bin for raw XA".into(),
    ));
  }
  let data = &artifacts[0].data;
  let subheaders = original_subheaders.as_chunks::<SUBHEADER_SIZE>().0;
  let expected: usize = subheaders.iter().map(|sub| payload_size(sub)).sum();
  if data.len() != expected {
    return Err(CodecError::Message(format!(
      "Cannot resize raw XA data.bin: expected {expected} bytes, got {}",
      data.len()
    )));
  }
  let (forward, backward) = ecc_tables();
  let mut output = Vec::with_capacity(subheaders.len() * RAW_SECTOR_SIZE);
  let mut offset = 0;
  for (index, subheader) in subheaders.iter().enumerate() {
    let sector_index =
      u32::try_from(index).map_err(|_| CodecError::Message("Too many sectors".into()))?;

    let frame = mode2_xa_args
      .start_lba
      .checked_add(sector_index)
      .and_then(|lba| lba.checked_add(LEAD_IN_FRAMES))
      .ok_or_else(|| CodecError::Message("Sector address overflow".into()))?;

    let end = offset + payload_size(subheader);
    let sector = encode_sector(frame, subheader, &data[offset..end], &forward, &backward)
      .map_err(CodecError::Message)?;
    offset = end;
    output.extend_from_slice(&sector);
  }

  Ok(output)
}

#[cfg(test)]
#[expect(
  clippy::cast_possible_truncation,
  reason = "Synthetic sector bytes intentionally wrap to exercise XA encoding."
)]
mod tests {
  use super::*;
  use crate::codecs::Codec;
  use crate::codecs::CodecHandlingConfidence;
  use crate::codecs::cdrom::mode::mode2_xa::Mode2Xa;

  fn pristine(subheaders: &[u8]) -> Vec<u8> {
    let (forward, backward) = ecc_tables();
    subheaders
      .as_chunks::<4>()
      .0
      .iter()
      .enumerate()
      .flat_map(|(index, sub)| {
        let payload = vec![
          0;
          if is_form2(sub) {
            FORM2_USER_SIZE
          } else {
            FORM1_USER_SIZE
          }
        ];
        encode_sector(
          LEAD_IN_FRAMES + u32::try_from(index).unwrap(),
          sub,
          &payload,
          &forward,
          &backward,
        )
        .unwrap()
      })
      .collect()
  }

  #[test]
  fn roundtrip_mixed_forms() {
    let codec = Mode2Xa;

    // Form 1, Form 2, Form 1.
    let subheaders = vec![
      1,
      0,
      0x08,
      0,
      1,
      1,
      0x24,
      0,
      2,
      0,
      0x88,
      0,
    ];

    let mut data = vec![0u8; FORM1_USER_SIZE * 2 + FORM2_USER_SIZE];

    for (index, byte) in data.iter_mut().enumerate() {
      *byte = (index as u8).wrapping_mul(37).wrapping_add(13);
    }

    let artifacts = vec![DecodedArtifact {
      name: "data.bin".into(),
      data: data.clone(),
    }];
    let encoded = codec
      .encode(pristine(&subheaders), &artifacts, None)
      .unwrap();

    assert_eq!(encoded.len(), RAW_SECTOR_SIZE * 3);
    assert_eq!(
      codec.can_handle(&encoded).unwrap(),
      CodecHandlingConfidence::Certain
    );

    let decoded = codec.decode(&encoded, None).unwrap();

    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].data, data);

    assert_eq!(
      codec.encode(encoded.clone(), &decoded, None).unwrap(),
      encoded
    );
  }

  #[test]
  fn rejects_raw_resize() {
    let source = pristine(&[
      1,
      0,
      0x08,
      0,
      1,
      2,
      0x24,
      0,
    ]);
    let mut artifacts = Mode2Xa.decode(&source, None).unwrap();
    let size = artifacts[0].data.len();
    for length in [
      0,
      FORM1_USER_SIZE,
      size - 1,
      size + 1,
      size + FORM1_USER_SIZE,
    ] {
      artifacts[0].data.resize(length, 0);
      assert!(Mode2Xa.encode(source.clone(), &artifacts, None).is_err());
    }
  }

  #[test]
  fn rejects_wrong_raw_artifacts() {
    let source = pristine(&[1, 0, 8, 0]);
    let mut artifacts = Mode2Xa.decode(&source, None).unwrap();
    assert!(Mode2Xa.encode(source.clone(), &[], None).is_err());
    artifacts[0].name = "wrong.bin".into();
    assert!(Mode2Xa.encode(source.clone(), &artifacts, None).is_err());
    artifacts.extend(Mode2Xa.decode(&source, None).unwrap());
    artifacts.reverse();
    assert!(Mode2Xa.encode(source, &artifacts, None).is_err());
  }
}
