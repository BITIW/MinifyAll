# 0.2.0

- Verbose statistics distinguish uncompressed member content from ZIP stored bytes. Every eligible ZIP member is recompressed at level 9; an entry's original compressed bytes are retained if smaller. Child reports are rolled back when an ancestor candidate is discarded or writing fails. Solid 7z compression is reported at archive level rather than falsely attributed to individual files.
- Directory input handles immediate regular files; `-r` enables recursive descent. Traversal snapshots inputs, de-duplicates paths, skips symlinks and generated `.min.*` outputs.
- Added JSONL/NDJSON, JSONC/JSON5, CSV/TSV, structural TOML whitespace reduction, more XML and ZIP-based formats, BZip2/XZ/Zstandard/Brotli streams and TAR wrappers. JS/CSS/HTML are available via explicit `--minify-code`.
- Added `--formats`, expanded help and documentation, and regression tests for archive storage accounting, discarded parent candidates, new codecs, data preservation, recursion, duplicate paths and symlink cycles.

# 0.3.0

- Built-in opt-in Zopfli for ZIP/GZIP/PDF, with maximum iterations and early stopping controls (`-z`, `-zi`, `-ziwi`).
- Directory inputs recurse automatically; `-r` remains a compatibility flag.
- Added VSDX family and experimental `--pdf` lossless stream recompression; detected signatures/encryption/linearization are preserved.
- Added end-of-run total input/output sizes and savings, without double-counting archive members.
- Reduced default compression effort for batch throughput: Deflate 6, XZ 6, Zstd 3, Brotli 5, oxipng 2; stripped release executables.

# 0.3.1

- Restored compression effort: Deflate 9, XZ 9, Zstd 19, Brotli 11, oxipng 4.
- Removed --sync and all explicit per-file disk sync calls. Outputs are still written and atomically renamed.

# 0.3.2

- Embedded official oxipng 10.2.1 library (preset 4); removed external binary discovery, process launch and PNG temporary files.
- PNG now supports existing Zopfli controls; metadata and transparent pixel colors are preserved.
- Added decoded-pixel/metadata regression tests, nested ZIP coverage and invalid PNG/decompression-limit checks.

# 0.3.3

- Validate text before all text codecs; support UTF-8/16/32 BOM and explicit encoding_rs labels with exact round-trip checks. Preserve source encoding/BOM.
- Use panic=unwind on Windows and contain codec panics as per-input errors; continue directory processing.
- Cover Unicode code points 128/129 through U+10FFFF, Cyrillic/CJK/emoji names, invalid UTF-8/surrogates, CP1251 round trips and mixed valid/invalid directories.

# 0.3.4

- Added --png-level/-o 0..6 (default 4) with documented speed/compression tradeoffs.
- Added opt-in --check before output commit: reparse text in its final encoding, decode PNG/APNG, read PDF objects/Flate streams, verify archive integrity and recursively parse supported members.
- Failed checks preserve originals and do not stop the remaining directory inputs. Unknown formats are explicitly skipped.
- Added regression tests for invalid documents/CRC, check-gated writes, Unicode encodings, codecs, CLI levels and PNG pixels/metadata.

# 0.3.5

- Added ASAR repacking with updated offsets, sizes, SHA-256/block integrity and preservation of unpacked sidecars.
- Added draw.io compressed diagrams and editable SVG content processing, with recursive checking.
- Added opt-in --embedded-images for PNG/SVG data URI Base64/Base32 and bare encoded PNG strings, including URL-safe Base64, lower-case Base32 and escaped JSON slashes.
- Added portable Distrobox build-dist.sh: creates/reuses build, builds Linux/Windows x64 releases, uses isolated project Rust cache, tests and packages results.
- Added source/binary packaging helper, SHA256SUMS, BUILDINFO, distribution-script contract tests and a detailed 0.3.5 README.
