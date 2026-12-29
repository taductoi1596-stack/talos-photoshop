cargo run --release -p photocraft# Local Generative Remove

## Status: working on Windows x64 (verified by hand); partial overall

Generative Remove is an opt-in mode of `paint.remove` (`"method": "generative"`; the options-bar
checkbox **Generative Remove (local)** in the Remove tool). The classical solver stays the default
and is unchanged. The generative path fills the hole with LaMa running locally through ONNX
Runtime (`crates/engine/src/lama.rs`, native only; WebAssembly stays classical-only).

What was verified, and what was not:

- **Verified by hand (Windows x64, 2026-10):** the real 208 MB model and the real pinned ONNX
  Runtime 1.31.0 zip, extracted by the product's extractor and hash-checked, ran end to end: a 16 px
  green hole in a red image came back red (centre pixel 0.813, 0.201, 0.201). This is the ignored
  test `lama::e2e` (`PHOTOCRAFT_E2E_DIR=<dir with the model and archive> cargo test -p
  photocraft-engine --lib lama::e2e -- --ignored`); it is not run in CI because it needs the large
  files.
- **Not verified:** the Linux x64 and macOS arm64 extraction and library loading (no machine; the
  archive hashes were checked by download, and the code paths are covered only by synthetic-archive
  tests), a download through the real UI against the real hosts, and a run with a document in a
  GUI session. Hence TOOL-213-19 stays `partial` and the scorecard is unchanged.
- **Unsupported:** macOS x64 and every other OS/arch (explicit error). WebAssembly.

## What it does

1. The hole is the stroke, limited by the selection, exactly as the classical Remove computes it;
   Sample All Layers, Create a new layer and the single undo step behave the same.
2. A 512 x 512 window is cut from the sampling region, centred on the hole with 1.5x context. It
   is 1:1 when the hole fits, and box-filtered down otherwise. A hole needing more than 8x
   shrinking is refused ("too large for the model's 512 px input").
3. LaMa returns RGB in 0..255; it is divided by 255, checked (shape, finite) and resampled back
   bilinearly. **Only hole pixels are written**; the rest of the image is bit-identical.
4. Supported pixel modes: RGB and Grayscale at any bit depth (alpha allowed). CMYK, Lab and other
   modes return an actionable error. Translucent pixels around the hole are refused (flatten or
   use Sample All Layers); hole pixels become opaque.
5. Because a model run is heavy, there is no live preview; it runs as the normal cancellable
   background job when the stroke is committed. A run already inside ONNX Runtime cannot be
   interrupted: cancel is honoured before it starts and right after it ends.

Every failure (model or runtime missing, hash mismatch, bad graph, unsupported mode, output with a
wrong shape or NaN) is an error before anything is applied: the document and history are untouched.

## Downloads (always explicit, never automatic)

**Set up…** next to the checkbox opens a window with one row per component. **Download…** shows a
confirmation with the host, the exact URL, the size, the SHA-256 and the licence, and says that no
image data is sent. Only then does a worker thread download, with a progress bar and a Cancel
button. Files are written to a `.part` file, accepted only if HTTPS (the connection refuses plain
HTTP), exactly the pinned size and the pinned SHA-256, then renamed; anything else is deleted.
Nothing about the image is part of any request.

The data directory is `PHOTOCRAFT_AI_DIR`, else `%LOCALAPPDATA%\PhotoCraft\ai` (Windows),
`~/Library/Application Support/PhotoCraft/ai` (macOS) or `$XDG_DATA_HOME/photocraft/ai`
(`~/.local/share/photocraft/ai`). `PHOTOCRAFT_LAMA_MODEL` points at an existing model file instead.
The model's size is checked on every use, and its SHA-256 and the runtime library's recorded
SHA-256 are re-verified before each run (the model hash is cached per path, size and mtime).

The runtime archive is extracted safely: only the one exact expected entry is read, it is written
to a fixed file name under the data directory (no path from the archive is ever used), it is capped
at 256 MiB and its declared size must match, and its SHA-256 is recorded in a sidecar file. The
runtime is loaded with `ort`'s `load-dynamic` feature from that file only.

## Repair and reinstall

- Opening Set up verifies every installed part in the background (the full SHA-256 of the model; the
  archive-pinned library and its sidecar for the runtime), so a same-size but altered file is
  reported as damaged instead of looking "installed". Nothing is downloaded by this check.
- Every installed part has an explicit **Reinstall?** button (same confirmation card as a first
  download: source, address, size, SHA-256, licence). A damaged part is also reported with a
  message that points to it.
- A (re)download goes to a `.part` file, is verified, then replaces the old file; on Windows
  `rename` replaces an existing destination. If the replace fails (for example the library is
  loaded by this session) the old file is kept, the `.part` file is removed and the error says so.
  The runtime sidecar is written to a `.part` file and renamed after the library, so a failure never
  leaves a mismatched pair.
- Limit: a loaded `onnxruntime.dll` cannot be replaced until PhotoCraft restarts; the message says so.

## Localization

All `tl!` literals of the setup window and the Remove options are translated in every
`complete_menus` catalog. Known untranslated literals elsewhere (`vp_ui.rs`, `select_mask_view.rs`,
`vector_ui.rs`) are unrelated to this feature and keep `i18n::tests::every_tl_literal_is_translated` failing.

## Pins

Model: `Carve/LaMa-ONNX` at revision `c3c0c9e468934d62e79c329e35d82dd09ff8c444`, file
`lama_fp32.onnx`, Apache-2.0 per the model card (<https://huggingface.co/Carve/LaMa-ONNX>):

- URL: <https://huggingface.co/Carve/LaMa-ONNX/resolve/c3c0c9e468934d62e79c329e35d82dd09ff8c444/lama_fp32.onnx>
- 208,044,816 bytes, SHA-256 `1faef5301d78db7dda502fe59966957ec4b79dd64e16f03ed96913c7a4eb68d6`
- Graph (opset 17): input `image` float32 `[batch,3,512,512]` (RGB 0..1), input `mask` float32
  `[batch,1,512,512]` (1 = hole), output `output` float32 `[batch,3,512,512]` (0..255). Stock ONNX
  Runtime 1.31.0 runs every op. The contract is re-checked each time the model is loaded.

ONNX Runtime 1.31.0 (MIT), from
`https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/`; the hashes are the GitHub
release API digests, each re-checked against a download:

| Platform | Asset | Bytes | SHA-256 |
|---|---|---|---|
| Windows x64 | `onnxruntime-win-x64-1.31.0.zip` | 82,887,349 | `3958d8a44984160692c1b4ffd0de3cb48f8c39f9d34bb31e433db06e30b82195` |
| Linux x64 | `onnxruntime-linux-x64-1.31.0.tgz` | 11,408,003 | `cc5c72baf5ae5c8238a6841f0897227be2d02826b9cf98eaf02fdefaeeb03a57` |
| macOS arm64 | `onnxruntime-osx-arm64-1.31.0.tgz` | 36,549,009 | `1031b36dd3bdaa8d976a6130d9cf2a05e9be320b93ae804f8427b91dc3432afc` |

Limits of that pinning: the GitHub release is not marked immutable and the API digest is the only
upstream hash (a maintainer accepted this). `ort` is pinned to the release candidate `=2.0.0-rc.14`
(maintainer approved). Nothing is bundled; see [`ATTRIBUTION.md`](../ATTRIBUTION.md).

## Tests

Offline and small (nothing downloads the model or the runtime): pins, readiness messages, download
verification against a local HTTP server (success, wrong hash, wrong size, wrong length header,
plain HTTP refused, cancel, no leftover files), zip and tgz extraction (exact entry only,
traversal-named decoys ignored, missing or oversized entry rejected, tamper detection), crop
planning, input/mask/shape conversion, translucent-context rejection, compositing touching only
hole pixels, gray/alpha layouts, graph-contract and output checks, command-level mode rejection
and error/cancel propagation, and the setup-window state. The command-level tests also assert that
nothing is called for an unsupported image.

## Next steps to close TOOL-213-19

Run `lama::e2e` on Linux x64 and macOS arm64, exercise the Set up window against the real hosts once
on each, then record a before/after fixture and update the scorecard.