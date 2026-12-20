//! End-to-end tests for the Nintendo 3DS CCI codec.

use crate::codecs::Codec;
use crate::codecs::DecodedArtifact;
use crate::codecs::nintendo::n3ds::container::cci::N3dsCci;
use crate::codecs::nintendo::n3ds::container::cci::metadata::partition_name;
use crate::testing::codecs::e2e::BitExactFixture;
use crate::testing::codecs::e2e::CodecE2E;
use crate::testing::codecs::e2e::DecodeGoldenFixture;
use crate::testing::codecs::e2e::EncodeGoldenFixture;
use crate::testing::codecs::e2e::ExpectedArtifact;

const SOURCE: &[u8] = include_bytes!(concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/src/testing/fixtures/n3ds/nintendo_3ds_cci.3ds"
));

const REBUILT_SHA256: &str = "543a0b2fba6949d5941261a289742113de86bee83d9a7c13c9816a4ea28d3d5d";

const MODIFIED_REBUILT_SHA256: &str =
  "00c022a35eca1400bc02837e14f11f2a8ac141b8a0d47791791104f209c07dc5";

const ARTIFACTS: [(&str, usize, &str); 2] = [
  (
    "partition0.ncch",
    0x2000,
    "c288c7beda83fa7b1b200304a8e4c1d24720255542653dc1f044d18f8858b888",
  ),
  (
    "partition1.ncch",
    0x4000,
    "d787991206e11e6fce6d9d3b8d72ce33f729ff6a4933e432ef90674e1414b0d0",
  ),
];

fn decode() -> Vec<DecodedArtifact> {
  N3dsCci
    .decode(SOURCE, None)
    .expect("the committed CCI fixture should decode")
}

fn grown_artifacts() -> Vec<DecodedArtifact> {
  let mut artifacts = decode();

  let partition = artifacts
    .iter_mut()
    .find(|artifact| artifact.name == partition_name(0))
    .expect("partition 0 should exist");

  partition.data.extend(std::iter::repeat_n(0xA5, 0x800));

  artifacts
}

pub(crate) struct N3dsCciE2E;

impl CodecE2E for N3dsCciE2E {
  const CODEC: &'static dyn Codec = &N3dsCci;

  fn bit_exact_fixtures() -> impl Iterator<Item = BitExactFixture> {
    std::iter::once(BitExactFixture {
      name: "nintendo_3ds_cci.3ds",
      input: SOURCE.to_vec(),
      args: None,
    })
  }

  fn decode_golden_fixtures() -> impl Iterator<Item = DecodeGoldenFixture> {
    std::iter::once(DecodeGoldenFixture {
      name: "nintendo_3ds_cci.3ds",
      input: SOURCE.to_vec(),
      args: None,
      expected_artifacts: ARTIFACTS
        .iter()
        .map(|(name, size, sha256)| ExpectedArtifact {
          name,
          size: *size,
          sha256,
        })
        .collect(),
    })
  }

  fn encode_golden_fixtures() -> impl Iterator<Item = EncodeGoldenFixture> {
    [
      EncodeGoldenFixture {
        name: "canonical",
        artifacts: decode(),
        pristine: SOURCE.to_vec(),
        args: None,
        expected_sha256: REBUILT_SHA256,
      },
      EncodeGoldenFixture {
        name: "grown partition 0",
        artifacts: grown_artifacts(),
        pristine: SOURCE.to_vec(),
        args: None,
        expected_sha256: MODIFIED_REBUILT_SHA256,
      },
    ]
    .into_iter()
  }
}

codec_e2e_tests!(N3dsCciE2E, bit_exact, decode_golden, encode_golden);
