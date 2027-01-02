//! Which of a camera's modes to use, and how large pictures of screens are.

/// The largest side that is taken from a device or asked of one.
pub const LARGEST: u32 = 16_384;

/// What a page would like. A camera takes its nearest mode. For screens it is the most.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wish {
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
}

impl Default for Wish {
    fn default() -> Self {
        Self {
            width: 640,
            height: 480,
            frame_rate: 30.0,
        }
    }
}

impl Wish {
    /// Pages choose these numbers.
    pub(crate) fn checked(self) -> Self {
        let rate = self.frame_rate;
        Self {
            width: self.width.clamp(2, LARGEST),
            height: self.height.clamp(2, LARGEST),
            frame_rate: if rate.is_nan() {
                30.0
            } else {
                rate.clamp(0.1, 240.0)
            },
        }
    }

    /// How large a picture becomes that has to fit: never larger, in the same shape, and even,
    /// as encoders want it.
    pub(crate) fn fit(&self, width: u32, height: u32) -> (u32, u32) {
        let by_width = f64::from(self.width) / f64::from(width.max(1));
        let by_height = f64::from(self.height) / f64::from(height.max(1));
        let factor = by_width.min(by_height).min(1.0);
        let side = |side: u32| ((f64::from(side) * factor).round() as u32 & !1).max(2);
        (side(width), side(height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    /// Whether pictures have to be unpacked. That takes time and they are less clear.
    pub is_packed: bool,
}

/// The place of the mode that is nearest to the wish.
pub fn nearest(modes: &[Mode], wish: Wish) -> Option<usize> {
    let far = |mode: &Mode| {
        let side = |has: u32, wants: u32| {
            let (has, wants) = (f64::from(has), f64::from(wants));
            // Too small shows, and too large only costs.
            let weight = if has < wants { 2.0 } else { 1.0 };
            weight * (has - wants).abs() / has.max(wants)
        };
        // Cameras say 29.97 or 30.
        let missing = (wish.frame_rate - mode.frame_rate - 0.5).max(0.0) / wish.frame_rate;
        let extra = (mode.frame_rate - wish.frame_rate - 0.5).max(0.0) / mode.frame_rate;
        side(mode.width, wish.width)
            + side(mode.height, wish.height)
            + 2.0 * missing
            + 0.1 * extra
            + if mode.is_packed { 0.01 } else { 0.0 }
    };
    let is_sane = |mode: &Mode| {
        (2..=LARGEST).contains(&mode.width)
            && (2..=LARGEST).contains(&mode.height)
            && mode.frame_rate > 0.0
    };
    (0..modes.len())
        .filter(|at| is_sane(&modes[*at]))
        .min_by(|a, b| far(&modes[*a]).total_cmp(&far(&modes[*b])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, frame_rate: f64, is_packed: bool) -> Mode {
        Mode {
            width,
            height,
            frame_rate,
            is_packed,
        }
    }

    /// Those of a common USB camera: only small pictures come fast without packing.
    fn usual() -> Vec<Mode> {
        vec![
            mode(640, 480, 30.0, false),
            mode(1280, 720, 10.0, false),
            mode(1920, 1080, 5.0, false),
            mode(320, 240, 30.0, false),
            mode(640, 480, 30.0, true),
            mode(1280, 720, 30.0, true),
            mode(1920, 1080, 30.0, true),
            mode(1280, 720, 60.0, true),
        ]
    }

    fn pick(width: u32, height: u32, frame_rate: f64) -> Mode {
        let modes = usual();
        let wish = Wish {
            width,
            height,
            frame_rate,
        };
        modes[nearest(&modes, wish.checked()).unwrap()]
    }

    #[test]
    fn modes() {
        assert_eq!(pick(640, 480, 30.0), mode(640, 480, 30.0, false));
        assert_eq!(pick(1280, 720, 30.0), mode(1280, 720, 30.0, true));
        assert_eq!(pick(1280, 720, 60.0), mode(1280, 720, 60.0, true));
        assert_eq!(pick(1280, 720, 10.0), mode(1280, 720, 10.0, false));
        assert_eq!(pick(10_000, 10_000, 30.0), mode(1920, 1080, 30.0, true));
        assert_eq!(pick(0, 0, f64::NAN), mode(320, 240, 30.0, false));
        assert_eq!(pick(1200, 700, 1e9), mode(1280, 720, 60.0, true));
        assert_eq!(nearest(&[], Wish::default()), None);
        let broken = [mode(0, 480, 30.0, false), mode(640, 480, 0.0, false)];
        assert_eq!(nearest(&broken, Wish::default()), None);
    }

    #[test]
    fn fits() {
        let wish = |width, height| Wish {
            width,
            height,
            frame_rate: 30.0,
        };
        assert_eq!(wish(1280, 720).fit(2560, 1440), (1280, 720));
        assert_eq!(wish(1280, 720).fit(1000, 2000), (360, 720));
        assert_eq!(wish(1280, 720).fit(301, 201), (300, 200));
        assert_eq!(wish(1280, 720).fit(1, 1), (2, 2));
        assert_eq!(wish(2, 2).fit(4000, 10), (2, 2));
    }
}
