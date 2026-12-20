//! DARC end-to-end properties on a third-party archive.

use crate::codecs::Codec;
use crate::codecs::nintendo::container::darc::Darc;
use crate::testing::codecs::e2e::{
  BitExactFixture, CodecE2E, DecodeGoldenFixture, EncodeGoldenFixture,
};

pub(crate) struct DarcE2E;

impl CodecE2E for DarcE2E {
  const CODEC: &'static dyn Codec = &Darc;

  fn bit_exact_fixtures() -> impl Iterator<Item = BitExactFixture> {
    std::iter::once(BitExactFixture {
      name: "dnasdw darctool DARC",
      input: super::DARC_INDEPENDENT.to_vec(),
      args: None,
    })
  }

  fn decode_golden_fixtures() -> impl Iterator<Item = DecodeGoldenFixture> {
    std::iter::once(DecodeGoldenFixture {
      name: "dnasdw darctool DARC",
      input: super::DARC_INDEPENDENT.to_vec(),
      args: None,
      expected_artifacts: super::darc_fixture_artifacts(),
    })
  }

  fn encode_golden_fixtures() -> impl Iterator<Item = EncodeGoldenFixture> {
    let artifacts = Darc.decode(super::DARC_INDEPENDENT, None).unwrap();
    std::iter::once(EncodeGoldenFixture {
      name: "dnasdw darctool DARC",
      artifacts,
      pristine: super::DARC_INDEPENDENT.to_vec(),
      args: None,
      expected_sha256: super::DARC_INDEPENDENT_SHA256,
    })
  }
}

codec_e2e_tests!(DarcE2E, bit_exact, decode_golden, encode_golden);
