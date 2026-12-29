//! Local generative inpainting with the Moebius ONNX export (`simonw/Moebius-ONNX`, Apache-2.0).
//!
//! The pipeline follows the validated reference implementation (`simonw/moebius-web`:
//! `pipeline.ts`, `ddim.ts`, `imaging.ts`), re-implemented here in Rust: a 512x512 crop around the
//! hole is masked (hole = 0), encoded by the VAE, denoised for 19 DDIM steps by the UNet with
//! classifier-free guidance, decoded, and pasted back with a small feather. Constants (VAE scale,
//! noise offset, beta schedule) come from that reference.
//!
//! Execution is on the CPU through the user-installed ONNX Runtime (`crate::local_ai`); no GPU
//! provider is configured, so the graphics card is not used. Cancellation is checked between DDIM
//! steps (a single running ONNX call can't be interrupted). Nothing here touches the network.
//! Everything except [`OrtBackend`] is pure and tested offline with a fake [`Backend`].

use crate::local_ai::{Component, ModelFile};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Folder name (under the data dir) of the pinned model revision.
pub const MODELS_SUBDIR: &str = "moebius-5bf1ef5d";
pub const REVISION: &str = "5bf1ef5d2861ec01a727183a3f95dc64f352120e";

const UNET: ModelFile = ModelFile {
    label: "Moebius UNet",
    file: "unet.onnx",
    url: "https://huggingface.co/simonw/Moebius-ONNX/resolve/5bf1ef5d2861ec01a727183a3f95dc64f352120e/unet.onnx",
    bytes: 906_698_976,
    sha256: "e3f90f52f72378339b990459fadb29a68d3c7b5c6851545ba42774f489160b08",
};
const VAE_DECODER: ModelFile = ModelFile {
    label: "Moebius VAE decoder",
    file: "vae_decoder.onnx",
    url: "https://huggingface.co/simonw/Moebius-ONNX/resolve/5bf1ef5d2861ec01a727183a3f95dc64f352120e/vae_decoder.onnx",
    bytes: 198_078_671,
    sha256: "d90ef0b7f6c8c8b7234459c8b449d70be0033bf1576c842e8b9991baf3934280",
};
const VAE_ENCODER: ModelFile = ModelFile {
    label: "Moebius VAE encoder",
    file: "vae_encoder.onnx",
    url: "https://huggingface.co/simonw/Moebius-ONNX/resolve/5bf1ef5d2861ec01a727183a3f95dc64f352120e/vae_encoder.onnx",
    bytes: 136_757_093,
    sha256: "b8b81d41e757222a0707665ba9d826703987855e5bed056036b90b988968042f",
};

/// The pinned file behind a model component (`None` for the runtime).
pub fn file(c: Component) -> Option<&'static ModelFile> {
    match c {
        Component::Unet => Some(&UNET),
        Component::VaeDecoder => Some(&VAE_DECODER),
        Component::VaeEncoder => Some(&VAE_ENCODER),
        Component::Runtime => None,
    }
}

/// Model input side in pixels, and the latent side (8x smaller).
pub const SIDE: usize = 512;
pub const LAT: usize = SIDE / 8;
const BLOCK: usize = 8;
/// Largest enlargement of the crop (a hole needing a bigger crop is refused).
pub const MAX_SCALE: f64 = 8.0;
pub const STEPS: usize = 20;
pub const STRENGTH: f64 = 0.99;
pub const GUIDANCE: f32 = 2.0;
pub const SEED: u32 = 0;
const VAE_SCALE: f32 = 0.13025;
const NOISE_OFFSET: f32 = 0.0357;
const TOKENS: usize = 10;
/// Feather width in pixels outside the hole.
pub const FEATHER: usize = 3;
/// The crop is at least this much larger than the hole's extent, so it has context around it.
const CONTEXT: f64 = 1.25;
const CONTEXT_MARGIN: usize = 16;

#[derive(Debug, Eq, PartialEq)]
pub enum RunError {
    Cancelled,
    Failed(String),
}

fn failed<T>(m: impl Into<String>) -> Result<T, RunError> {
    Err(RunError::Failed(m.into()))
}

// ---------------------------------------------------------------- scheduler and noise

/// DDIM with the scaled-linear schedule, eta 0, no sample clipping.
pub struct Ddim {
    alphas_cumprod: Vec<f64>,
    pub timesteps: Vec<usize>,
}

impl Ddim {
    pub fn new(steps: usize, strength: f64) -> Self {
        const TRAIN: usize = 1000;
        let (a, b) = (0.00085f64.sqrt(), 0.012f64.sqrt());
        let mut acc = 1.0;
        let alphas_cumprod = (0..TRAIN)
            .map(|i| {
                let s = a + (b - a) * (i as f64 / (TRAIN - 1) as f64);
                acc *= 1.0 - s * s;
                acc
            })
            .collect();
        let steps = steps.clamp(1, TRAIN);
        let ratio = TRAIN / steps;
        let mut ts: Vec<usize> = (0..steps).map(|i| i * ratio).collect();
        ts.reverse();
        let init = ((steps as f64 * strength) as usize).min(steps);
        let timesteps = ts.split_off(steps - init);
        Self { alphas_cumprod, timesteps }
    }

    /// One update of `sample` from the noise prediction `eps` at `t`; `prev` is the next timestep
    /// (`None` after the last, where the previous cumulative alpha is 1).
    pub fn step(&self, eps: &[f32], sample: &mut [f32], t: usize, prev: Option<usize>) {
        let at = self.alphas_cumprod.get(t).copied().unwrap_or(1.0);
        let ap = prev.and_then(|p| self.alphas_cumprod.get(p)).copied().unwrap_or(1.0);
        let (sa, sb, pa, pb) = (at.sqrt(), (1.0 - at).sqrt(), ap.sqrt(), (1.0 - ap).sqrt());
        for (x, e) in sample.iter_mut().zip(eps) {
            let x0 = (f64::from(*x) - sb * f64::from(*e)) / sa;
            *x = (pa * x0 + pb * f64::from(*e)) as f32;
        }
    }
}

/// The reference's seeded uniform generator (mulberry32).
struct Mulberry(u32);

impl Mulberry {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }
}

/// `n` standard normal samples by Box-Muller from the seeded generator.
pub fn randn(n: usize, seed: u32) -> Vec<f32> {
    let mut r = Mulberry(seed);
    (0..n)
        .map(|_| {
            let (mut u, mut v) = (0.0, 0.0);
            while u == 0.0 {
                u = r.next();
            }
            while v == 0.0 {
                v = r.next();
            }
            ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
        })
        .collect()
}

// ---------------------------------------------------------------- crop and preprocessing

/// How the document's pixels are laid out (gray or RGB, optional alpha).
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub gray: bool,
    pub alpha: Option<usize>,
    pub channels: usize,
}

/// The square source window mapped onto the model's 512x512 input; may overhang the image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x: i64,
    pub y: i64,
    pub side: usize,
}

impl Crop {
    fn scale(&self) -> f64 {
        self.side as f64 / SIDE as f64
    }
}

/// A square window centred on the hole with context around it: at least [`SIDE`] pixels (or the
/// whole image when it is smaller), larger when the hole needs it. Errors when the hole is empty
/// or would need more than [`MAX_SCALE`] times reduction.
pub fn plan_crop(w: usize, h: usize, hole: &[bool]) -> Result<Crop, String> {
    if w == 0 || h == 0 || hole.len() != w * h {
        return Err("the hole doesn't match the image".into());
    }
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (i, m) in hole.iter().enumerate() {
        if *m {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    if x1 == 0 {
        return Err("there is nothing to fill".into());
    }
    let extent = (x1 - x0).max(y1 - y0);
    let needed = (extent as f64 * CONTEXT).ceil() as usize + CONTEXT_MARGIN;
    let side = needed.max(SIDE.min(w.min(h)));
    if side as f64 / SIDE as f64 > MAX_SCALE {
        return Err(format!("the area to fill is too large for the model (more than {} pixels across); fill it in parts", (MAX_SCALE as usize) * SIDE / 2));
    }
    let place = |lo: usize, hi: usize, len: usize| -> i64 {
        let centre = (lo + hi) as i64 / 2;
        let o = centre - side as i64 / 2;
        if side <= len { o.clamp(0, (len - side) as i64) } else { (len as i64 - side as i64) / 2 }
    };
    Ok(Crop { x: place(x0, x1, w), y: place(y0, y1, h), side })
}

/// The model's inputs for one crop.
#[derive(Debug)]
pub struct Prepared {
    /// Planar RGB in -1..1, `3 * SIDE * SIDE`.
    pub image: Vec<f32>,
    /// 1 inside the hole (grown to whole 8x8 blocks), `SIDE * SIDE`.
    pub mask: Vec<f32>,
}

fn px_colours(px: &[f32], lay: Layout) -> [f32; 3] {
    if lay.gray {
        let v = px.first().copied().unwrap_or(0.0);
        [v; 3]
    } else {
        [px.first().copied().unwrap_or(0.0), px.get(1).copied().unwrap_or(0.0), px.get(2).copied().unwrap_or(0.0)]
    }
}

/// Build the model inputs: colours resampled to 512 (box average when reducing, bilinear when
/// enlarging; outside the image the edge is repeated) and the hole mask. A model pixel is hole
/// when any source pixel it covers is; the mask is then grown to whole 8x8 blocks so the latent
/// mask and the masked image agree and no hole pixel is left unmasked.
pub fn build_inputs(data: &[f32], w: usize, h: usize, hole: &[bool], lay: Layout, crop: Crop) -> Result<Prepared, String> {
    let colours = if lay.gray { 1 } else { 3 };
    if lay.channels < colours || lay.channels == 0 || data.len() != w.saturating_mul(h).saturating_mul(lay.channels) || hole.len() != w * h || w == 0 || h == 0
    {
        return Err("the image doesn't match its layout".into());
    }
    if let Some(a) = lay.alpha {
        // Context that is see-through can't be told apart from the colour behind it.
        let (x0, y0) = (crop.x.max(0) as usize, crop.y.max(0) as usize);
        let (x1, y1) = (((crop.x + crop.side as i64).max(0) as usize).min(w), ((crop.y + crop.side as i64).max(0) as usize).min(h));
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * w + x;
                if !hole[i] && data.get(i * lay.channels + a).is_some_and(|v| *v < 0.999) {
                    return Err("the area around the hole has transparent pixels; flatten the image or use the classical Remove".into());
                }
            }
        }
    }
    let s = crop.scale();
    let clampx = |v: i64| v.clamp(0, w as i64 - 1) as usize;
    let clampy = |v: i64| v.clamp(0, h as i64 - 1) as usize;
    let at = |x: usize, y: usize| -> [f32; 3] { px_colours(data.get((y * w + x) * lay.channels..).unwrap_or(&[]), lay) };
    let plane = SIDE * SIDE;
    let mut image = vec![0.0f32; 3 * plane];
    let mut raw = vec![false; plane];
    for j in 0..SIDE {
        for i in 0..SIDE {
            let o = j * SIDE + i;
            let (sx0, sx1) = (crop.x as f64 + i as f64 * s, crop.x as f64 + (i + 1) as f64 * s);
            let (sy0, sy1) = (crop.y as f64 + j as f64 * s, crop.y as f64 + (j + 1) as f64 * s);
            let rgb = if s >= 1.0 {
                let (ix0, ix1) = (sx0.floor() as i64, (sx1.ceil() as i64).max(sx0.floor() as i64 + 1));
                let (iy0, iy1) = (sy0.floor() as i64, (sy1.ceil() as i64).max(sy0.floor() as i64 + 1));
                let mut acc = [0.0f32; 3];
                let mut n = 0.0f32;
                for yy in iy0..iy1 {
                    for xx in ix0..ix1 {
                        let (cx, cy) = (clampx(xx), clampy(yy));
                        let c = at(cx, cy);
                        for k in 0..3 {
                            acc[k] += c[k];
                        }
                        n += 1.0;
                        if xx >= 0 && yy >= 0 && (xx as usize) < w && (yy as usize) < h && hole[yy as usize * w + xx as usize] {
                            raw[o] = true;
                        }
                    }
                }
                acc.map(|v| v / n.max(1.0))
            } else {
                let (fx, fy) = ((sx0 + sx1) / 2.0 - 0.5, (sy0 + sy1) / 2.0 - 0.5);
                let (bx, by) = (fx.floor(), fy.floor());
                let (tx, ty) = ((fx - bx) as f32, (fy - by) as f32);
                let (bx, by) = (bx as i64, by as i64);
                let mut out = [0.0f32; 3];
                for (dy, wy) in [(0, 1.0 - ty), (1, ty)] {
                    for (dx, wx) in [(0, 1.0 - tx), (1, tx)] {
                        let c = at(clampx(bx + dx), clampy(by + dy));
                        for k in 0..3 {
                            out[k] += c[k] * wx * wy;
                        }
                    }
                }
                let (cx, cy) = (((sx0 + sx1) / 2.0).floor() as i64, ((sy0 + sy1) / 2.0).floor() as i64);
                raw[o] = cx >= 0 && cy >= 0 && (cx as usize) < w && (cy as usize) < h && hole[cy as usize * w + cx as usize];
                out
            };
            for (k, v) in rgb.iter().enumerate() {
                if let Some(d) = image.get_mut(k * plane + o) {
                    *d = v.clamp(0.0, 1.0) * 2.0 - 1.0;
                }
            }
        }
    }
    Ok(Prepared { image, mask: block_mask(&raw) })
}

/// Grow a `SIDE`x`SIDE` boolean mask to whole 8x8 blocks (max pooling), as 0/1 floats.
pub fn block_mask(raw: &[bool]) -> Vec<f32> {
    let mut out = vec![0.0f32; SIDE * SIDE];
    for by in 0..LAT {
        for bx in 0..LAT {
            let any = (0..BLOCK).any(|y| (0..BLOCK).any(|x| raw.get((by * BLOCK + y) * SIDE + bx * BLOCK + x).copied().unwrap_or(false)));
            if any {
                for y in 0..BLOCK {
                    let row = (by * BLOCK + y) * SIDE + bx * BLOCK;
                    if let Some(r) = out.get_mut(row..row + BLOCK) {
                        r.fill(1.0);
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- the pipeline

/// The three graphs. Tests substitute a fake; production uses [`OrtBackend`].
pub trait Backend {
    /// `image` `[1,3,512,512]` -> moments `[1,8,64,64]`.
    fn encode(&mut self, image: &[f32]) -> Result<Vec<f32>, String>;
    /// `latent` `[2,9,64,64]`, `timesteps` `[2]`, `input_ids` `[2,10]` -> noise `[2,4,64,64]`.
    fn unet(&mut self, latent: &[f32], timesteps: &[i64; 2], input_ids: &[i64; 2 * TOKENS]) -> Result<Vec<f32>, String>;
    /// `latent` `[1,4,64,64]` -> image `[1,3,512,512]` in -1..1.
    fn decode(&mut self, latent: &[f32]) -> Result<Vec<f32>, String>;
}

fn checked(what: &str, v: Vec<f32>, n: usize) -> Result<Vec<f32>, RunError> {
    if v.len() != n {
        return failed(format!("the {what} returned {} values, expected {n}", v.len()));
    }
    if v.iter().any(|x| !x.is_finite()) {
        return failed(format!("the {what} returned values that aren't numbers"));
    }
    Ok(v)
}

/// Inpaint the prepared crop: the model's RGB output in -1..1 (`3 * SIDE * SIDE`). `progress`
/// gets 0..1 and a message; `cancelled` is polled before every network pass.
pub fn generate(
    backend: &mut dyn Backend,
    p: &Prepared,
    seed: u32,
    steps: usize,
    guidance: f32,
    progress: &mut dyn FnMut(f32, &str),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<f32>, RunError> {
    let plane = SIDE * SIDE;
    let lplane = LAT * LAT;
    if p.image.len() != 3 * plane || p.mask.len() != plane {
        return failed("the model inputs have the wrong size");
    }
    let stop = || if cancelled() { Err(RunError::Cancelled) } else { Ok(()) };
    stop()?;
    progress(0.0, "Encoding the picture");
    let masked: Vec<f32> = (0..3 * plane).map(|i| p.image[i] * (1.0 - p.mask[i % plane])).collect();
    let moments = checked("VAE encoder", backend.encode(&masked).or_else(failed)?, 8 * lplane)?;
    let masked_latent: Vec<f32> = moments.iter().take(4 * lplane).map(|v| v * VAE_SCALE).collect();
    // The latent mask takes the top-left pixel of each block; the mask is already block-aligned.
    let mask64: Vec<f32> = (0..lplane).map(|i| p.mask.get((i / LAT * BLOCK) * SIDE + (i % LAT) * BLOCK).copied().unwrap_or(0.0)).collect();

    let mut latents = randn(4 * lplane, seed);
    let off = randn(4, seed ^ 0x9e37_79b9);
    for (c, o) in off.iter().enumerate() {
        for v in latents.iter_mut().skip(c * lplane).take(lplane) {
            *v += NOISE_OFFSET * o;
        }
    }
    let ddim = Ddim::new(steps, STRENGTH);
    let mut ids = [0i64; 2 * TOKENS];
    for i in 0..TOKENS {
        ids[i] = (TOKENS + i) as i64;
        ids[TOKENS + i] = i as i64;
    }
    let n = ddim.timesteps.len();
    for (k, &t) in ddim.timesteps.iter().enumerate() {
        stop()?;
        progress(0.1 + 0.8 * k as f32 / n.max(1) as f32, &format!("Denoising: step {} of {n} (on the CPU)", k + 1));
        let mut nine = Vec::with_capacity(2 * 9 * lplane);
        for _ in 0..2 {
            nine.extend_from_slice(&latents);
            nine.extend_from_slice(&mask64);
            nine.extend_from_slice(&masked_latent);
        }
        let noise = checked("UNet", backend.unet(&nine, &[t as i64; 2], &ids).or_else(failed)?, 2 * 4 * lplane)?;
        let (u, c) = noise.split_at(4 * lplane);
        let eps: Vec<f32> = u.iter().zip(c).map(|(u, c)| u + guidance * (c - u)).collect();
        ddim.step(&eps, &mut latents, t, ddim.timesteps.get(k + 1).copied());
    }
    stop()?;
    progress(0.92, "Decoding the result");
    let scaled: Vec<f32> = latents.iter().map(|v| v / VAE_SCALE).collect();
    checked("VAE decoder", backend.decode(&scaled).or_else(failed)?, 3 * plane)
}

// ---------------------------------------------------------------- compositing

/// Write the model's output into `data` (the same pixels `build_inputs` read): the hole takes the
/// result, and a [`FEATHER`]-pixel band around it blends linearly from it back to the original.
/// Pixels outside the band are not touched. `allowed` (a selection) limits where anything is
/// written. Returns which pixels may have changed (hole plus band), for the caller's write-back.
#[allow(clippy::too_many_arguments)]
pub fn composite(
    output: &[f32],
    w: usize,
    h: usize,
    hole: &[bool],
    allowed: Option<&[bool]>,
    lay: Layout,
    crop: Crop,
    data: &mut [f32],
) -> Result<Vec<bool>, String> {
    let colours = if lay.gray { 1 } else { 3 };
    if output.len() != 3 * SIDE * SIDE
        || hole.len() != w * h
        || data.len() != w * h * lay.channels
        || lay.channels < colours
        || allowed.is_some_and(|a| a.len() != w * h)
    {
        return Err("the model output doesn't match the image".into());
    }
    let mut weight = vec![0.0f32; w * h];
    for (wt, m) in weight.iter_mut().zip(hole) {
        if *m {
            *wt = 1.0;
        }
    }
    let mut seen = hole.to_vec();
    for k in 1..=FEATHER {
        let grown = talos_photoshop_algo::remove::dilate(w, h, hole, k);
        for (i, g) in grown.iter().enumerate() {
            if *g && !seen[i] {
                seen[i] = true;
                weight[i] = 1.0 - k as f32 / (FEATHER + 1) as f32;
            }
        }
    }
    let s = crop.scale();
    let plane = SIDE * SIDE;
    let get = |c: usize, x: i64, y: i64| output[c * plane + y.clamp(0, SIDE as i64 - 1) as usize * SIDE + x.clamp(0, SIDE as i64 - 1) as usize];
    let mut changed = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let wt = weight[i];
            if wt <= 0.0 || allowed.is_some_and(|a| !a[i]) {
                continue;
            }
            let (u, v) = ((x as f64 + 0.5 - crop.x as f64) / s - 0.5, (y as f64 + 0.5 - crop.y as f64) / s - 0.5);
            if !hole[i] && (u < -0.5 || v < -0.5 || u > SIDE as f64 - 0.5 || v > SIDE as f64 - 0.5) {
                continue;
            }
            let (bx, by) = (u.floor(), v.floor());
            let (tx, ty) = ((u - bx) as f32, (v - by) as f32);
            let (bx, by) = (bx as i64, by as i64);
            let mut rgb = [0.0f32; 3];
            for (c, o) in rgb.iter_mut().enumerate() {
                *o =
                    (get(c, bx, by) * (1.0 - tx) + get(c, bx + 1, by) * tx) * (1.0 - ty) + (get(c, bx, by + 1) * (1.0 - tx) + get(c, bx + 1, by + 1) * tx) * ty;
                *o = ((*o + 1.0) / 2.0).clamp(0.0, 1.0);
            }
            let Some(px) = data.get_mut(i * lay.channels..(i + 1) * lay.channels) else { continue };
            let new = if lay.gray { [0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2], 0.0, 0.0] } else { rgb };
            for (c, n) in new.iter().take(colours).enumerate() {
                if let Some(d) = px.get_mut(c) {
                    *d = *d * (1.0 - wt) + n * wt;
                }
            }
            changed[i] = true;
        }
    }
    Ok(changed)
}

// ---------------------------------------------------------------- ONNX Runtime backend

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Elem {
    F32,
    I64,
    Other,
}

/// What a graph input or output must look like; `-1` in a model shape (dynamic) is accepted.
pub struct IoSpec {
    pub name: &'static str,
    pub elem: Elem,
    pub shape: &'static [i64],
}

pub type Found = (String, Elem, Vec<i64>);

/// Check a graph's inputs/outputs against the expected contract; the message names what differs.
pub fn check_contract(graph: &str, inputs: &[Found], outputs: &[Found], want_in: &[IoSpec], want_out: &[IoSpec]) -> Result<(), String> {
    let side = |kind: &str, found: &[Found], want: &[IoSpec]| -> Result<(), String> {
        if found.len() != want.len() {
            return Err(format!("{graph} has {} {kind}s, expected {}", found.len(), want.len()));
        }
        for w in want {
            let Some((_, elem, shape)) = found.iter().find(|f| f.0 == w.name) else {
                return Err(format!("{graph} has no {kind} named `{}`", w.name));
            };
            if *elem != w.elem {
                return Err(format!("{graph} {kind} `{}` has type {elem:?}, expected {:?}", w.name, w.elem));
            }
            let ok = shape.len() == w.shape.len() && shape.iter().zip(w.shape).all(|(a, b)| *a < 0 || a == b);
            if !ok {
                return Err(format!("{graph} {kind} `{}` has shape {shape:?}, expected {:?}", w.name, w.shape));
            }
        }
        Ok(())
    };
    side("input", inputs, want_in)?;
    side("output", outputs, want_out)
}

const ENC_IN: &[IoSpec] = &[IoSpec { name: "image", elem: Elem::F32, shape: &[1, 3, SIDE as i64, SIDE as i64] }];
const ENC_OUT: &[IoSpec] = &[IoSpec { name: "moments", elem: Elem::F32, shape: &[1, 8, LAT as i64, LAT as i64] }];
const DEC_IN: &[IoSpec] = &[IoSpec { name: "latent", elem: Elem::F32, shape: &[1, 4, LAT as i64, LAT as i64] }];
const DEC_OUT: &[IoSpec] = &[IoSpec { name: "image", elem: Elem::F32, shape: &[1, 3, SIDE as i64, SIDE as i64] }];
const UNET_IN: &[IoSpec] = &[
    IoSpec { name: "latent", elem: Elem::F32, shape: &[2, 9, LAT as i64, LAT as i64] },
    IoSpec { name: "timesteps", elem: Elem::I64, shape: &[2] },
    IoSpec { name: "input_ids", elem: Elem::I64, shape: &[2, TOKENS as i64] },
];
const UNET_OUT: &[IoSpec] = &[IoSpec { name: "noise", elem: Elem::F32, shape: &[2, 4, LAT as i64, LAT as i64] }];

fn spec_of(s: &ort::session::Session) -> (Vec<Found>, Vec<Found>) {
    let conv = |o: &ort::value::Outlet| -> Found {
        let elem = match o.dtype().tensor_type() {
            Some(ort::value::TensorElementType::Float32) => Elem::F32,
            Some(ort::value::TensorElementType::Int64) => Elem::I64,
            _ => Elem::Other,
        };
        (o.name().to_string(), elem, o.dtype().tensor_shape().map(|sh| sh.iter().copied().collect()).unwrap_or_default())
    };
    (s.inputs().iter().map(conv).collect(), s.outputs().iter().map(conv).collect())
}

struct Loaded {
    dir: PathBuf,
    runtime: PathBuf,
    enc: ort::session::Session,
    dec: ort::session::Session,
    unet: ort::session::Session,
}

struct State {
    env: Option<(PathBuf, ort::environment::Environment)>,
    loaded: Option<Loaded>,
}

static STATE: Mutex<State> = Mutex::new(State { env: None, loaded: None });

/// Drop the loaded sessions (frees about 1.2 GB); the next run loads them again.
pub fn unload() {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).loaded = None;
}

fn ort_err(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

fn load(dir: &Path, runtime: &Path, progress: &mut dyn FnMut(f32, &str), cancelled: &dyn Fn() -> bool) -> Result<(), RunError> {
    let mut st = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if st.loaded.as_ref().is_some_and(|l| l.dir == dir && l.runtime == runtime) {
        return Ok(());
    }
    st.loaded = None;
    match &st.env {
        Some((p, _)) if p != runtime => return failed("ONNX Runtime is already loaded from another file in this session; restart Talos Photoshop to switch"),
        Some(_) => {}
        None => {
            let builder = ort::init_from(runtime).map_err(|e| RunError::Failed(ort_err("couldn't load ONNX Runtime", e)))?;
            let env = builder.with_name("talos-photoshop").build().map_err(|e| RunError::Failed(ort_err("couldn't start ONNX Runtime", e)))?;
            st.env = Some((runtime.to_path_buf(), env));
        }
    }
    let Some((_, env)) = st.env.as_ref() else { return failed("ONNX Runtime isn't available") };
    let mut open = |component: Component, want_in: &[IoSpec], want_out: &[IoSpec], frac: f32| -> Result<ort::session::Session, RunError> {
        if cancelled() {
            return Err(RunError::Cancelled);
        }
        let Some(f) = file(component) else { return failed("internal error: not a model") };
        progress(frac, &format!("Loading {} (first load takes a while on the CPU)", f.label));
        let s = ort::session::Session::builder(env)
            .and_then(|mut b| b.commit_from_file(dir.join(f.file)))
            .map_err(|e| RunError::Failed(ort_err(&format!("couldn't load {}", f.label), e)))?;
        let (i, o) = spec_of(&s);
        check_contract(f.label, &i, &o, want_in, want_out).map_err(RunError::Failed)?;
        Ok(s)
    };
    let enc = open(Component::VaeEncoder, ENC_IN, ENC_OUT, 0.0)?;
    let dec = open(Component::VaeDecoder, DEC_IN, DEC_OUT, 0.03)?;
    let unet = open(Component::Unet, UNET_IN, UNET_OUT, 0.06)?;
    st.loaded = Some(Loaded { dir: dir.to_path_buf(), runtime: runtime.to_path_buf(), enc, dec, unet });
    Ok(())
}

struct OrtBackend<'a>(&'a mut Loaded);

fn tensor_f32(shape: [i64; 4], data: &[f32]) -> Result<ort::value::Tensor<f32>, String> {
    ort::value::Tensor::from_array((shape, data.to_vec())).map_err(|e| ort_err("couldn't build a tensor", e))
}

fn first_f32(out: &ort::session::SessionOutputs<'_>, name: &str) -> Result<Vec<f32>, String> {
    let v = out.get(name).ok_or_else(|| format!("the graph returned no `{name}`"))?;
    let (_, d) = v.try_extract_tensor::<f32>().map_err(|e| ort_err("couldn't read the result", e))?;
    Ok(d.to_vec())
}

impl Backend for OrtBackend<'_> {
    fn encode(&mut self, image: &[f32]) -> Result<Vec<f32>, String> {
        let t = tensor_f32([1, 3, SIDE as i64, SIDE as i64], image)?;
        let out = self.0.enc.run(ort::inputs!["image" => t]).map_err(|e| ort_err("the VAE encoder failed", e))?;
        first_f32(&out, "moments")
    }

    fn unet(&mut self, latent: &[f32], timesteps: &[i64; 2], input_ids: &[i64; 2 * TOKENS]) -> Result<Vec<f32>, String> {
        let l = tensor_f32([2, 9, LAT as i64, LAT as i64], latent)?;
        let t = ort::value::Tensor::from_array(([2i64], timesteps.to_vec())).map_err(|e| ort_err("couldn't build a tensor", e))?;
        let i = ort::value::Tensor::from_array(([2i64, TOKENS as i64], input_ids.to_vec())).map_err(|e| ort_err("couldn't build a tensor", e))?;
        let out = self.0.unet.run(ort::inputs!["latent" => l, "timesteps" => t, "input_ids" => i]).map_err(|e| ort_err("the UNet failed", e))?;
        first_f32(&out, "noise")
    }

    fn decode(&mut self, latent: &[f32]) -> Result<Vec<f32>, String> {
        let t = tensor_f32([1, 4, LAT as i64, LAT as i64], latent)?;
        let out = self.0.dec.run(ort::inputs!["latent" => t]).map_err(|e| ort_err("the VAE decoder failed", e))?;
        first_f32(&out, "image")
    }
}

/// Run the verified, installed model on the CPU: load (once per session), then [`generate`].
/// The caller has verified the files' hashes; the graph contracts are checked here.
pub fn run(dir: &Path, runtime: &Path, p: &Prepared, progress: &mut dyn FnMut(f32, &str), cancelled: &dyn Fn() -> bool) -> Result<Vec<f32>, RunError> {
    load(dir, runtime, progress, cancelled)?;
    let mut st = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(loaded) = st.loaded.as_mut() else { return failed("the model isn't loaded") };
    let mut backend = OrtBackend(loaded);
    let mut scaled = |f: f32, m: &str| progress(0.1 + 0.9 * f, m);
    generate(&mut backend, p, SEED, STEPS, GUIDANCE, &mut scaled, cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RGB: Layout = Layout { gray: false, alpha: None, channels: 3 };

    #[test]
    fn pins_match_the_published_model() {
        assert_eq!(UNET.bytes + VAE_DECODER.bytes + VAE_ENCODER.bytes, 1_241_534_740);
        for c in Component::MODELS {
            let f = file(c).unwrap();
            assert_eq!(f.sha256.len(), 64);
            assert!(f.url.starts_with("https://huggingface.co/simonw/Moebius-ONNX/resolve/"));
            assert!(f.url.contains(REVISION) && f.url.ends_with(f.file));
        }
        assert!(file(Component::Runtime).is_none());
    }

    #[test]
    fn scheduler_runs_19_steps_from_900_down_to_0() {
        let d = Ddim::new(STEPS, STRENGTH);
        assert_eq!(d.timesteps.len(), 19);
        assert_eq!((d.timesteps[0], *d.timesteps.last().unwrap()), (900, 0));
        assert!(d.timesteps.windows(2).all(|w| w[0] - w[1] == 50));
        assert_eq!(Ddim::new(20, 1.0).timesteps.len(), 20);
        assert_eq!(Ddim::new(10, 0.5).timesteps, vec![400, 300, 200, 100, 0]);
        // scaled-linear schedule end points from the reference constants
        assert!((d.alphas_cumprod[0] - (1.0 - 0.00085)).abs() < 1e-12);
        assert!((d.alphas_cumprod[999] - 0.004_65).abs() < 1e-3, "{}", d.alphas_cumprod[999]);
        assert!(d.alphas_cumprod.windows(2).all(|w| w[1] < w[0]));
    }

    #[test]
    fn ddim_step_is_the_deterministic_update() {
        let d = Ddim::new(STEPS, STRENGTH);
        let (t, prev) = (900usize, 850usize);
        let (x, e) = (0.7f32, -0.3f32);
        let mut s = [x];
        d.step(&[e], &mut s, t, Some(prev));
        let (at, ap) = (d.alphas_cumprod[t], d.alphas_cumprod[prev]);
        let x0 = (f64::from(x) - (1.0 - at).sqrt() * f64::from(e)) / at.sqrt();
        assert!((f64::from(s[0]) - (ap.sqrt() * x0 + (1.0 - ap).sqrt() * f64::from(e))).abs() < 1e-6);
        // the last step lands on the predicted clean sample
        let mut last = [x];
        d.step(&[e], &mut last, 0, None);
        let a0 = d.alphas_cumprod[0];
        assert!((f64::from(last[0]) - (f64::from(x) - (1.0 - a0).sqrt() * f64::from(e)) / a0.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn noise_is_seeded_and_roughly_normal() {
        assert_eq!(randn(64, 7), randn(64, 7));
        assert_ne!(randn(64, 7), randn(64, 8));
        let n = randn(20_000, 0);
        let mean = n.iter().sum::<f32>() / n.len() as f32;
        let var = n.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / n.len() as f32;
        assert!(mean.abs() < 0.05 && (var - 1.0).abs() < 0.05, "{mean} {var}");
        assert!(n.iter().all(|v| v.is_finite()));
    }

    fn flat(w: usize, h: usize, v: f32) -> Vec<f32> {
        vec![v; w * h * 3]
    }

    fn hole_rect(w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<bool> {
        (0..w * h).map(|i| (x0..x1).contains(&(i % w)) && (y0..y1).contains(&(i / w))).collect()
    }

    #[test]
    fn crop_is_square_centred_and_inside_the_image() {
        let (w, h) = (2000, 1500);
        let c = plan_crop(w, h, &hole_rect(w, h, 1000, 700, 1100, 760)).unwrap();
        assert_eq!(c.side, SIDE);
        assert_eq!((c.x, c.y), (1050 - 256, 730 - 256));
        // at an edge the window slides inwards instead of leaving the image
        let e = plan_crop(w, h, &hole_rect(w, h, 0, 0, 40, 40)).unwrap();
        assert_eq!((e.x, e.y), (0, 0));
        // a big hole gets a bigger window with context around it
        let big = plan_crop(w, h, &hole_rect(w, h, 400, 300, 1200, 1100)).unwrap();
        assert!(big.side >= 1000 && big.side <= h);
        let cx = big.x + big.side as i64 / 2;
        assert!((cx - 800).abs() <= 1 || big.x == 0 || big.x as usize + big.side == w);
        // a small image: the whole image, centred
        let s = plan_crop(200, 100, &hole_rect(200, 100, 90, 40, 110, 60)).unwrap();
        assert_eq!(s.side, 100);
        assert!(plan_crop(w, h, &vec![false; w * h]).is_err());
        assert!(plan_crop(4, 4, &[true]).is_err());
        let huge = 9000usize;
        assert!(plan_crop(huge, 100, &hole_rect(huge, 100, 0, 0, huge, 1)).is_err());
    }

    #[test]
    fn mask_grows_to_whole_blocks_so_no_hole_pixel_is_left_unmasked() {
        let (w, h) = (512, 512);
        let hole = hole_rect(w, h, 13, 13, 14, 14);
        let crop = plan_crop(w, h, &hole).unwrap();
        let p = build_inputs(&flat(w, h, 0.5), w, h, &hole, RGB, crop).unwrap();
        assert_eq!(p.mask.iter().filter(|v| **v > 0.0).count(), 64);
        assert_eq!(p.mask[13 * SIDE + 13], 1.0);
        assert_eq!(p.mask[8 * SIDE + 8], 1.0);
        assert_eq!(p.mask[7 * SIDE + 8], 0.0);
        assert_eq!(p.mask[16 * SIDE + 16], 0.0);
        // image values are -1..1 from 0..1
        assert!(p.image.iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn enlarged_and_reduced_crops_keep_the_hole_in_the_mask() {
        // 1500 px hole region: reduced crop; a 3-px hole in a 100 px image: enlarged crop
        let (w, h) = (1500, 1500);
        let hole = hole_rect(w, h, 600, 600, 700, 610);
        let crop = plan_crop(w, h, &hole).unwrap();
        let p = build_inputs(&flat(w, h, 1.0), w, h, &hole, RGB, crop).unwrap();
        assert!(p.mask.iter().any(|v| *v > 0.0));
        let (w, h) = (100, 100);
        let hole = hole_rect(w, h, 50, 50, 53, 53);
        let crop = plan_crop(w, h, &hole).unwrap();
        assert!(crop.scale() < 1.0);
        let p = build_inputs(&flat(w, h, 0.0), w, h, &hole, RGB, crop).unwrap();
        assert!(p.mask.iter().any(|v| *v > 0.0));
        assert!(p.image.iter().all(|v| (*v + 1.0).abs() < 1e-6));
    }

    #[test]
    fn inputs_reject_bad_layouts_and_translucent_context() {
        let (w, h) = (64, 64);
        let hole = hole_rect(w, h, 30, 30, 34, 34);
        let crop = plan_crop(w, h, &hole).unwrap();
        assert!(build_inputs(&[0.0; 5], w, h, &hole, RGB, crop).is_err());
        let rgba = Layout { gray: false, alpha: Some(3), channels: 4 };
        let mut d = vec![1.0f32; w * h * 4];
        assert!(build_inputs(&d, w, h, &hole, rgba, crop).is_ok());
        d[3] = 0.5;
        assert!(build_inputs(&d, w, h, &hole, rgba, crop).unwrap_err().contains("transparent"));
        let gray = Layout { gray: true, alpha: None, channels: 1 };
        let p = build_inputs(&vec![0.25f32; w * h], w, h, &hole, gray, crop).unwrap();
        assert!(p.image[..SIDE * SIDE].iter().all(|v| (*v + 0.5).abs() < 1e-5));
    }

    #[derive(Default)]
    struct Fake {
        encoded: Vec<Vec<f32>>,
        unets: Vec<(Vec<f32>, [i64; 2], Vec<i64>)>,
        decoded: Vec<Vec<f32>>,
        fail_unet_at: Option<usize>,
        cancel_after: Option<(usize, std::rc::Rc<std::cell::Cell<bool>>)>,
        bad_len: bool,
    }

    impl Backend for Fake {
        fn encode(&mut self, image: &[f32]) -> Result<Vec<f32>, String> {
            self.encoded.push(image.to_vec());
            Ok(vec![1.0; 8 * LAT * LAT])
        }

        fn unet(&mut self, latent: &[f32], t: &[i64; 2], ids: &[i64; 20]) -> Result<Vec<f32>, String> {
            self.unets.push((latent.to_vec(), *t, ids.to_vec()));
            if self.fail_unet_at == Some(self.unets.len()) {
                return Err("boom".into());
            }
            if let Some((n, flag)) = &self.cancel_after
                && self.unets.len() == *n
            {
                flag.set(true);
            }
            let n = if self.bad_len { 5 } else { 2 * 4 * LAT * LAT };
            let mut out = vec![0.0; n];
            for (i, v) in out.iter_mut().enumerate().skip(4 * LAT * LAT) {
                *v = 0.1 * (i % 3) as f32;
            }
            Ok(out)
        }

        fn decode(&mut self, latent: &[f32]) -> Result<Vec<f32>, String> {
            self.decoded.push(latent.to_vec());
            Ok(vec![0.5; 3 * SIDE * SIDE])
        }
    }

    fn prepared() -> Prepared {
        let mut mask = vec![0.0; SIDE * SIDE];
        for y in 0..64 {
            for x in 0..64 {
                mask[(100 + y) * SIDE + 200 + x] = 1.0;
            }
        }
        Prepared { image: vec![0.8; 3 * SIDE * SIDE], mask }
    }

    #[test]
    fn generate_packs_the_cfg_batch_per_the_contract() {
        let mut f = Fake::default();
        let mut msgs = Vec::new();
        let out = generate(&mut f, &prepared(), 3, STEPS, GUIDANCE, &mut |p, m| msgs.push((p, m.to_string())), &|| false).unwrap();
        assert_eq!(out.len(), 3 * SIDE * SIDE);
        assert_eq!(f.unets.len(), 19);
        let l = LAT * LAT;
        let (latent, t, ids) = &f.unets[0];
        assert_eq!(latent.len(), 2 * 9 * l);
        assert_eq!(*t, [900, 900]);
        assert_eq!(ids[..10], (10..20).collect::<Vec<i64>>()[..]);
        assert_eq!(ids[10..], (0..10).collect::<Vec<i64>>()[..]);
        assert_eq!(f.unets.last().unwrap().1, [0, 0]);
        // both batch rows hold the same 9 channels: noisy 4, mask 1, masked latent 4
        assert_eq!(latent[..9 * l], latent[9 * l..]);
        let mask = &latent[4 * l..5 * l];
        assert_eq!(mask.iter().filter(|v| **v == 1.0).count(), 64);
        assert!(mask.iter().all(|v| *v == 0.0 || *v == 1.0));
        assert!(latent[5 * l..9 * l].iter().all(|v| (*v - VAE_SCALE).abs() < 1e-6));
        // masked image: the hole is zeroed, the rest kept
        let e = &f.encoded[0];
        assert_eq!(e[100 * SIDE + 200], 0.0);
        assert_eq!(e[0], 0.8);
        // decoder gets the latent divided back by the scale
        assert_eq!(f.decoded[0].len(), 4 * l);
        assert!(msgs.iter().any(|m| m.1.contains("step 19 of 19")) && msgs.windows(2).all(|w| w[0].0 <= w[1].0));
        // same seed, same result
        let mut g = Fake::default();
        let again = generate(&mut g, &prepared(), 3, STEPS, GUIDANCE, &mut |_, _| {}, &|| false).unwrap();
        assert_eq!(out, again);
        assert_eq!(f.unets[0].0, g.unets[0].0);
    }

    #[test]
    fn generate_can_be_cancelled_between_steps() {
        let flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let mut f = Fake { cancel_after: Some((3, flag.clone())), ..Fake::default() };
        let r = generate(&mut f, &prepared(), 0, STEPS, GUIDANCE, &mut |_, _| {}, &|| flag.get());
        assert_eq!(r, Err(RunError::Cancelled));
        assert_eq!(f.unets.len(), 3);
        assert!(f.decoded.is_empty());
        let mut g = Fake::default();
        assert_eq!(generate(&mut g, &prepared(), 0, STEPS, GUIDANCE, &mut |_, _| {}, &|| true), Err(RunError::Cancelled));
        assert!(g.encoded.is_empty());
    }

    #[test]
    fn generate_reports_backend_failures_and_wrong_output_sizes() {
        let mut f = Fake { fail_unet_at: Some(2), ..Fake::default() };
        assert_eq!(generate(&mut f, &prepared(), 0, STEPS, GUIDANCE, &mut |_, _| {}, &|| false), Err(RunError::Failed("boom".into())));
        let mut g = Fake { bad_len: true, ..Fake::default() };
        let e = generate(&mut g, &prepared(), 0, STEPS, GUIDANCE, &mut |_, _| {}, &|| false).unwrap_err();
        assert!(matches!(e, RunError::Failed(m) if m.contains("UNet")));
        let bad = Prepared { image: vec![0.0; 3], mask: vec![] };
        assert!(generate(&mut Fake::default(), &bad, 0, STEPS, GUIDANCE, &mut |_, _| {}, &|| false).is_err());
    }

    fn found(name: &str, e: Elem, s: &[i64]) -> Found {
        (name.into(), e, s.to_vec())
    }

    #[test]
    fn graph_contracts_are_checked() {
        let good_in = vec![found("latent", Elem::F32, &[-1, 9, 64, 64]), found("timesteps", Elem::I64, &[-1]), found("input_ids", Elem::I64, &[2, 10])];
        let good_out = vec![found("noise", Elem::F32, &[2, 4, 64, 64])];
        assert!(check_contract("UNet", &good_in, &good_out, UNET_IN, UNET_OUT).is_ok());
        let mut bad = good_in.clone();
        bad[1].1 = Elem::F32;
        assert!(check_contract("UNet", &bad, &good_out, UNET_IN, UNET_OUT).unwrap_err().contains("timesteps"));
        let mut shape = good_in.clone();
        shape[0].2 = vec![-1, 8, 64, 64];
        assert!(check_contract("UNet", &shape, &good_out, UNET_IN, UNET_OUT).unwrap_err().contains("shape"));
        assert!(check_contract("UNet", &good_in[..2], &good_out, UNET_IN, UNET_OUT).is_err());
        let renamed = vec![found("x", Elem::F32, &[2, 4, 64, 64])];
        assert!(check_contract("UNet", &good_in, &renamed, UNET_IN, UNET_OUT).unwrap_err().contains("noise"));
        assert!(
            check_contract("VAE encoder", &[found("image", Elem::F32, &[1, 3, 512, 512])], &[found("moments", Elem::F32, &[1, 8, 64, 64])], ENC_IN, ENC_OUT)
                .is_ok()
        );
        assert!(
            check_contract("VAE decoder", &[found("latent", Elem::F32, &[1, 4, 64, 64])], &[found("image", Elem::F32, &[1, 3, 512, 512])], DEC_IN, DEC_OUT)
                .is_ok()
        );
    }

    #[test]
    fn composite_feathers_the_edge_and_leaves_everything_else_bit_identical() {
        let (w, h) = (100, 80);
        let hole = hole_rect(w, h, 40, 30, 50, 40);
        let crop = plan_crop(w, h, &hole).unwrap();
        let orig: Vec<f32> = (0..w * h * 3).map(|i| (i % 251) as f32 / 251.0).collect();
        let mut data = orig.clone();
        let out = vec![1.0f32; 3 * SIDE * SIDE];
        let changed = composite(&out, w, h, &hole, None, RGB, crop, &mut data).unwrap();
        for i in 0..w * h {
            let (x, y) = (i % w, i / w);
            let inside = hole[i];
            if inside {
                assert!(changed[i] && data[i * 3..i * 3 + 3] == [1.0; 3], "hole ({x},{y})");
            } else if !changed[i] {
                assert_eq!(data[i * 3..i * 3 + 3], orig[i * 3..i * 3 + 3], "({x},{y}) must be untouched");
            }
        }
        // band: strictly between the original and the result, only within 3 px
        let ring1 = 39 + 35 * w;
        assert!(changed[ring1]);
        let (o, n) = (orig[ring1 * 3], data[ring1 * 3]);
        assert!((n - (o * 0.25 + 0.75)).abs() < 1e-5, "{o} {n}");
        assert!(!changed[36 + 35 * w] && changed[37 + 35 * w]);
        assert_eq!(changed.iter().filter(|c| **c).count(), 16 * 16);
        // nothing is written where a selection forbids it
        let mut d2 = orig.clone();
        let allowed: Vec<bool> = (0..w * h).map(|i| i % w >= 45).collect();
        let hole2: Vec<bool> = hole.iter().zip(&allowed).map(|(a, b)| *a && *b).collect();
        let ch2 = composite(&out, w, h, &hole2, Some(&allowed), RGB, crop, &mut d2).unwrap();
        for i in 0..w * h {
            if i % w < 45 {
                assert!(!ch2[i]);
                assert_eq!(d2[i * 3..i * 3 + 3], orig[i * 3..i * 3 + 3]);
            }
        }
        assert!(composite(&out[..5], w, h, &hole, None, RGB, crop, &mut d2).is_err());
    }

    #[test]
    fn composite_keeps_alpha_and_converts_for_gray() {
        let (w, h) = (64, 64);
        let hole = hole_rect(w, h, 30, 30, 34, 34);
        let crop = plan_crop(w, h, &hole).unwrap();
        let rgba = Layout { gray: false, alpha: Some(3), channels: 4 };
        let mut d = vec![0.3f32; w * h * 4];
        composite(&vec![0.0; 3 * SIDE * SIDE], w, h, &hole, None, rgba, crop, &mut d).unwrap();
        let i = (31 * w + 31) * 4;
        assert_eq!(d[i..i + 4], [0.5, 0.5, 0.5, 0.3]);
        let gray = Layout { gray: true, alpha: None, channels: 1 };
        let mut g = vec![0.0f32; w * h];
        composite(&vec![1.0; 3 * SIDE * SIDE], w, h, &hole, None, gray, crop, &mut g).unwrap();
        assert!((g[31 * w + 31] - 1.0).abs() < 1e-5);
    }

    /// The real model on the real runtime. Needs the pinned files already installed in
    /// `TALOS_PHOTOSHOP_E2E_DIR` (a data dir holding `moebius-5bf1ef5d/` and the runtime); never
    /// downloads anything. `cargo test -p talos-photoshop-engine --lib moebius::tests::e2e -- --ignored`.
    #[test]
    #[ignore = "needs the installed Moebius model and ONNX Runtime; run by hand"]
    fn e2e_real_model_fills_a_hole() {
        let Ok(base) = std::env::var("TALOS_PHOTOSHOP_E2E_DIR") else { panic!("set TALOS_PHOTOSHOP_E2E_DIR to the data directory") };
        let base = PathBuf::from(base);
        let dir = crate::local_ai::models_dir_in(&base);
        let asset = crate::local_ai::RUNTIME_ASSET.expect("platform with a pinned runtime");
        let runtime = crate::local_ai::runtime_path_in(&base, &asset);
        for c in Component::MODELS {
            crate::local_ai::verify_model(&dir.join(file(c).unwrap().file), file(c).unwrap(), || false).expect("model verifies");
        }
        crate::local_ai::verify_runtime(&runtime, || false).expect("runtime verifies");
        let (w, h) = (512, 512);
        let data: Vec<f32> = (0..w * h * 3).map(|i| if (i / 3 % w) < 256 { 0.2 } else { 0.7 }).collect();
        let hole = hole_rect(w, h, 200, 200, 300, 300);
        let crop = plan_crop(w, h, &hole).unwrap();
        let p = build_inputs(&data, w, h, &hole, RGB, crop).unwrap();
        let out = run(&dir, &runtime, &p, &mut |f, m| eprintln!("{f:.2} {m}"), &|| false).unwrap();
        let mut res = data.clone();
        composite(&out, w, h, &hole, None, RGB, crop, &mut res).unwrap();
        assert!(res.iter().all(|v| v.is_finite()));
        assert_ne!(res[(250 * w + 250) * 3..][..3], data[(250 * w + 250) * 3..][..3]);
        unload();
    }
}
