# Cloud Generative Fill (Google Gemini)

## Status: implemented in the engine and the Remove options bar; not yet verified against the live service

Cloud fill is the opt-in second backend next to the [local Moebius model](local-generative-remove.md).
Both are modes of `paint.remove`:

| `method` | Where it runs | What leaves the machine |
|---|---|---|
| `classical` (default) | this computer | nothing |
| `generative` | this computer (Moebius + ONNX Runtime) | nothing |
| `cloud` | Google Gemini API | a 512 x 512 crop of the image around the hole, and its mask |

Nothing is sent unless a command asks for `method: "cloud"` **and** an API key is configured. There is
no intermediary server: the request goes from this machine to `generativelanguage.googleapis.com`
over HTTPS (`https_only`).

## Using it

- UI: Remove tool, tick **Cloud fill (Gemini)** (it excludes the local option), optionally type a
  prompt. **Set up…** opens the setup window, whose last section saves or removes the API key.
  Cloud fill applies on commit; it has no live preview (a preview would upload on every debounce,
  so `remove::preview` refuses it).
- Agents / CLI / MCP:
  - `ai.cloud.setKey {"key": "…"}` saves the key (`null` removes it); `ai.cloud.status` reports
    whether one is set, where from, the model and the host. **The key is never returned.**
  - `paint.remove {"points": …, "method": "cloud", "prompt": "a sailing boat"}`.
- Key sources, in order: `GEMINI_API_KEY` or `PHOTOCRAFT_GEMINI_API_KEY`, then the plain-text
  `gemini_api_key` file in the AI data directory (user-only permissions on Unix). It is sent only in
  the `x-goog-api-key` header, never in a URL, and is stripped from error text. There is no OS
  keyring yet (open).
- Model: `gemini-2.5-flash-image`; override with `PHOTOCRAFT_GEMINI_MODEL` (plain model ids only).

## How it works

`crates/engine/src/cloud_ai.rs` reuses the local pipeline end to end:

1. `moebius::plan_crop` / `build_inputs` cut the same 512 x 512 crop and block-aligned hole mask.
2. The crop and the mask go as two PNGs with an instruction ("change only the white-masked area…")
   and the user's prompt (up to 1000 characters; blank means *remove it and continue the background*).
3. The returned image is decoded, resampled (bilinear) to 512 x 512 and handed to
   `moebius::composite`, which writes only the hole and a 3 px feathered band, limited by the
   selection. One undo step; Create a new layer and Sample All Layers behave as for the local mode.

Errors are explained and never panic: no key, a blocked prompt (`blockReason`), a text-only answer,
HTTP 400/401/403/404/429/5xx, timeouts (180 s), non-JSON, bad base64, oversized or CMYK images.

## Limits and open items

- Native only (the module and commands are `cfg(not(wasm32))`).
- RGB and Grayscale documents; a see-through area around the hole is refused, as for the local mode.
- The model returns its own idea of the crop, so quality and the exact result depend on the service.
- Not verified: a real call with a real key (needs a paid key; the request/response handling is covered
  by synthetic tests only), a Windows UI run.
- Open: OS keyring storage, a quota/cost hint, variations (3–4 results), Generative Expand with Cloud.
