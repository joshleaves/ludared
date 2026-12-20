# Test fixtures

## `nintendo_3ds_cci.3ds`

Hand-crafted Nintendo 3DS CCI (NCSD) test image: a 0x200 header, a card info region, two NCCH-looking partitions, and a trailing padding region, 49152 bytes in all.

```
0x0000 .. 0x0200   NCSD header
0x0200 .. 0x4000   card info region
0x4000 .. 0x6000   partition 0   (0x2000 bytes, 16 media units)
0x6000 .. 0xA000   partition 1   (0x4000 bytes, 32 media units)
0xA000 .. 0xC000   trailer       (0x2000 bytes of trailing padding)

image_size = 0xC000 bytes (0x60 media units)
media_id   = 0x0004000012345678
```

Every byte is synthetic: it comes from the deterministic rules in `nintendo_3ds_cci.py`, run once to produce the image. The file holds no game data, no Nintendo key and nothing else copyrighted. The image and the script are dedicated to the public domain under CC0 1.0.

- **File SHA-256:** `543a0b2fba6949d5941261a289742113de86bee83d9a7c13c9816a4ea28d3d5d`
- **Rebuilt SHA-256:** `543a0b2fba6949d5941261a289742113de86bee83d9a7c13c9816a4ea28d3d5d` (byte-for-byte identical: decoding and rebuilding the fixture is an identity)

### Independent validation

Performed when the fixture was created and repeated after the `image_size` policy change below, with [pyctr](https://github.com/ihaveamac/pyctr) 0.7.6 (`CCIReader`, `load_contents=False`). pyctr and [ctrtool](https://github.com/3DSGuy/Project_CTR) are independent implementations of the format and are **not** build or test dependencies: `nintendo_3ds_cci.py` needs only the standard library, and the Rust tests read the committed bytes directly and never shell out.

Neither the fixtures nor the expected hashes were produced by running the code under test: the fixtures come from `nintendo_3ds_cci.py`, and every SHA-256 below was pinned only after an independent tool agreed with it.

Both the fixture and the image the actual codec rebuilt from it were parsed by `pyctr.type.cci.CCIReader`. It reported the same header and partition layout for each:

```
media_id   = 0004000012345678
image_size = 0xc000
section -3 (Header):      offset=0x0    size=0x200
section -2 (CardInfo):    offset=0x200  size=0x1000
section -1 (DevInfo):     offset=0x1200 size=0x300
section +0 (Application): offset=0x4000 size=0x2000
section +1 (Manual):      offset=0x6000 size=0x4000
```

pyctr accepted both files as valid CCIs, and the rebuilt image was byte-identical to the fixture (`cmp` clean). The `decode_golden` fixture pins the two decoded partitions (name, size, SHA-256):

```
partition0.ncch   8192 bytes   c288c7beda83fa7b1b200304a8e4c1d24720255542653dc1f044d18f8858b888
partition1.ncch   16384 bytes  d787991206e11e6fce6d9d3b8d72ce33f729ff6a4933e432ef90674e1414b0d0
```

### Modified rebuild

A second golden case grows partition 0 by 4 media units (0x800 bytes, filled with `0xA5`). The encoder moves partition 1 and the trailer, updates the partition table, and raises `image_size` from 0xC000 to 0xC800 automatically:

```
0x0000 .. 0x4000   header + card info   (unchanged)
0x4000 .. 0x6800   partition 0          (0x2800 bytes, 20 media units; 0x800 appended)
0x6800 .. 0xA800   partition 1          (0x4000 bytes, 32 media units; unchanged data)
0xA800 .. 0xC800   trailer              (0x2000 bytes; preserved verbatim)

image_size = 0xC800 bytes (0x64 media units)
```

The trailing region comes from the pristine and is preserved verbatim. The result is exactly the new declared size.

- **Modified rebuilt SHA-256:** `00c022a35eca1400bc02837e14f11f2a8ac141b8a0d47791791104f209c07dc5`
- **Modified rebuilt length:** `0xC800` bytes

The E2E test pins this grown rebuild's SHA-256; unit tests check the updated partition offsets and header size.

The same rebuilt bytes were independently validated with pyctr 0.7.6 when this golden case was created. The current E2E test produces that SHA-256 from the pristine and the grown `partition0.ncch`, without a metadata edit. pyctr reported the recalculated sections:

```
media_id   = 0004000012345678
image_size = 0xc800
file size  = 0xc800
section -3 (Header):      offset=0x0    size=0x200
section -2 (CardInfo):    offset=0x200  size=0x1000
section -1 (DevInfo):     offset=0x1200 size=0x300
section +0 (Application): offset=0x4000 size=0x2800   sha256=ed393cc21a0d9ea5019d564e30a518605c251fbe4cd87d27dd32070f82d52aa9
section +1 (Manual):      offset=0x6800 size=0x4000   sha256=d787991206e11e6fce6d9d3b8d72ce33f729ff6a4933e432ef90674e1414b0d0
```

The card info region (`0x200..0x4000`) and relocated trailer (`0xA800..0xC800`) were confirmed byte-identical to the corresponding pristine bytes.

[ctrtool](https://github.com/3DSGuy/Project_CTR) 1.3.0 was used as a second, independent implementation for both images. ctrtool's CCI processing aborts on *any* real CCI whose partitions declare a filesystem (its virtual-filesystem snapshot only accepts `fs type = None`), so it was built from source with that construction made non-fatal; everything else is stock. It reports, for the canonical fixture and the modified rebuild respectively:

```
RomSize:                0x00000060 blocks (Used: 0xA000)
 Partition 0   Area: 0x00004000-0x00006000   FsType: 01   CryptoType: 00
 Partition 1   Area: 0x00006000-0x0000A000   FsType: 01   CryptoType: 00

RomSize:                0x00000064 blocks (Used: 0xA800)
 Partition 0   Area: 0x00004000-0x00006800   FsType: 01   CryptoType: 00
 Partition 1   Area: 0x00006800-0x0000A800   FsType: 01   CryptoType: 00
```

It accepted both — neither "content geometry exceeded media size" (used > declared) nor "Input stream too small" (file < used) was raised — and its declared sizes, used sizes and partition areas match the tables above, in its own media units.

### `image_size`

The field at `0x104` declares the NCSD image size in media units. Decode rejects an input longer than that size; a trimmed input may be shorter. Encode keeps the original declaration while it fits and raises it when resized partitions or the preserved trailer require more space, up to the field's `u32` limit.

### Round-trip guarantees

The golden coverage fixes what the encoder promises:

- **Deterministic encoding.** For a given set of artifacts the encoder always produces the same bytes; the modified case above is what pins the recalculated-layout path.
- **Byte-identical round-trips for the supported canonical layouts.** The unmodified fixture decodes and rebuilds to identical bytes, and the modified fixture rebuilds to a fixed, independently validated image.
- **No universal bit-exact guarantee.** Other supported layouts and trailing regions are not pinned by these fixtures. A rebuild recalculates the partition table and preserves card info and the trailer from the pristine.

### Where the golden tests live

The three end-to-end properties are declared in `src/testing/codecs/e2e/n3ds/cci.rs` — the codec's implementation of the `CodecE2E` trait, wired up by the `codec_e2e_tests!` macro. The generic fixture types, assertions and macro live in `src/testing/codecs/e2e/mod.rs`, and the reference values (hashes, sizes, header fields, partition tables) in `src/testing/fixtures/cci.rs`.

## `nintendo_3ds_bcfnt.bcfnt`

Synthetic Nintendo 3DS BCFNT v3 font: one `FINF` section, one `TGLP` section with a single 8x8 RGBA8 sheet, one `CWDH` section and one scan `CMAP` section, 399 bytes in all.

```
0x0000 .. 0x0014   CFNT header
0x0014 .. 0x0034   FINF
0x0034 .. 0x0054   TGLP header
0x0054 .. 0x0154   texture sheet 0 (8x8 RGBA8, 256 bytes)
0x0154 .. 0x016D   CWDH (3 entries)
0x016D .. 0x018F   CMAP (scan, 3 entries)
```

The sheets follow the TGLP header immediately: `0x54` is the earliest offset the section allows, so the canonical layout carries no padding at all.

Every byte comes from the deterministic rules in `nintendo_3ds_bcfnt.py`, run once to produce the file. The image holds no game data and nothing copyrighted. The image and the script are dedicated to the public domain under CC0 1.0.

- **File SHA-256:** `f1c2ea0e6954c0b453a2b2c8785017e4cc2d62d08d2953d96f49acafbefffad8`
- **Rebuilt SHA-256:** `f1c2ea0e6954c0b453a2b2c8785017e4cc2d62d08d2953d96f49acafbefffad8` (decoding and rebuilding the fixture is an identity)

The decoded artifact is the texture sheet; FINF, CWDH and CMAP come from the pristine:

```
texture0.png        118 bytes   b0cd9e4924c3c5a0c580514db60919160b624ee8fd63cd1abc4f897ac58df689
```

### Independent validation

`bcfnt.py` from 3dstool was used as the reference oracle, with [pypng](https://github.com/drj11/pypng) installed only in a temporary directory. It is **not** a build or test dependency; the Rust tests read the committed bytes directly and never shell out.

`python3 bcfnt.py -x -f font.bcfnt` accepted every BCFNT fixture and produced manifests whose `fontInfo`, `textureInfo`, `glyphWidths` and `glyphMap` agree with the parsed font structure. Its extracted `sheet0.png` has the same dimensions and identical RGBA pixels as the Rust `texture0.png`; the PNG files themselves differ only in encoder compression and filtering.

The fixture generator writes the canonical layout itself rather than using `bcfnt.py -c`. The reference's create path has known defects that make it unsuitable as a fixture producer: it writes `end - 1` into the CWDH header, writes a count before direct/table CMAP data that its own parser does not read, and its big-endian BOM write is inverted. The Rust encoder follows the format described by 3dbrew and the reference *parser*: CWDH ends at `end`, direct CMAP payloads are just `indexOffset`, table payloads are just the `IndexTable`, and the BOM bytes are `FF FE` for little-endian and `FE FF` for big-endian.

Only texture sheets are editable artifacts in the current codec. Widths and mappings are read from the pristine and are not independently editable through the CLI.

## `nintendo_3ds_bcfnt_padded.bcfnt`

The padded-layout companion reproduces the sheet placement seen in retail fonts: the TGLP header ends at `0x54`, but the sheets begin at `0x80`, leaving 44 zero bytes inside the section. `nintendo_3ds_bcfnt.py --data-offset 0x80` writes it; every sheet byte and every other section equals the canonical fixture.

```
0x0000 .. 0x0014   CFNT header
0x0014 .. 0x0034   FINF
0x0034 .. 0x0054   TGLP header
0x0054 .. 0x0080   zero gap (not an artifact)
0x0080 .. 0x0180   texture sheet 0 (8x8 RGBA8, 256 bytes)
0x0180 .. 0x0199   CWDH (3 entries)
0x0199 .. 0x01BB   CMAP (scan, 3 entries)
```

- **File SHA-256:** `f2356d96d0c502beadf040f58791745d7f709096e1c3eed0a96b99723b5a27ab`
- **Size:** 443 bytes
- **Unchanged rebuild:** byte-identical to this padded fixture

The gap is not an artifact. Rebuild reads it from the pristine, including non-zero bytes, and keeps the original section placement. E2E tests cover a non-zero gap and a trailing byte sequence.

## `nintendo_3ds_bcfnt_etc1.bcfnt`

The ETC1 companion uses the same FINF/CWDH/CMAP layout and a single 8x8 ETC1 sheet (32 bytes). It exists to exercise PNG decode, lossy recompression and the normal CLI workflow for a compressed format.

- **File SHA-256:** `5c5cd56fa0a899dd8825ccda50ded6281b4f529205657ccb795b0e67e1a6badd`
- **Size:** 175 bytes
- **Rebuilt SHA-256:** `5c5cd56fa0a899dd8825ccda50ded6281b4f529205657ccb795b0e67e1a6badd` for this simple synthetic sheet

The decoded artifact is:

```
texture0.png        118 bytes   d851e4bea23058376cd552a42c83b6e7a2833e235ebceeeaf2cd93fac9a43cc2
```

### Round-trip guarantees

- **Bit-exact for uncompressed formats.** The canonical RGBA8 fixture and other linear formats reproduce their native bytes when no artifact changes; this is verified by `is_bit_exact`.
- **Deterministic.** Decoding and encoding the same artifacts always produces the same bytes, including the PNG artifacts and their recorded SHA-256s. The ETC1 encoder evaluates a fixed candidate order and has no randomness.
- **ETC1/ETC1A4 are lossy.** Recompression is not guaranteed to reproduce the original blocks. The synthetic ETC1 fixture happens to re-encode byte-for-byte because its blocks are simple, but the codec does not claim that in general.
- **Pristine layout.** Rebuild reads the section order, TGLP gap and trailing bytes from the original font. These bytes are not editable artifacts.
- **Preserved unknown data.** CWDH padding, CMAP padding, CMAP's unknown field, FINF's reserved byte, and the header magic/version/byte order are carried through.
- **Texture edits.** Each sheet has exactly one artifact. Every format except HILO8 uses an editable PNG, including ETC1 and ETC1A4. HILO8 stays native `.bin`.

### Where the golden tests live

The three end-to-end properties are declared in `src/testing/codecs/e2e/n3ds/bcfnt.rs` and wired up by the `codec_e2e_tests!` macro. The codec's unit tests live in `src/codecs/nintendo/font/bcfnt/tests.rs`.
