//! What pages wish for, against what there is. See `SelectSettings` in "Media Capture and Streams":
//! what is `exact`, `min` and `max` has to be, or the page hears which wish could not come true.
//! Pictures can be made smaller and fewer, but not larger or more.

use embedder_traits::capture::{AudioWish, CaptureError, Constraint, DeviceWish, VideoWish};
use sanderling_capture::{Device, Effects, Kind, Wish};

fn overconstrained(name: &str) -> CaptureError {
    CaptureError::Overconstrained(name.to_owned())
}

/// The devices of a kind that a page may get, the best one first. `ids` are what the page knows a
/// device and its group by.
pub fn devices(
    all: &[Device],
    kind: Kind,
    wish: &DeviceWish,
    ids: impl Fn(&Device) -> (String, String),
) -> Result<Vec<Device>, CaptureError> {
    let mut found: Vec<_> = all.iter().filter(|device| device.kind == kind).collect();
    if found.is_empty() {
        return Err(CaptureError::NotFound);
    }
    // Pages know devices by an empty name before they may use one, and ask for that then.
    let is_any = |id: &String| id.is_empty() || id == "default";
    if !wish.exact.is_empty() && !wish.exact.iter().any(is_any) {
        found.retain(|device| wish.exact.contains(&ids(device).0));
        if found.is_empty() {
            return Err(overconstrained("deviceId"));
        }
    }
    if !wish.exact_group.is_empty() && !wish.exact_group.iter().any(is_any) {
        found.retain(|device| wish.exact_group.contains(&ids(device).1));
        if found.is_empty() {
            return Err(overconstrained("groupId"));
        }
    }
    found.sort_by_key(|device| (!wish.ideal.contains(&ids(device).0), !device.is_default));
    Ok(found.into_iter().cloned().collect())
}

/// One wish in numbers, whatever they were before.
#[derive(Clone, Copy, Default)]
struct Range {
    min: Option<f64>,
    max: Option<f64>,
    exact: Option<f64>,
    ideal: Option<f64>,
}

impl Range {
    fn new<T: Copy + Into<f64>>(from: &Constraint<T>) -> Self {
        let number = |value: Option<T>| value.map(Into::into).filter(|value: &f64| value.is_finite());
        Self {
            min: number(from.min),
            max: number(from.max),
            exact: number(from.exact),
            ideal: number(from.ideal),
        }
    }

    /// Whether anything could be like that.
    fn is_possible(&self) -> bool {
        let (min, max) = (self.min.unwrap_or(0.0), self.max.unwrap_or(f64::MAX));
        let is_fine = |value: f64| value >= min && value <= max && value > 0.0;
        min <= max && max > 0.0 && self.exact.is_none_or(is_fine)
    }

    /// What to aim at. None if the page does not mind.
    fn aim(&self) -> Option<f64> {
        let (min, max) = (self.min.unwrap_or(0.0), self.max.unwrap_or(f64::MAX));
        self.exact
            .or(self.ideal.map(|ideal| ideal.max(min).min(max)))
            .filter(|aim| *aim > 0.0)
    }

    fn allows(&self, value: f64, slack: f64) -> bool {
        self.exact.is_none_or(|exact| (value - exact).abs() <= slack)
            && self.min.is_none_or(|min| value >= min - slack)
            && self.max.is_none_or(|max| value <= max + slack)
    }
}

/// Cameras say 29.97 or 30.
const RATE_SLACK: f64 = 0.5;
const RATIO_SLACK: f64 = 0.01;

/// Whether a page wants something that no camera has. Nothing has to be opened to know that.
pub fn check_video(wish: &VideoWish) -> Result<(), CaptureError> {
    if wish.facing.exact.is_some() {
        // Nobody knows where the cameras of a computer look.
        return Err(overconstrained("facingMode"));
    }
    let ranges = [
        ("width", Range::new(&wish.width)),
        ("height", Range::new(&wish.height)),
        ("aspectRatio", Range::new(&wish.aspect_ratio)),
        ("frameRate", Range::new(&wish.frame_rate)),
    ];
    match ranges.iter().find(|(_, range)| !range.is_possible()) {
        Some((name, _)) => Err(overconstrained(name)),
        None => Ok(()),
    }
}

/// The mode to ask of a camera.
pub fn camera(wish: &VideoWish) -> Wish {
    let usual = Wish::default();
    let within = |range: Range, usual: f64| {
        let least = usual.max(range.min.unwrap_or(0.0));
        least.min(range.max.unwrap_or(f64::MAX))
    };
    let (width, height) = (Range::new(&wish.width), Range::new(&wish.height));
    let ratio = Range::new(&wish.aspect_ratio).aim();
    // Only small pictures are mostly 4:3.
    let ratio_of = |is_large: bool| ratio.unwrap_or(if is_large { 16.0 / 9.0 } else { 4.0 / 3.0 });
    let (wide, high) = match (width.aim(), height.aim()) {
        (Some(wide), Some(high)) => (wide, high),
        (Some(wide), None) => (wide, within(height, wide / ratio_of(wide > 1000.0))),
        (None, Some(high)) => (within(width, high * ratio_of(high >= 700.0)), high),
        (None, None) => (
            within(width, f64::from(usual.width)),
            within(height, f64::from(usual.height)),
        ),
    };
    let rate = Range::new(&wish.frame_rate);
    Wish {
        width: wide.round() as u32,
        height: high.round() as u32,
        frame_rate: rate.aim().unwrap_or(within(rate, usual.frame_rate)),
    }
}

/// How large the pictures of a camera become for a page, and how many come at most. `size` and `rate`
/// are what the camera gives.
pub fn fit(
    wish: &VideoWish,
    size: (u32, u32),
    rate: f64,
) -> Result<((u32, u32), f64), CaptureError> {
    let whole = (f64::from(size.0), f64::from(size.1));
    let (width, height) = (Range::new(&wish.width), Range::new(&wish.height));
    let ratio = Range::new(&wish.aspect_ratio);
    // Of a side: as wished, or as it is unless that is too much.
    let side = |range: Range, whole: f64| {
        let most = range.max.filter(|max| *max < whole);
        range.aim().map(|aim| aim.min(whole)).or(most)
    };
    let shape = whole.0 / whole.1;
    let wanted_shape = ratio.aim().unwrap_or_else(|| {
        shape
            .max(ratio.min.unwrap_or(0.0))
            .min(ratio.max.unwrap_or(f64::MAX))
    });
    let (wide, high) = match (side(width, whole.0), side(height, whole.1)) {
        (Some(wide), Some(high)) => (wide, high),
        (Some(wide), None) => (wide, (wide / wanted_shape).min(whole.1)),
        (None, Some(high)) => ((high * wanted_shape).min(whole.0), high),
        (None, None) if wanted_shape == shape => whole,
        (None, None) => (
            (whole.1 * wanted_shape).min(whole.0),
            (whole.0 / wanted_shape).min(whole.1),
        ),
    };
    // Encoders want even sizes, so only an odd wish has one.
    let round = |range: Range, side: f64, whole: u32| {
        let side = side.round().clamp(1.0, f64::from(whole)) as u32;
        match range.exact == Some(f64::from(side)) || side == whole || side < 2 {
            true => side,
            false => side & !1,
        }
    };
    let to = (round(width, wide, size.0), round(height, high, size.1));
    if !width.allows(f64::from(to.0), 1.0) {
        return Err(overconstrained("width"));
    }
    if !height.allows(f64::from(to.1), 1.0) {
        return Err(overconstrained("height"));
    }
    if !ratio.allows(f64::from(to.0) / f64::from(to.1), RATIO_SLACK) {
        return Err(overconstrained("aspectRatio"));
    }
    let wanted = Range::new(&wish.frame_rate);
    let most = wanted.exact.or(wanted.max).unwrap_or(f64::MAX);
    let rate = rate.min(most);
    if !wanted.allows(rate, RATE_SLACK) {
        return Err(overconstrained("frameRate"));
    }
    Ok((to, rate))
}

/// How large pictures of a screen are at most. It keeps its shape whatever a page wants.
pub fn screen(wish: &VideoWish) -> Wish {
    let most = |range: Range, usual: f64| {
        let max = range.max.unwrap_or(f64::MAX);
        range.aim().unwrap_or(usual).min(max).max(1.0)
    };
    let side = |wish: &Constraint<u32>, largest: f64| {
        most(Range::new(wish), largest).min(largest) as u32
    };
    // Page processes take no larger pictures.
    Wish {
        width: side(&wish.width, 8192.0),
        height: side(&wish.height, 4352.0),
        frame_rate: most(Range::new(&wish.frame_rate), 30.0),
    }
}

/// All of these can be switched on and off.
pub fn effects(wish: &AudioWish) -> Effects {
    let chosen = |wish: &Constraint<bool>| wish.exact.or(wish.ideal).unwrap_or(true);
    Effects {
        echo_cancellation: chosen(&wish.echo_cancellation),
        noise_suppression: chosen(&wish.noise_suppression),
        auto_gain: chosen(&wish.auto_gain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact<T>(value: T) -> Constraint<T> {
        Constraint { min: None, max: None, exact: Some(value), ideal: None }
    }

    fn ideal<T>(value: T) -> Constraint<T> {
        Constraint { min: None, max: None, exact: None, ideal: Some(value) }
    }

    fn between<T>(min: Option<T>, max: Option<T>) -> Constraint<T> {
        Constraint { min, max, exact: None, ideal: None }
    }

    fn name(result: Result<impl Sized, CaptureError>) -> String {
        match result.err().expect("should not be possible") {
            CaptureError::Overconstrained(name) => name,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn choosing_devices() {
        let device = |id: &str, kind, is_default| Device {
            id: id.into(),
            kind,
            label: id.to_uppercase(),
            group: format!("group of {id}"),
            is_default,
        };
        let all = [
            device("a", Kind::Camera, false),
            device("b", Kind::Camera, true),
            device("c", Kind::Camera, false),
        ];
        let ids = |device: &Device| (format!("page-{}", device.id), device.group.clone());
        let choose = |wish: DeviceWish| {
            let found = devices(&all, Kind::Camera, &wish, ids);
            found.map(|found| found.into_iter().map(|device| device.id).collect::<String>())
        };
        assert_eq!(choose(DeviceWish::default()).unwrap(), "bac");
        let ideal = DeviceWish { ideal: vec!["page-c".into()], ..Default::default() };
        assert_eq!(choose(ideal).unwrap(), "cba");
        let exact = |id: &str| DeviceWish { exact: vec![id.into()], ..Default::default() };
        assert_eq!(choose(exact("page-a")).unwrap(), "a");
        assert_eq!(choose(exact("")).unwrap(), "bac");
        // The real names are nothing that a page could know.
        assert_eq!(name(choose(exact("a"))), "deviceId");
        let group = DeviceWish { exact_group: vec!["other".into()], ..Default::default() };
        assert_eq!(name(choose(group)), "groupId");
        let none = devices(&all, Kind::Microphone, &exact("page-a"), ids);
        assert_eq!(none.unwrap_err(), CaptureError::NotFound);
    }

    #[test]
    fn modes_of_cameras() {
        let size = |wish: &VideoWish| {
            let wish = camera(wish);
            (wish.width, wish.height)
        };
        let mut wish = VideoWish::default();
        assert_eq!(size(&wish), (640, 480));
        wish.width = ideal(1280);
        assert_eq!(size(&wish), (1280, 720));
        wish = VideoWish { height: ideal(1080), ..Default::default() };
        assert_eq!(size(&wish), (1920, 1080));
        wish = VideoWish { width: between(Some(1024), None), ..Default::default() };
        assert_eq!(size(&wish), (1024, 480));
        assert_eq!(camera(&wish).frame_rate, 30.0);
        wish.frame_rate = between(None, Some(15.0));
        assert_eq!(camera(&wish).frame_rate, 15.0);
    }

    #[test]
    fn sizes_for_pages() {
        let fit = |wish: &VideoWish| fit(wish, (1280, 720), 30.0);
        let mut wish = VideoWish::default();
        assert_eq!(fit(&wish), Ok(((1280, 720), 30.0)));
        (wish.width, wish.height) = (exact(640), exact(480));
        assert_eq!(fit(&wish), Ok(((640, 480), 30.0)));
        // Odd only if the page insists.
        wish.height = Default::default();
        wish.width = exact(321);
        assert_eq!(fit(&wish).unwrap().0, (321, 180));
        wish.width = ideal(321);
        assert_eq!(fit(&wish).unwrap().0, (320, 180));
        wish.width = ideal(4000);
        assert_eq!(fit(&wish).unwrap().0, (1280, 720));
        wish.width = exact(4000);
        assert_eq!(name(fit(&wish)), "width");
        wish.width = between(None, Some(640));
        assert_eq!(fit(&wish).unwrap().0, (640, 360));
        wish.width = Default::default();
        wish.height = between(Some(1000), None);
        assert_eq!(name(fit(&wish)), "height");
        wish = VideoWish { aspect_ratio: exact(1.0), ..Default::default() };
        assert_eq!(fit(&wish).unwrap().0, (720, 720));
        wish = VideoWish { frame_rate: exact(60.0), ..Default::default() };
        assert_eq!(name(fit(&wish)), "frameRate");
        wish.frame_rate = exact(10.0);
        assert_eq!(fit(&wish).unwrap().1, 10.0);
        wish.frame_rate = ideal(60.0);
        assert_eq!(fit(&wish).unwrap().1, 30.0);
    }

    #[test]
    fn what_nothing_can_be() {
        assert!(check_video(&VideoWish::default()).is_ok());
        let wish = VideoWish { width: between(Some(9), Some(8)), ..Default::default() };
        assert_eq!(name(check_video(&wish)), "width");
        let wish = VideoWish { height: exact(0), ..Default::default() };
        assert_eq!(name(check_video(&wish)), "height");
        let wish = VideoWish { facing: exact("environment".into()), ..Default::default() };
        assert_eq!(name(check_video(&wish)), "facingMode");
        let wish = VideoWish { facing: ideal("environment".into()), ..Default::default() };
        assert!(check_video(&wish).is_ok());
        // Nothing that a page sends may end the browser.
        for value in [f64::NAN, f64::INFINITY, -1.0, 0.0, 1e300] {
            let wish = VideoWish {
                aspect_ratio: ideal(value),
                frame_rate: ideal(value),
                ..Default::default()
            };
            let _ = (check_video(&wish), camera(&wish), screen(&wish));
            let ((width, height), _) = fit(&wish, (1280, 720), 30.0).unwrap();
            assert!((1..=1280).contains(&width) && (1..=720).contains(&height));
        }
    }
}
