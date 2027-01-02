//! Reproducible 24 MP stress case for partial and full opacity deep knockouts.
use std::time::Instant;
use talos_photoshop_color::{ColorMode, SampleType};
use talos_photoshop_doc::{Document, Knockout, Layer};
use talos_photoshop_geom::Size;

fn main() -> Result<(), String> {
    let mut d = Document::new("knockout", Size::new(6000, 4000), ColorMode::Rgb, SampleType::U16);
    for (name, c) in [("base", [0.75, 0.35, 0.2, 1.]), ("knockout", [0.1, 0.9, 0.2, 0.6])] {
        let mut l = Layer::raster(name, d.pixel_format());
        l.surface_mut().ok_or("missing pixels")?.fill_rect(d.bounds(), &talos_photoshop_raster::from_rgba(&d.pixel_format(), c));
        d.layers.push(l);
    }
    for opacity in [1.0, 0.5] {
        let l = d.layers.last_mut().ok_or("missing layer")?;
        l.advanced.knockout = Knockout::Deep;
        l.fill_opacity = 0.4;
        l.opacity = opacity;
        let mut times = Vec::new();
        for run in 0..6 {
            let t = Instant::now();
            let image = talos_photoshop_compose::render_tiled(&d, d.bounds(), 256);
            std::hint::black_box(&image);
            let ms = t.elapsed().as_millis();
            if run > 0 {
                times.push(ms)
            }
            if run == 0 {
                println!("opacity={opacity} sample={:?}", image.px.first());
            }
        }
        times.sort_unstable();
        println!("24 MP opacity={opacity} median_ms={} times={times:?}", times.get(2).ok_or("missing measurement")?);
    }
    Ok(())
}
