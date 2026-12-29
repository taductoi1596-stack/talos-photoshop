#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The complete import: native document mapping, or the preview fallback.
    if talos_photoshop_affinity::is_affinity(data) {
        let _ = talos_photoshop_io::import("fuzz.af", data);
    }
});
