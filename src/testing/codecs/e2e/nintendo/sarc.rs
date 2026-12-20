//! SARC end-to-end properties on a third-party archive.

use crate::codecs::Codec;
use crate::codecs::nintendo::container::sarc::Sarc;
use crate::testing::codecs::e2e::{
  BitExactFixture, CodecE2E, DecodeGoldenFixture, EncodeGoldenFixture,
};

pub(crate) struct SarcE2E;

impl CodecE2E for SarcE2E {
  const CODEC: &'static dyn Codec = &Sarc;

  fn bit_exact_fixtures() -> impl Iterator<Item = BitExactFixture> {
    std::iter::once(BitExactFixture {
      name: "3DSkit SARC",
      input: super::SARC_INDEPENDENT.to_vec(),
      args: None,
    })
  }

  fn decode_golden_fixtures() -> impl Iterator<Item = DecodeGoldenFixture> {
    std::iter::once(DecodeGoldenFixture {
      name: "3DSkit SARC",
      input: super::SARC_INDEPENDENT.to_vec(),
      args: None,
      expected_artifacts: super::sarc_fixture_artifacts(),
    })
  }

  fn encode_golden_fixtures() -> impl Iterator<Item = EncodeGoldenFixture> {
    let artifacts = Sarc.decode(super::SARC_INDEPENDENT, None).unwrap();
    std::iter::once(EncodeGoldenFixture {
      name: "3DSkit SARC",
      artifacts,
      pristine: super::SARC_INDEPENDENT.to_vec(),
      args: None,
      expected_sha256: super::SARC_INDEPENDENT_SHA256,
    })
  }
}

codec_e2e_tests!(SarcE2E, bit_exact, decode_golden, encode_golden);
