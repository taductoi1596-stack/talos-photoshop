#![no_main]

use libfuzzer_sys::fuzz_target;

// The whole native reader (archive, object stream, model) and the preview, on arbitrary bytes.
fuzz_target!(|data: &[u8]| {
    let _ = talos_photoshop_affinity::container::header(data);
    let _ = talos_photoshop_affinity::preview(data);
    let _ = talos_photoshop_affinity::read(data, talos_photoshop_affinity::Limits { max_entry: 16 << 20, max_total: 64 << 20, max_pixel_bytes: 64 << 20 });
});
