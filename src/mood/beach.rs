//! The beach of the page for somebody new. It stays for the tabs after it, until they ask for
//! something else: one world that turns into another by itself feels strange.

use super::look::*;

/// The same as in `SCENES` in src/welcome/scene.js.
pub fn look(is_night: bool) -> Look {
    let (colors, numbers): ([u32; 8], &[(usize, f32)]) = if is_night {
        (
            [0x0b1030, 0x3a4470, 0xf6efd9, 0x3c5074, 0x0b2038, 0x2b5570, 0x5b5660, 0x26304f],
            &[(COVER, 0.18), (STARS, 1.0), (SUN_SIZE, 0.03), (SWELL, 0.35), (GLOW, 0.6), (MIST, 0.25), (SUN_X, 0.14), (SUN_Y, 0.84), (MOON, 1.0)],
        )
    } else {
        (
            [0x5b87b8, 0xffd2ae, 0xffe2b0, 0xffe9dc, 0x2c6279, 0x7fb9bb, 0xe6c299, 0x596f8c],
            &[(COVER, 0.42), (SUN_SIZE, 0.035), (SWELL, 0.45), (GLOW, 0.95), (MIST, 0.35), (SUN_X, 0.1), (SUN_Y, 0.47), (RAYS, 0.4)],
        )
    };
    let mut look = Look([0.0; NUMBERS]);
    for (at, color) in [HIGH, LOW, SUN, CLOUD, DEEP, SHALLOW, SAND, HILLS].into_iter().zip(colors) {
        look.set_rgb(at, [16, 8, 0].map(|shift| (color >> shift & 0xff) as f32 / 255.0));
    }
    for (at, number) in numbers {
        look.0[*at] = *number;
    }
    look
}

/// What the browser takes its colours from: the sea, as the page has words on it in that colour.
pub fn colours(look: &Look) -> Look {
    let mut sea = *look;
    sea.set_rgb(HIGH, look.rgb(DEEP));
    sea.set_rgb(LOW, look.rgb(SHALLOW));
    sea.set_rgb(SUN, look.rgb(SHALLOW));
    sea
}

/// As in `usual` in src/welcome/page.js.
pub fn is_night(hour: u32) -> bool {
    !(7..19).contains(&hour)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Otherwise the first tab is another place than the page before it.
    #[test]
    fn is_the_one_of_the_welcome() {
        let script = include_str!("../welcome/scene.js");
        for (name, is_night) in [("morning", false), ("night", true)] {
            let (_, scene) = script.split_once(&format!("  {name}: {{")).unwrap();
            let scene = scene.split_once('}').unwrap().0;
            let mut all = Look([0.0; NUMBERS]);
            for (name, value) in scene.split(',').filter_map(|one| one.trim().split_once(": ")) {
                let at = match name {
                    "high" => HIGH, "low" => LOW, "sun" => SUN, "cloud" => CLOUD, "deep" => DEEP, "shallow" => SHALLOW,
                    "sand" => SAND, "hills" => HILLS, "cover" => COVER, "stars" => STARS, "size" => SUN_SIZE, "swell" => SWELL,
                    "glow" => GLOW, "mist" => MIST, "x" => SUN_X, "y" => SUN_Y, "rays" => RAYS, "moon" => MOON,
                    other => panic!("{other}"),
                };
                match value.strip_prefix("\"#") {
                    Some(color) => {
                        let color = u32::from_str_radix(color.trim_end_matches('"'), 16).unwrap();
                        all.set_rgb(at, [16, 8, 0].map(|shift| (color >> shift & 0xff) as f32 / 255.0));
                    }
                    None => all.0[at] = value.parse().unwrap(),
                }
            }
            assert_eq!(all, look(is_night), "{name}");
        }
    }
}
