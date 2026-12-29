//! Windows `WM_POINTER` / `POINTER_PEN_INFO` → [`Sample`]s.
//! Pure (no Win32 API calls), so it is tested on every platform; platform event hooks feed raw
//! structs here.
//!
//! Windows pointer events report:
//! - `pressure`: 0..1024 (scaled to 0.0..1.0; 0 while hovering)
//! - `tilt_x`, `tilt_y`: -90..90 degrees (clamped to -90.0..90.0, W3C convention)
//! - `rotation`: 0..359 degrees (or 0..3590 tenths of a degree on some drivers, mapped to 0.0..360.0)
//! - `eraser`: detected via `PEN_FLAG_INVERTED`, `PEN_FLAG_ERASER`, `POINTER_FLAG_INVERTED`, `POINTER_FLAG_ERASER`.
//!
//! Lifting the tip sets pressure to 0 and keeps the sample during the stroke's end, and moving
//! out of range yields `Update::Set(None)`.

use crate::{Sample, Update};

/// `PEN_FLAGS` values from Windows SDK `winuser.h`.
pub mod pen_flags {
    pub const NONE: u32 = 0x0000_0000;
    pub const BARREL: u32 = 0x0000_0001;
    pub const INVERTED: u32 = 0x0000_0002;
    pub const ERASER: u32 = 0x0000_0004;
}

/// `PEN_MASK` values from Windows SDK `winuser.h`.
pub mod pen_mask {
    pub const NONE: u32 = 0x0000_0000;
    pub const PRESSURE: u32 = 0x0000_0001;
    pub const ROTATION: u32 = 0x0000_0002;
    pub const TILT_X: u32 = 0x0000_0004;
    pub const TILT_Y: u32 = 0x0000_0008;
}

/// `POINTER_FLAGS` values from Windows SDK `winuser.h`.
pub mod pointer_flags {
    pub const NONE: u32 = 0x0000_0000;
    pub const NEW: u32 = 0x0000_0001;
    pub const INRANGE: u32 = 0x0000_0002;
    pub const INCONTACT: u32 = 0x0000_0004;
    pub const FIRSTBUTTON: u32 = 0x0000_0010;
    pub const SECONDBUTTON: u32 = 0x0000_0020;
    pub const THIRDBUTTON: u32 = 0x0000_0040;
    pub const FOURTHBUTTON: u32 = 0x0000_0080;
    pub const FIFTHBUTTON: u32 = 0x0000_0100;
    pub const PRIMARY: u32 = 0x0000_2000;
    pub const CONFIDENCE: u32 = 0x0000_4000;
    pub const CANCELED: u32 = 0x0000_8000;
    pub const DOWN: u32 = 0x0001_0000;
    pub const UPDATE: u32 = 0x0002_0000;
    pub const UP: u32 = 0x0004_0000;
    pub const WHEEL: u32 = 0x0008_0000;
    pub const HWHEEL: u32 = 0x0010_0000;
    pub const CAPTURECHANGED: u32 = 0x0020_0000;
    pub const HASTRANSFORM: u32 = 0x0040_0000;

    /// Common driver flags for inverted tool / eraser end.
    pub const INVERTED: u32 = 0x0000_0400;
    pub const ERASER: u32 = 0x0000_0800;
}

/// Raw Windows pen pointer reading.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawPenInfo {
    /// Combination of [`pointer_flags`].
    pub pointer_flags: u32,
    /// Combination of [`pen_flags`].
    pub pen_flags: u32,
    /// Combination of [`pen_mask`].
    pub pen_mask: u32,
    /// Pressure in 0..1024 (Windows standard range).
    pub pressure: u32,
    /// Rotation in 0..359 (degrees) or 0..3590 (tenths of a degree).
    pub rotation: u32,
    /// Tilt X in -90..90 degrees.
    pub tilt_x: i32,
    /// Tilt Y in -90..90 degrees.
    pub tilt_y: i32,
}

impl RawPenInfo {
    /// New pen info with standard touch/pen contact parameters.
    pub fn new(pressure: u32, tilt_x: i32, tilt_y: i32, rotation: u32, in_contact: bool) -> Self {
        let mut pointer_flags = pointer_flags::INRANGE;
        let mut pen_mask = pen_mask::NONE;
        if in_contact {
            pointer_flags |= pointer_flags::INCONTACT | pointer_flags::UPDATE;
        }
        if pressure > 0 {
            pen_mask |= pen_mask::PRESSURE;
        }
        if tilt_x != 0 {
            pen_mask |= pen_mask::TILT_X;
        }
        if tilt_y != 0 {
            pen_mask |= pen_mask::TILT_Y;
        }
        if rotation > 0 {
            pen_mask |= pen_mask::ROTATION;
        }
        Self {
            pointer_flags,
            pen_flags: pen_flags::NONE,
            pen_mask,
            pressure,
            rotation,
            tilt_x,
            tilt_y,
        }
    }
}

/// Pen state across Windows pointer events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Whether the eraser end is active.
    pub eraser: bool,
    /// Whether the pen is currently in proximity (hovering or touching).
    pub in_range: bool,
    /// Whether the pen is currently touching the surface.
    pub in_contact: bool,
}

impl State {
    /// Create initial state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Process one raw Windows pen event.
    pub fn handle(&mut self, info: &RawPenInfo) -> Update {
        let is_in_range = (info.pointer_flags & pointer_flags::INRANGE) != 0;
        let is_in_contact = (info.pointer_flags & pointer_flags::INCONTACT) != 0;
        let is_up = (info.pointer_flags & pointer_flags::UP) != 0;
        let is_down = (info.pointer_flags & pointer_flags::DOWN) != 0;
        let is_canceled = (info.pointer_flags & pointer_flags::CANCELED) != 0;

        // If explicitly out of range or canceled, notify that pen input stopped.
        if (!is_in_range && !is_in_contact) || is_canceled {
            self.in_range = false;
            self.in_contact = false;
            self.eraser = false;
            return Update::Set(None);
        }

        // Detect eraser end from pen flags or driver pointer flags.
        let is_eraser = (info.pen_flags & (pen_flags::INVERTED | pen_flags::ERASER)) != 0
            || (info.pointer_flags & (pointer_flags::INVERTED | pointer_flags::ERASER)) != 0;

        self.eraser = is_eraser;
        self.in_range = is_in_range;
        self.in_contact = (is_in_contact || is_down) && !is_up;

        // Pressure mapping: 0 while lifting or hovering.
        let pressure = if is_up || (!self.in_contact && info.pressure == 0) {
            0.0
        } else if (info.pen_mask & pen_mask::PRESSURE) != 0 || info.pressure > 0 {
            (info.pressure as f32 / 1024.0).clamp(0.0, 1.0)
        } else if self.in_contact {
            1.0
        } else {
            0.0
        };

        // Tilt mapping: degrees clamped to [-90.0, 90.0].
        let tilt_x = (info.tilt_x as f32).clamp(-90.0, 90.0);
        let tilt_y = (info.tilt_y as f32).clamp(-90.0, 90.0);

        // Rotation mapping: 0..359 degrees or 0..3590 tenths of a degree.
        let rotation = if info.rotation > 360 && info.rotation <= 3600 {
            (info.rotation as f32 / 10.0).rem_euclid(360.0)
        } else {
            (info.rotation as f32).rem_euclid(360.0)
        };

        let sample = Sample {
            pressure,
            tilt_x,
            tilt_y,
            rotation,
            eraser: self.eraser,
        }
        .sanitized();

        Update::Set(Some(sample))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_event_reports_zero_pressure_with_tilt_and_rotation() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::UPDATE,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::TILT_X | pen_mask::TILT_Y | pen_mask::ROTATION,
            pressure: 0,
            rotation: 45,
            tilt_x: 20,
            tilt_y: -15,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.0,
                tilt_x: 20.0,
                tilt_y: -15.0,
                rotation: 45.0,
                eraser: false,
            }))
        );
        assert!(state.in_range);
        assert!(!state.in_contact);
        assert!(!state.eraser);
    }

    #[test]
    fn contact_down_maps_pressure_accurately() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::INCONTACT | pointer_flags::DOWN,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::PRESSURE | pen_mask::TILT_X | pen_mask::TILT_Y,
            pressure: 512,
            rotation: 0,
            tilt_x: 35,
            tilt_y: 10,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.5,
                tilt_x: 35.0,
                tilt_y: 10.0,
                rotation: 0.0,
                eraser: false,
            }))
        );
        assert!(state.in_contact);
    }

    #[test]
    fn eraser_end_detected_from_pen_flags() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::INCONTACT,
            pen_flags: pen_flags::INVERTED | pen_flags::ERASER,
            pen_mask: pen_mask::PRESSURE,
            pressure: 1024,
            rotation: 180,
            tilt_x: 0,
            tilt_y: 0,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 1.0,
                tilt_x: 0.0,
                tilt_y: 0.0,
                rotation: 180.0,
                eraser: true,
            }))
        );
        assert!(state.eraser);
    }

    #[test]
    fn eraser_end_detected_from_pointer_flags() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::INCONTACT | pointer_flags::ERASER,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::PRESSURE,
            pressure: 256,
            rotation: 0,
            tilt_x: 0,
            tilt_y: 0,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.25,
                tilt_x: 0.0,
                tilt_y: 0.0,
                rotation: 0.0,
                eraser: true,
            }))
        );
        assert!(state.eraser);
    }

    #[test]
    fn barrel_button_does_not_override_eraser_or_pressure() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::INCONTACT | pointer_flags::SECONDBUTTON,
            pen_flags: pen_flags::BARREL,
            pen_mask: pen_mask::PRESSURE,
            pressure: 768,
            rotation: 90,
            tilt_x: -10,
            tilt_y: 15,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.75,
                tilt_x: -10.0,
                tilt_y: 15.0,
                rotation: 90.0,
                eraser: false,
            }))
        );
        assert!(!state.eraser);
    }

    #[test]
    fn tenths_of_degree_rotation_normalized() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::ROTATION,
            pressure: 0,
            rotation: 2700, // 270.0 degrees
            tilt_x: 0,
            tilt_y: 0,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.0,
                tilt_x: 0.0,
                tilt_y: 0.0,
                rotation: 270.0,
                eraser: false,
            }))
        );
    }

    #[test]
    fn out_of_range_clears_sample() {
        let mut state = State::new();
        state.in_range = true;
        state.in_contact = true;
        state.eraser = true;

        let info = RawPenInfo {
            pointer_flags: pointer_flags::NONE,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::NONE,
            pressure: 0,
            rotation: 0,
            tilt_x: 0,
            tilt_y: 0,
        };
        let update = state.handle(&info);
        assert_eq!(update, Update::Set(None));
        assert!(!state.in_range);
        assert!(!state.in_contact);
        assert!(!state.eraser);
    }

    #[test]
    fn up_event_keeps_sample_with_zero_pressure() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::UP,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::TILT_X | pen_mask::TILT_Y | pen_mask::ROTATION,
            pressure: 512, // driver might still report last pressure
            rotation: 60,
            tilt_x: 12,
            tilt_y: -8,
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 0.0,
                tilt_x: 12.0,
                tilt_y: -8.0,
                rotation: 60.0,
                eraser: false,
            }))
        );
        assert!(!state.in_contact);
    }

    #[test]
    fn extreme_tilt_clamped_to_90_degrees() {
        let mut state = State::new();
        let info = RawPenInfo {
            pointer_flags: pointer_flags::INRANGE | pointer_flags::INCONTACT,
            pen_flags: pen_flags::NONE,
            pen_mask: pen_mask::TILT_X | pen_mask::TILT_Y,
            pressure: 1024,
            rotation: 0,
            tilt_x: 120,  // exceeds 90
            tilt_y: -110, // exceeds -90
        };
        let update = state.handle(&info);
        assert_eq!(
            update,
            Update::Set(Some(Sample {
                pressure: 1.0,
                tilt_x: 90.0,
                tilt_y: -90.0,
                rotation: 0.0,
                eraser: false,
            }))
        );
    }
}

