//! Decode package art once, off the UI thread. No URL handlers, web content or remote fonts.
use super::*;
use egui::{ColorImage, TextureHandle};
use talos_photoshop_plugins::uxp::Package;

/// Large panel logos often have a print-sized transparent canvas. Box-filter
/// non-interlaced rows in alpha-weighted space with a single row of accumulators.
fn logo(bytes: &[u8]) -> Option<ColorImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 16 * 1024 * 1024 });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let (w, h) = (info.width as usize, info.height as usize);
    if info.interlaced || w == 0 || h == 0 || w.max(h) > 16384 || w.checked_mul(h)? > 40 * 1024 * 1024 {
        return None;
    }
    let scale = w.max(h).div_ceil(1024);
    let width = w.div_ceil(scale);
    let height = h.div_ceil(scale);
    let (kind, png::BitDepth::Eight) = reader.output_color_type() else { return None };
    let channels = kind.samples();
    let mut sums = vec![[0u32; 5]; width];
    let mut pixels = Vec::with_capacity(width.checked_mul(height)?.checked_mul(4)?);
    for y in 0..h {
        let row = reader.next_row().ok()??;
        if row.data().len() != w.checked_mul(channels)? {
            return None;
        }
        for (group, acc) in row.data().chunks(channels * scale).zip(&mut sums) {
            for p in group.chunks_exact(channels) {
                let (r, g, b, a) = match p {
                    [v] => (*v, *v, *v, 255),
                    [v, a] => (*v, *v, *v, *a),
                    [r, g, b] => (*r, *g, *b, 255),
                    [r, g, b, a] => (*r, *g, *b, *a),
                    _ => return None,
                };
                // Each bin has at most 16 × 16 samples with components <= 255.
                let alpha = u32::from(a);
                for (dst, v) in acc.iter_mut().zip([u32::from(r) * alpha, u32::from(g) * alpha, u32::from(b) * alpha, alpha, 1]) {
                    *dst += v;
                }
            }
        }
        if (y + 1) % scale == 0 || y + 1 == h {
            for [r, g, b, alpha, n] in &sums {
                let channel = |v: &u32| v.checked_div(*alpha).unwrap_or_default() as u8;
                pixels.extend_from_slice(&[channel(r), channel(g), channel(b), alpha.checked_div(*n)? as u8]);
            }
            sums.fill([0; 5]);
        }
    }
    reader.finish().ok()?;
    Some(ColorImage::from_rgba_unmultiplied([width, height], &pixels))
}

fn raster(bytes: Vec<u8>) -> Option<ColorImage> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(28) == Some(&0) {
        return logo(&bytes);
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP | image::ImageFormat::Gif | image::ImageFormat::Bmp)
    ) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(6144);
    limits.max_image_height = Some(6144);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgba = if img.width().max(img.height()) > 1024 { img.thumbnail(1024, 1024).to_rgba8() } else { img.to_rgba8() };
    if rgba.width() == 0 || rgba.height() == 0 {
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

fn svg(src: &str) -> Option<ColorImage> {
    if src.len() > 32768 {
        return None;
    }
    let lower = src.to_ascii_lowercase();
    if !lower.trim_start().starts_with("<svg")
        || ["href", "<!", "<?", "<image", "<text", "<foreign", "<script", "<use", "<filter", "<pattern", "<mask", "url(", "@import", "&"]
            .iter()
            .any(|k| lower.contains(k))
        || lower.matches('<').count() > 256
    {
        return None;
    }
    egui_extras::image::load_svg_bytes_with_size(
        src.as_bytes(),
        egui::load::SizeHint::Size { width: 128, height: 128, maintain_aspect_ratio: true },
        &Default::default(),
    )
    .ok()
}
fn load(pkg: &Package, src: &str) -> Option<ColorImage> {
    if src.starts_with("<svg") {
        return svg(src);
    }
    let ext = src.rsplit_once('.')?.1.to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg") {
        return None;
    }
    let bytes = pkg.artwork(src).ok()?;
    if ext == "svg" { svg(std::str::from_utf8(&bytes).ok()?) } else { raster(bytes) }
}
type Artwork = (String, Option<ColorImage>);
pub(super) struct Art {
    cache: BTreeMap<String, Option<TextureHandle>>,
    pending: usize,
    request: SyncSender<String>,
    receive: Receiver<Artwork>,
}
impl Art {
    pub fn open(panel: &Panel) -> Result<Self, String> {
        let root = panel.root.clone();
        let (req, inbox) = mpsc::sync_channel::<String>(128);
        let (sender, receive) = mpsc::sync_channel(4);
        std::thread::Builder::new()
            .name("uxp-artwork".into())
            .spawn(move || {
                let pkg = Package::open(&root).ok();
                let mut pixels = 6 * 1024 * 1024usize;
                for src in inbox {
                    let img = pkg.as_ref().filter(|_| pixels > 0).and_then(|p| load(p, &src)).filter(|im| im.pixels.len() <= pixels);
                    if let Some(ref v) = img {
                        pixels = pixels.saturating_sub(v.pixels.len())
                    }
                    if sender.send((src, img)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { cache: BTreeMap::new(), pending: 0, request: req, receive })
    }
    pub fn get(&self, src: &str) -> Option<&TextureHandle> {
        self.cache.get(src).and_then(Option::as_ref)
    }
    pub fn queue(&mut self, src: &str) {
        if src.is_empty() || self.cache.len() >= 128 || self.cache.contains_key(src) {
            return;
        }
        if self.request.try_send(src.to_owned()).is_ok() {
            self.cache.insert(src.to_owned(), None);
            self.pending += 1;
        }
    }
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while self.pending > 0 {
            match self.receive.try_recv() {
                Ok((src, bitmap)) => {
                    self.pending -= 1;
                    if let Some(img) = bitmap {
                        self.cache.insert(src, Some(ctx.load_texture("uxp-artwork", img, egui::TextureOptions::LINEAR)));
                        changed = true;
                    }
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(40));
                    break;
                }
                Err(_) => {
                    self.pending = 0;
                    break;
                }
            }
        }
        changed
    }
    pub fn failures(&self) -> usize {
        self.cache.values().filter(|v| v.is_none()).count().saturating_sub(self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wide_transparent_png_is_filtered_in_bounded_rows() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 11768, 13);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 0, 0, 255, 0, 0, 255, 0].repeat(11768 * 13 / 2)).unwrap();
        }
        let image = raster(bytes.clone()).unwrap();
        assert_eq!(image.size, [981, 2]);
        assert_eq!(image.pixels[0], egui::Color32::from_rgba_unmultiplied(255, 0, 0, 127));
        bytes.truncate(bytes.len() / 2);
        assert!(raster(bytes).is_none());
    }

    #[test]
    #[ignore = "opt-in local panel artwork check, set PHOTOCRAFT_TEST_UXP_ART to an unpacked panel"]
    fn local_artwork() {
        let dir = std::env::var_os("PHOTOCRAFT_TEST_UXP_ART").unwrap();
        let pkg = Package::open(std::path::Path::new(&dir)).unwrap();
        let list = std::env::var("PHOTOCRAFT_TEST_UXP_IMAGES").unwrap();
        for name in list.lines() {
            let result = load(&pkg, name).unwrap_or_else(|| panic!("Failed to decode {name}"));
            assert!(result.width() > 0 && result.height() > 0 && result.width().max(result.height()) <= 1024);
            println!("image {} x {}", result.width(), result.height());
        }
    }

    #[test]
    fn only_static_bounded_svg_and_valid_rasters() {
        assert!(raster(vec![0; 12]).is_none());
        assert!(svg("<svg><image href='https://example.test' /></svg>").is_none());
        assert!(svg("<svg><use href='#ref'/></svg>").is_none());
        let icon = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8" viewBox="0 0 16 8"><rect width="16" height="8" fill="blue"/></svg>"#;
        let im = svg(icon).unwrap();
        assert_eq!(im.size, [128, 64]);
        assert_eq!(im.pixels[0], egui::Color32::BLUE);
    }
}
