//! End-to-end checks for generic ISO9660 CD-ROM Mode 2 XA sectors.
//!
//! The checked-in BIN is a synthetic data filesystem authored with cdrtools
//! and encoded with GNU VCDImager's low-level Mode 2 XA sector routine. The
//! fixture README records the physical layout and independently built goldens.

use crate::codecs::Codec;
use crate::codecs::DecodedArtifact;
use crate::codecs::cdrom::mode::mode2_xa::Mode2Xa;
use crate::testing::codecs::e2e::BitExactFixture;
use crate::testing::codecs::e2e::CodecE2E;
use crate::testing::codecs::e2e::DecodeGoldenFixture;
use crate::testing::codecs::e2e::EncodeGoldenFixture;
use crate::testing::codecs::e2e::ExpectedArtifact;

const SOURCE: &[u8] = include_bytes!(concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/src/testing/fixtures/cdrom/mode2_xa_golden.bin"
));
const COOKED_SOURCE: &[u8] = include_bytes!(concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/src/testing/fixtures/cdrom/mode2_xa_cooked.iso"
));

const RAW_ARGS: &str = r#"{"filesystem":"raw"}"#;
const ISO9660_ARGS: &str = r#"{"filesystem":"iso9660"}"#;
const REBUILT_SHA256: &str = "4d8baeb16c66cfb4df7994afe5047a546351a3877ac7b428352ca9b0fb9b4646";

const RAW_ARTIFACTS: [(&str, usize, &str); 1] = [(
  "data.bin",
  61_716,
  "dd7a0d9a7ddbf8bf28f50d94a32f6873eeeae6b5f93b0bcedc571bf3210e2c7d",
)];

const ISO9660_ARTIFACTS: [(&str, usize, &str); 3] = [
  (
    "PLAIN.TXT",
    3000,
    "d27ce922a6279c04fa85c64fae72e67d8339d15eaaa81e4b733f6ce674e38bc2",
  ),
  (
    "XA/FORM1.BIN",
    4096,
    "6c0294b06b53f1e89f9978a127bf9ee4182239125570f700aa47f39d79a6d278",
  ),
  (
    "XA/FORM2.BIN",
    2324,
    "0a60471b6924903e2a8f0e33d9dc156997b56579c2fb4f1f287abd7dc23fd467",
  ),
];

#[expect(
  clippy::cast_possible_truncation,
  reason = "Intentional byte wrapping in test fixture"
)]
fn plain_data() -> Vec<u8> {
  (0usize..3000).map(|index| (index * 11 + 5) as u8).collect()
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "Intentional byte wrapping in test fixture"
)]
fn form2_extra() -> Vec<u8> {
  (0usize..276).map(|index| (index * 19 + 11) as u8).collect()
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "Intentional byte wrapping in test fixture"
)]
fn form2_file() -> Vec<u8> {
  let mut data: Vec<u8> = (0usize..2048).map(|index| (index * 17 + 9) as u8).collect();
  data.extend(form2_extra());
  data
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "Intentional byte wrapping in test fixture"
)]
fn form1_file() -> Vec<u8> {
  (0usize..4096).map(|index| (index * 13 + 7) as u8).collect()
}

fn raw_artifacts() -> Vec<DecodedArtifact> {
  let mut data = COOKED_SOURCE.to_vec();
  data.extend(form2_extra());
  vec![DecodedArtifact {
    name: "data.bin".into(),
    data,
  }]
}

fn iso9660_artifacts() -> Vec<DecodedArtifact> {
  vec![
    DecodedArtifact {
      name: "PLAIN.TXT".to_owned(),
      data: plain_data(),
    },
    DecodedArtifact {
      name: "XA/FORM1.BIN".to_owned(),
      data: form1_file(),
    },
    DecodedArtifact {
      name: "XA/FORM2.BIN".to_owned(),
      data: form2_file(),
    },
  ]
}

fn expected_artifacts(values: &[(&'static str, usize, &'static str)]) -> Vec<ExpectedArtifact> {
  values
    .iter()
    .map(|(name, size, sha256)| ExpectedArtifact {
      name,
      size: *size,
      sha256,
    })
    .collect()
}

pub(crate) struct Mode2XaE2E;

impl CodecE2E for Mode2XaE2E {
  const CODEC: &'static dyn Codec = &Mode2Xa;

  fn bit_exact_fixtures() -> impl Iterator<Item = BitExactFixture> {
    [
      RAW_ARGS,
      ISO9660_ARGS,
    ]
    .map(|args| BitExactFixture {
      name: "mode2_xa_golden.bin",
      input: SOURCE.to_vec(),
      args: Some(args),
    })
    .into_iter()
  }

  fn decode_golden_fixtures() -> impl Iterator<Item = DecodeGoldenFixture> {
    [
      DecodeGoldenFixture {
        name: "mode2_xa_golden.bin (raw)",
        input: SOURCE.to_vec(),
        args: Some(RAW_ARGS),
        expected_artifacts: expected_artifacts(&RAW_ARTIFACTS),
      },
      DecodeGoldenFixture {
        name: "mode2_xa_golden.bin (iso9660)",
        input: SOURCE.to_vec(),
        args: Some(ISO9660_ARGS),
        expected_artifacts: expected_artifacts(&ISO9660_ARTIFACTS),
      },
    ]
    .into_iter()
  }

  fn encode_golden_fixtures() -> impl Iterator<Item = EncodeGoldenFixture> {
    [
      EncodeGoldenFixture {
        name: "explicit raw data and XA sectors",
        artifacts: raw_artifacts(),
        pristine: SOURCE.to_vec(),
        args: Some(RAW_ARGS),
        expected_sha256: REBUILT_SHA256,
      },
      EncodeGoldenFixture {
        name: "explicit ISO9660 files and XA metadata",
        artifacts: iso9660_artifacts(),
        pristine: SOURCE.to_vec(),
        args: Some(ISO9660_ARGS),
        expected_sha256: REBUILT_SHA256,
      },
    ]
    .into_iter()
  }
}

codec_e2e_tests!(Mode2XaE2E, bit_exact, decode_golden, encode_golden);
