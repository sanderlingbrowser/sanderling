//! Reads scanned maps that say where they lie (GeoTIFF), as the U.S. Geological Survey gives them
//! out, and straightens them for a web map's projection.

use std::f64::consts::PI;

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::find::Bounds;

/// Sheets have 30,000 points on a side at most.
const LARGEST: u32 = 40_000;
/// A row of them is unpacked at a time.
const LARGEST_TILE: u32 = 1024;

/// Where a place is on the paper's own flat ground, in metres or degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Degrees,
    WebMercator,
    Polyconic,
    TransverseMercator,
}

#[derive(Clone, Copy, Debug)]
struct Projection {
    kind: Kind,
    /// The Earth as it was measured then: half its width, and how much it is squeezed.
    radius: f64,
    squeezed: f64,
    /// Whether places are those of the survey of 1927, which are up to 200 metres off today's.
    is_1927: bool,
    longitude: f64,
    latitude: f64,
    scale: f64,
    east: f64,
    north: f64,
}

impl Projection {
    /// From degrees as they are used today.
    fn place(&self, longitude: f64, latitude: f64) -> (f64, f64) {
        let (longitude, latitude) = match self.is_1927 {
            true => to_1927(longitude, latitude),
            false => (longitude, latitude),
        };
        let (a, e2) = (self.radius, self.squeezed * (2. - self.squeezed));
        let phi = latitude.to_radians();
        let along = (longitude - self.longitude).to_radians();
        let n = a / (1. - e2 * phi.sin().powi(2)).sqrt();
        let m = meridian(a, e2, phi) - meridian(a, e2, self.latitude.to_radians());
        match self.kind {
            Kind::Degrees => (longitude, latitude),
            Kind::WebMercator => (
                longitude.to_radians() * 6_378_137.,
                (PI / 4. + phi / 2.).tan().ln() * 6_378_137.,
            ),
            Kind::Polyconic => {
                if phi.abs() < 1e-9 {
                    return (a * along + self.east, m + self.north);
                }
                let turn = along * phi.sin();
                let cone = n / phi.tan();
                (
                    cone * turn.sin() + self.east,
                    m + cone * (1. - turn.cos()) + self.north,
                )
            }
            Kind::TransverseMercator => {
                let second = e2 / (1. - e2);
                let t = phi.tan().powi(2);
                let c = second * phi.cos().powi(2);
                let w = along * phi.cos();
                let x = w
                    + (1. - t + c) * w.powi(3) / 6.
                    + (5. - 18. * t + t * t + 72. * c - 58. * second) * w.powi(5) / 120.;
                let y = w * w / 2.
                    + (5. - t + 9. * c + 4. * c * c) * w.powi(4) / 24.
                    + (61. - 58. * t + t * t + 600. * c - 330. * second) * w.powi(6) / 720.;
                (
                    self.scale * n * x + self.east,
                    self.scale * (m + n * phi.tan() * y) + self.north,
                )
            }
        }
    }
}

/// How far it is from the equator along a meridian.
fn meridian(a: f64, e2: f64, phi: f64) -> f64 {
    let (e4, e6) = (e2 * e2, e2 * e2 * e2);
    a * ((1. - e2 / 4. - 3. * e4 / 64. - 5. * e6 / 256.) * phi
        - (3. * e2 / 8. + 3. * e4 / 32. + 45. * e6 / 1024.) * (2. * phi).sin()
        + (15. * e4 / 256. + 45. * e6 / 1024.) * (4. * phi).sin()
        - 35. * e6 / 3072. * (6. * phi).sin())
}

/// From today's degrees to those of 1927 in the contiguous United States, right to about 10 metres
/// (Molodensky's shorter formulas with the mean shift).
fn to_1927(longitude: f64, latitude: f64) -> (f64, f64) {
    let (a, f) = (6_378_137., 1. / 298.257_223_563);
    let (da, df) = (69.4, 1. / 294.978_698_2 - f);
    let (dx, dy, dz) = (8., -160., -176.);
    let e2 = f * (2. - f);
    let (phi, lambda) = (latitude.to_radians(), longitude.to_radians());
    let (sin, cos) = phi.sin_cos();
    let w = 1. - e2 * sin * sin;
    let (n, m) = (a / w.sqrt(), a * (1. - e2) / w.powf(1.5));
    let north = (-dx * sin * lambda.cos() - dy * sin * lambda.sin()
        + dz * cos
        + (a * df + f * da) * (2. * phi).sin())
        / m;
    let east = (-dx * lambda.sin() + dy * lambda.cos()) / (n * cos);
    (longitude + east.to_degrees(), latitude + north.to_degrees())
}

/// A scanned map.
pub struct Scan<'a> {
    bytes: &'a [u8],
    width: u32,
    height: u32,
    tile: (u32, u32),
    /// Where the bytes of each tile begin, and how many there are.
    tiles: Vec<(usize, usize)>,
    /// What all tiles have in common, a JPEG of its own without a picture.
    tables: &'a [u8],
    projection: Projection,
    corner: (f64, f64),
    pixel: (f64, f64),
}

/// The fields of a TIFF.
struct Fields<'a> {
    bytes: &'a [u8],
    is_big: bool,
    list: Vec<(u16, u16, usize, usize)>,
}

impl<'a> Fields<'a> {
    fn new(bytes: &'a [u8]) -> Option<Self> {
        let is_big = match bytes.get(..4)? {
            b"II*\0" => false,
            b"MM\0*" => true,
            _ => return None,
        };
        let mut fields = Self {
            bytes,
            is_big,
            list: Vec::new(),
        };
        let start = fields.long(4)? as usize;
        for n in 0..fields.short(start)? as usize {
            let at = start.checked_add(2 + n * 12)?;
            let (tag, kind) = (fields.short(at)?, fields.short(at + 2)?);
            let count = fields.long(at + 4)? as usize;
            let size: usize = match kind {
                1 | 2 | 6 | 7 => 1,
                3 => 2,
                4 => 4,
                5 | 12 => 8,
                _ => continue,
            };
            let place = match count.checked_mul(size)? {
                0..=4 => at + 8,
                _ => fields.long(at + 8)? as usize,
            };
            fields.list.push((tag, kind, count, place));
        }
        Some(fields)
    }

    fn part<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        let mut part: [u8; N] = self.bytes.get(at..at.checked_add(N)?)?.try_into().ok()?;
        if self.is_big {
            part.reverse();
        }
        Some(part)
    }

    fn short(&self, at: usize) -> Option<u16> {
        self.part(at).map(u16::from_le_bytes)
    }

    fn long(&self, at: usize) -> Option<u32> {
        self.part(at).map(u32::from_le_bytes)
    }

    fn numbers(&self, tag: u16) -> Option<Vec<f64>> {
        let (_, kind, count, place) = *self.list.iter().find(|field| field.0 == tag)?;
        // As many as there can be.
        if count > self.bytes.len() {
            return None;
        }
        (0..count)
            .map(|n| match kind {
                3 => self.short(place + n * 2).map(f64::from),
                4 => self.long(place + n * 4).map(f64::from),
                12 => self.part(place + n * 8).map(f64::from_le_bytes),
                _ => None,
            })
            .collect()
    }

    fn number(&self, tag: u16) -> Option<f64> {
        self.numbers(tag)?.first().copied()
    }

    fn raw(&self, tag: u16) -> Option<&'a [u8]> {
        let (_, _, count, place) = *self.list.iter().find(|field| field.0 == tag)?;
        self.bytes.get(place..place.checked_add(count)?)
    }
}

fn projection(fields: &Fields) -> Option<Projection> {
    let keys = fields.numbers(34735)?;
    let doubles = fields.numbers(34736).unwrap_or_default();
    let key = |name: u16| {
        let found = keys.as_chunks::<4>().0.iter().skip(1);
        let [_, place, _, value] = *found
            .copied()
            .collect::<Vec<_>>()
            .iter()
            .find(|key| key[0] == name as f64)?;
        match place as u16 {
            0 => Some(value),
            34736 => doubles.get(value as usize).copied(),
            _ => None,
        }
    };
    let survey = key(2048).unwrap_or(0.) as u32;
    let code = key(3072).unwrap_or(0.) as u32;
    let mut projection = Projection {
        kind: Kind::Degrees,
        radius: 6_378_137.,
        squeezed: 1. / 298.257_222_101,
        is_1927: survey == 4267,
        longitude: key(3080).or_else(|| key(3088)).unwrap_or(0.),
        latitude: key(3081).or_else(|| key(3089)).unwrap_or(0.),
        scale: key(3092).unwrap_or(1.),
        east: key(3082).unwrap_or(0.),
        north: key(3083).unwrap_or(0.),
    };
    let mut zone = |zone: u32| {
        projection.kind = Kind::TransverseMercator;
        projection.longitude = zone as f64 * 6. - 183.;
        (projection.latitude, projection.scale) = (0., 0.9996);
        (projection.east, projection.north) = (500_000., 0.);
    };
    match (key(1024)? as u32, code) {
        (2, _) => {}
        (1, 3857 | 900_913) => projection.kind = Kind::WebMercator,
        (1, 26701..=26722) => {
            zone(code - 26700);
            projection.is_1927 = true;
        }
        (1, 26901..=26923) => zone(code - 26900),
        (1, 32601..=32660) => zone(code - 32600),
        (1, 0 | 32767) => {
            projection.kind = match key(3075)? as u32 {
                1 => Kind::TransverseMercator,
                22 => Kind::Polyconic,
                _ => return None,
            }
        }
        _ => return None,
    }
    if projection.is_1927 {
        (projection.radius, projection.squeezed) = (6_378_206.4, 1. / 294.978_698_2);
    }
    if let (Some(radius), Some(squeezed)) = (key(2057), key(2059))
        && radius > 6e6
        && squeezed > 100.
    {
        (projection.radius, projection.squeezed) = (radius, 1. / squeezed);
    }
    Some(projection)
}

impl<'a> Scan<'a> {
    /// None if it does not say where it lies, or in a way that is not known here.
    pub fn read(bytes: &'a [u8]) -> Option<Self> {
        let fields = Fields::new(bytes)?;
        let size = |tag| fields.number(tag).map(|size| size as u32);
        let (width, height) = (size(256)?, size(257)?);
        let tile = (size(322)?, size(323)?);
        let fits = |size: u32, largest: u32| (16..=largest).contains(&size);
        let is_known = fields.number(259) == Some(7.) && fields.number(277) == Some(3.);
        if !is_known
            || !fits(width, LARGEST)
            || !fits(height, LARGEST)
            || !fits(tile.0, LARGEST_TILE)
            || !fits(tile.1, LARGEST_TILE)
        {
            return None;
        }
        let (starts, sizes) = (fields.numbers(324)?, fields.numbers(325)?);
        let count = width.div_ceil(tile.0) as usize * height.div_ceil(tile.1) as usize;
        if starts.len() < count || sizes.len() < count {
            return None;
        }
        let [x, y, _, east, north, _] = fields.numbers(33922)?.get(..6)?.try_into().ok()?;
        let [across, down] = fields.numbers(33550)?.get(..2)?.try_into().ok()?;
        if !(across > 0. && down > 0.) {
            return None;
        }
        Some(Self {
            bytes,
            width,
            height,
            tile,
            tiles: starts
                .iter()
                .zip(&sizes)
                .take(count)
                .map(|(&start, &size)| (start as usize, size as usize))
                .collect(),
            tables: fields.raw(347).unwrap_or_default(),
            projection: projection(&fields)?,
            corner: (east - x * across, north + y * down),
            pixel: (across, down),
        })
    }

    /// Where a place is in the scan, in points from its corner.
    fn point(&self, longitude: f64, latitude: f64) -> (f64, f64) {
        let (x, y) = self.projection.place(longitude, latitude);
        (
            (x - self.corner.0) / self.pixel.0,
            (self.corner.1 - y) / self.pixel.1,
        )
    }

    fn holds(&self, longitude: f64, latitude: f64) -> bool {
        let (x, y) = self.point(longitude, latitude);
        x >= 0. && y >= 0. && x < self.width as f64 && y < self.height as f64
    }

    /// The map without the paper's margin. Sheets of a survey cut the land at round degrees, so that
    /// is the largest such piece that the scan holds.
    pub fn bounds(&self) -> Option<Bounds> {
        let (longitude, latitude) = self.middle()?;
        for side in [1., 0.5, 0.25, 0.125, 0.0625] {
            for (right, up) in [(0., 0.), (0.5, 0.), (0., 0.5), (0.5, 0.5)] {
                let west = ((longitude / side - right).floor() + right) * side;
                let south = ((latitude / side - up).floor() + up) * side;
                let (east, north) = (west + side, south + side);
                // A sheet can begin at an odd multiple of half its size, but not of less.
                if (right != 0. || up != 0.) && side > 0.25 {
                    continue;
                }
                if [(west, south), (east, south), (west, north), (east, north)]
                    .iter()
                    .all(|&(x, y)| self.holds(x, y))
                {
                    let edge = side * 0.002;
                    return Some(Bounds {
                        west: west + edge,
                        south: south + edge,
                        east: east - edge,
                        north: north - edge,
                    });
                }
            }
        }
        None
    }

    /// The degrees in the middle of the scan, by trying.
    fn middle(&self) -> Option<(f64, f64)> {
        let goal = (self.width as f64 / 2., self.height as f64 / 2.);
        let (mut x, mut y) = match self.projection.kind {
            Kind::Degrees => (
                self.corner.0 + goal.0 * self.pixel.0,
                self.corner.1 - goal.1 * self.pixel.1,
            ),
            Kind::WebMercator => (0., 0.),
            _ => (
                self.projection.longitude,
                self.projection
                    .latitude
                    .max((self.corner.1 - self.projection.north) / 111_000.),
            ),
        };
        for _ in 0..60 {
            let (px, py) = self.point(x, y);
            let off = (goal.0 - px, goal.1 - py);
            if off.0.abs() < 0.5 && off.1.abs() < 0.5 {
                return Some((x, y));
            }
            let (right, _) = self.point(x + 1e-4, y);
            let (_, up) = self.point(x, y + 1e-4);
            x += (off.0 / (right - px) * 1e-4).clamp(-20., 20.);
            y = (y + (off.1 / (up - py) * 1e-4).clamp(-20., 20.)).clamp(-84., 84.);
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
        }
        None
    }

    /// The piece of the map as RGBA in Web Mercator, so many points wide, and its height.
    pub fn straight(&self, bounds: Bounds, width: usize) -> (Vec<u8>, usize) {
        let north = |latitude: f64| (PI / 4. + latitude.to_radians() / 2.).tan().ln();
        let (top, bottom) = (north(bounds.north), north(bounds.south));
        let across = (bounds.east - bounds.west).to_radians();
        let height =
            ((width as f64 * (top - bottom) / across).round() as usize).clamp(1, width * 4);
        let mut out = vec![255u8; width * height * 4];
        // Where points are is worked out for some, and the others are between them.
        const STEP: usize = 32;
        let columns = width.div_ceil(STEP) + 1;
        let rows = height.div_ceil(STEP) + 1;
        let known: Vec<(f32, f32)> = (0..rows * columns)
            .map(|n| {
                let (x, z) = ((n % columns * STEP) as f64, (n / columns * STEP) as f64);
                let longitude =
                    bounds.west + (x + 0.5) / width as f64 * (bounds.east - bounds.west);
                let m = top + (z + 0.5) / height as f64 * (bottom - top);
                let latitude = m.sinh().atan().to_degrees();
                let (x, y) = self.point(longitude, latitude);
                (x as f32 - 0.5, y as f32 - 0.5)
            })
            .collect();
        // Row after row of the scan's tiles is unpacked, and all that lies in it drawn.
        let across = self.width.div_ceil(self.tile.0) as usize;
        let (wide, tall) = (self.tile.0 as usize, self.tile.1 as usize);
        let mut last: Option<(usize, Vec<u8>)> = None;
        let line = across * wide * 3;
        for band in 0..self.tiles.len() / across {
            // One more line above, from the band before.
            let mut pixels = vec![255u8; line * (tall + 1)];
            if let Some((_, above)) = &last {
                pixels[..line].copy_from_slice(&above[line * tall..]);
            }
            for column in 0..across {
                let Some(tile) = self.tile(band * across + column) else {
                    continue;
                };
                for (n, row) in tile.chunks_exact(wide * 3).enumerate().take(tall) {
                    let at = line * (n + 1) + column * wide * 3;
                    pixels[at..at + wide * 3].copy_from_slice(row);
                }
            }
            let first = (band * tall) as f32 - 1.;
            let end = first + tall as f32;
            for z in 0..height {
                let (cell_z, part_z) = (z / STEP, (z % STEP) as f32 / STEP as f32);
                let row = &known[cell_z * columns..(cell_z + 2) * columns];
                let (ends, starts) = row.iter().fold((f32::MIN, f32::MAX), |(high, low), p| {
                    (high.max(p.1), low.min(p.1))
                });
                if ends < first || starts >= end {
                    continue;
                }
                for x in 0..width {
                    let (cell, part) = (x / STEP, (x % STEP) as f32 / STEP as f32);
                    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
                    let at = |pick: fn(&(f32, f32)) -> f32| {
                        let upper = mix(pick(&row[cell]), pick(&row[cell + 1]), part);
                        let lower = mix(
                            pick(&row[columns + cell]),
                            pick(&row[columns + cell + 1]),
                            part,
                        );
                        mix(upper, lower, part_z)
                    };
                    let (px, py) = (at(|p| p.0), at(|p| p.1));
                    if py < first || py >= end || px < 0. || px >= (across * wide - 1) as f32 {
                        continue;
                    }
                    let (left, upper) = (px as usize, (py - first) as usize);
                    let (fx, fy) = (px - left as f32, py - first - upper as f32);
                    let from = upper * line + left * 3;
                    let to = (z * width + x) * 4;
                    for n in 0..3 {
                        let value = |at: usize| pixels[at + n] as f32;
                        out[to + n] = mix(
                            mix(value(from), value(from + 3), fx),
                            mix(value(from + line), value(from + line + 3), fx),
                            fy,
                        ) as u8;
                    }
                }
            }
            last = Some((band, pixels));
        }
        (out, height)
    }

    /// The RGB of a tile.
    fn tile(&self, n: usize) -> Option<Vec<u8>> {
        let (start, size) = *self.tiles.get(n)?;
        let tile = self.bytes.get(start..start.checked_add(size)?)?;
        // The common tables without their end, then the tile without its beginning.
        let mut jpeg = Vec::with_capacity(self.tables.len() + tile.len());
        match self.tables.len() {
            0..4 => jpeg.extend_from_slice(tile),
            size => {
                jpeg.extend_from_slice(&self.tables[..size - 2]);
                jpeg.extend_from_slice(tile.get(2..)?);
            }
        }
        let options = DecoderOptions::default()
            .jpeg_set_out_colorspace(ColorSpace::RGB)
            .set_max_width(LARGEST_TILE as usize)
            .set_max_height(LARGEST_TILE as usize);
        let mut decoder = JpegDecoder::new_with_options(ZCursor::new(&jpeg), options);
        let pixels = decoder.decode().ok()?;
        (pixels.len() == (self.tile.0 * self.tile.1 * 3) as usize).then_some(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(kind: Kind) -> Projection {
        Projection {
            kind,
            radius: 6_378_206.4,
            squeezed: 1. / 294.978_698_2,
            is_1927: false,
            longitude: -96.,
            latitude: 30.,
            scale: 1.,
            east: 0.,
            north: 0.,
        }
    }

    #[test]
    fn projections_as_in_the_book() {
        // Snyder, Map Projections, a working manual: pages 303 and 269.
        let (x, y) = known(Kind::Polyconic).place(-75., 40.);
        assert!(
            (x - 1_776_774.5).abs() < 0.5 && (y - 1_319_657.8).abs() < 0.5,
            "{x} {y}"
        );
        let mut zone = known(Kind::TransverseMercator);
        (zone.longitude, zone.latitude, zone.scale) = (-75., 0., 0.9996);
        let (x, y) = zone.place(-73.5, 40.5);
        assert!(
            (x - 127_106.5).abs() < 0.5 && (y - 4_484_124.4).abs() < 0.5,
            "{x} {y}"
        );
    }

    #[test]
    fn the_survey_of_1927() {
        // Around San Francisco the old grid lies about 100 metres from today's.
        let (x, y) = to_1927(-122.376_1, 37.749_86);
        assert!(
            (x + 122.375).abs() < 2e-4 && (y - 37.75).abs() < 2e-4,
            "{x} {y}"
        );
    }

    #[test]
    fn refuses_what_is_no_map() {
        assert!(Scan::read(b"").is_none());
        assert!(Scan::read(b"II*\0\x08\0\0\0\0\0\0\0").is_none());
        assert!(Scan::read(b"II*\0\xff\xff\xff\xff").is_none());
        assert!(Scan::read(&[b'M'; 4000]).is_none());
    }
}
