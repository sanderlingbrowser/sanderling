//! Lays a page out for paper and takes pictures of the sheets.
//!
//! The page itself stays as it is: `printing/copy.js` writes it down as HTML without scripts, and a
//! second, hidden page shows that in place of what is at its address, with the styles for `print`, so
//! that the site is not asked for the page again. Servo cannot split a page into sheets, so
//! `printing/sheets.js` looks for places where nothing is cut, and the hidden page scrolls from one
//! to the next.

pub mod pdf;
pub mod printers;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use euclid::Scale;
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use servo::{
    JSValue, LoadStatus, OffscreenRenderingContext, RenderingContext, ScreenshotCaptureError,
    Servo, WebView, WebViewBuilder, WebViewDelegate, WindowRenderingContext,
};
use url::Url;
use winit::dpi::PhysicalSize;

use crate::window::Window;

/// Its first lines say what it answers.
pub const COPY: &str = include_str!("printing/copy.js");
const SHEETS: &str = include_str!("printing/sheets.js");

/// Some pages cannot scroll whatever their style says, so then the page itself moves up.
const SCROLL: &str = "top => {
    const root = document.documentElement;
    root.style.removeProperty('margin-top');
    scrollTo({ top, behavior: 'instant' });
    const rest = top - scrollY;
    if (rest > 1) root.style.setProperty('margin-top', `${-rest}px`, 'important');
}";

/// Pixels per inch. Text looks sharp from here on, and more takes long.
pub const RESOLUTION: f64 = 300.0;
/// On each side, in inches. Most printers cannot print closer to the edge.
pub const MARGIN: f64 = 0.4;
/// The pixels of CSS.
const PER_INCH: f64 = 96.0;
/// Pages that are wider than the paper are made smaller, but not to less than this part.
const SMALLEST: f64 = 0.4;
/// Pictures and styles that have not come by then are left out.
const LONGEST_LOAD: Duration = Duration::from_secs(12);
/// How long the page may take to get another width.
const LONGEST_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Paper {
    A3,
    A4,
    A5,
    Letter,
    Legal,
}

impl Paper {
    pub const ALL: [Self; 5] = [Self::A4, Self::Letter, Self::Legal, Self::A3, Self::A5];

    pub fn name(self) -> &'static str {
        match self {
            Self::A3 => "A3",
            Self::A4 => "A4",
            Self::A5 => "A5",
            Self::Letter => "Letter",
            Self::Legal => "Legal",
        }
    }

    /// Upright, in inches.
    fn size(self) -> (f64, f64) {
        const MM: f64 = 25.4;
        match self {
            Self::A3 => (297.0 / MM, 420.0 / MM),
            Self::A4 => (210.0 / MM, 297.0 / MM),
            Self::A5 => (148.0 / MM, 210.0 / MM),
            Self::Letter => (8.5, 11.0),
            Self::Legal => (8.5, 14.0),
        }
    }

    /// The one that most printers have where a language such as `en-US` is spoken.
    pub fn usual(locale: &str) -> Self {
        let region = locale.split(['-', '_', '.']).nth(1).unwrap_or_default();
        match region {
            "US" | "CA" | "MX" | "PH" | "CL" | "CO" | "VE" => Self::Letter,
            _ => Self::A4,
        }
    }
}

/// How the paper is to look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Form {
    pub paper: Paper,
    pub is_landscape: bool,
    pub has_backgrounds: bool,
}

impl Form {
    /// Of the whole sheet, in inches.
    pub fn size(self) -> (f64, f64) {
        let (width, height) = self.paper.size();
        if self.is_landscape {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// What is inside of the margins, in inches.
    fn inside(self) -> (f64, f64) {
        let (width, height) = self.size();
        (width - 2.0 * MARGIN, height - 2.0 * MARGIN)
    }
}

/// A place on a sheet: from the left and from the top of what is inside of the margins, the width
/// and the height, in inches.
pub type Place = [f64; 4];

pub struct Sheet {
    /// What is inside of the margins, with `RESOLUTION`.
    pub picture: RgbaImage,
    pub words: Vec<(Place, String)>,
    pub links: Vec<(Place, String)>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    wait: Option<f64>,
    wider: Option<f64>,
    sheets: Vec<(f64, f64)>,
    words: Vec<(usize, f64, f64, f64, f64, String)>,
    links: Vec<(usize, f64, f64, f64, f64, String)>,
}

enum Stage {
    Loading,
    /// The page is being asked where the sheets end.
    Asked,
    /// The page has not taken on its new width yet.
    Resizing,
    Ready,
    Failed,
}

/// The hidden page.
pub struct Paged {
    webview: WebView,
    context: Rc<OffscreenRenderingContext>,
    page: Rc<HiddenPage>,
    form: Form,
    started: Instant,
}

struct HiddenPage {
    window: Rc<Window>,
    is_loaded: Cell<bool>,
    needs_paint: Cell<bool>,
    stage: RefCell<Stage>,
    /// How much smaller the page is than on the screen.
    zoom: Cell<f64>,
    answer: RefCell<Answer>,
    /// The sheet that is being painted.
    wanted: Cell<Option<usize>>,
    picture: RefCell<Option<Result<RgbaImage, ScreenshotCaptureError>>>,
}

impl WebViewDelegate for HiddenPage {
    fn notify_new_frame_ready(&self, _: WebView) {
        self.needs_paint.set(true);
        self.window.request_redraw();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        if status != LoadStatus::Complete {
            return;
        }
        self.is_loaded.set(true);
        self.window.request_redraw();
    }
}

impl Paged {
    /// Lays out what `COPY` has written down of the page at `url`.
    pub fn new(
        servo: &Servo,
        window: Rc<Window>,
        window_context: &Rc<WindowRenderingContext>,
        url: Url,
        html: String,
        form: Form,
    ) -> Self {
        // These have no server or file behind them, and a page that a script has written is at
        // `about:blank`. The copy says what its links start from.
        let url = match url.scheme() {
            "about" | "blob" | "data" => Url::parse("data:text/html,").unwrap(),
            _ => url,
        };
        let (width, height) = form.inside();
        let side = |inches: f64| (inches * RESOLUTION).round() as u32;
        let size = PhysicalSize::new(side(width), side(height));
        let context = Rc::new(window_context.offscreen_context(size));
        let page = Rc::new(HiddenPage {
            window,
            is_loaded: Cell::default(),
            needs_paint: Cell::default(),
            stage: RefCell::new(Stage::Loading),
            zoom: Cell::new(1.0),
            answer: RefCell::default(),
            wanted: Cell::default(),
            picture: RefCell::default(),
        });
        let webview = WebViewBuilder::new(servo, context.clone())
            .for_paper()
            .hidpi_scale_factor(Scale::new((RESOLUTION / PER_INCH) as f32))
            .delegate(page.clone())
            .url(url)
            .html(html)
            .build();
        webview.notify_theme_change(servo::Theme::Light);
        Self {
            webview,
            context,
            page,
            form,
            started: Instant::now(),
        }
    }

    /// How many sheets there are, once that is known.
    pub fn count(&self) -> Option<usize> {
        matches!(*self.page.stage.borrow(), Stage::Ready)
            .then(|| self.page.answer.borrow().sheets.len())
    }

    pub fn has_failed(&self) -> bool {
        matches!(*self.page.stage.borrow(), Stage::Failed)
    }

    /// Goes on with the work. Returns when to come again if nothing else happens.
    pub fn tick(&self) -> Option<Instant> {
        if self.page.needs_paint.take() {
            self.webview.paint();
        }
        let is_late = self.started.elapsed() > LONGEST_LOAD;
        let stage = match *self.page.stage.borrow() {
            Stage::Loading if self.page.is_loaded.get() || is_late => Stage::Asked,
            Stage::Loading => return Some(self.started + LONGEST_LOAD),
            Stage::Resizing if self.started.elapsed() > LONGEST_LOAD + LONGEST_WAIT => {
                Stage::Failed
            }
            Stage::Resizing => Stage::Asked,
            _ => return None,
        };
        let is_asked = matches!(stage, Stage::Asked);
        *self.page.stage.borrow_mut() = stage;
        if is_asked {
            if is_late && !self.page.is_loaded.get() {
                // Pictures of sheets wait until everything has come.
                self.webview.evaluate_javascript("stop()", |_| {});
            }
            self.ask();
        }
        Some(Instant::now() + Duration::from_millis(20))
    }

    /// The size inside of the margins in the page's pixels.
    fn page_size(&self) -> (f64, f64) {
        let size = self.context.size();
        let scale = RESOLUTION / PER_INCH / self.page.zoom.get();
        (
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
        )
    }

    fn ask(&self) {
        let (width, height) = self.page_size();
        let backgrounds = self.form.has_backgrounds;
        let page = self.page.clone();
        let webview = self.webview.clone();
        self.webview.evaluate_javascript(
            format!("({SHEETS})({width}, {height}, {backgrounds})"),
            move |answer| {
                let answer = match answer {
                    Ok(JSValue::String(answer)) => serde_json::from_str::<Answer>(&answer).ok(),
                    _ => None,
                };
                let stage = match answer {
                    None => Stage::Failed,
                    Some(Answer { wait: Some(_), .. }) => Stage::Resizing,
                    Some(Answer {
                        wider: Some(wider), ..
                    }) => {
                        let needed = (wider / width).min(1.0 / SMALLEST);
                        page.zoom.set(needed);
                        let scale = RESOLUTION / PER_INCH / needed;
                        webview.set_hidpi_scale_factor(Scale::new(scale as f32));
                        Stage::Resizing
                    }
                    Some(answer) => {
                        *page.answer.borrow_mut() = answer;
                        Stage::Ready
                    }
                };
                *page.stage.borrow_mut() = stage;
                page.window.request_redraw();
            },
        );
    }

    /// Starts to paint a sheet. `take` has it later.
    pub fn paint(&self, index: usize) {
        let sheet = self.page.answer.borrow().sheets.get(index).copied();
        let Some((top, _)) = sheet else { return };
        self.page.wanted.set(Some(index));
        self.page.picture.take();
        let page = self.page.clone();
        let webview = self.webview.clone();
        // Whole pixels of the picture, which `take` counts on.
        self.webview
            .evaluate_javascript(format!("({SCROLL})({top})"), move |_| {
                webview.take_screenshot(None, move |picture| {
                    if page.wanted.get() == Some(index) {
                        *page.picture.borrow_mut() = Some(picture);
                        page.window.request_redraw();
                    }
                });
            });
    }

    /// The sheet that was painted last, once it is there.
    pub fn take(&self) -> Option<Result<(usize, Sheet), String>> {
        let picture = self.page.picture.take()?;
        let index = self.page.wanted.take()?;
        let mut picture = match picture {
            Ok(picture) => picture,
            Err(error) => return Some(Err(format!("{error:?}"))),
        };
        let answer = self.page.answer.borrow();
        let (top, bottom) = answer.sheets[index];
        let to_picture = RESOLUTION / PER_INCH / self.page.zoom.get();
        // What comes after it belongs to the next sheet, except for a line right at the end, which
        // rows of tables share.
        let end = ((bottom - top + 1.0) * to_picture).round() as u32;
        for row in end..picture.height() {
            for x in 0..picture.width() {
                picture.put_pixel(x, row, Rgba([255; 4]));
            }
        }
        let to_inches = 1.0 / PER_INCH / self.page.zoom.get();
        let on_sheet = |all: &[(usize, f64, f64, f64, f64, String)]| {
            all.iter()
                .filter(|(sheet, ..)| *sheet == index)
                .map(|(_, x, y, width, height, text)| {
                    let place = [x, y, width, height].map(|length| length * to_inches);
                    (place, text.clone())
                })
                .collect()
        };
        let sheet = Sheet {
            words: on_sheet(&answer.words),
            links: on_sheet(&answer.links),
            picture,
        };
        Some(Ok((index, sheet)))
    }
}

/// Reads which pages to print, such as `1-3, 5`. Nothing means all. Counts from 0.
pub fn chosen_sheets(typed: &str, count: usize) -> Option<Vec<usize>> {
    let mut chosen = Vec::new();
    for part in typed.split([',', ';']).map(str::trim) {
        if part.is_empty() {
            continue;
        }
        let number = |text: &str, other: usize| match text.trim() {
            "" => Some(other),
            text => text.parse().ok().filter(|number| *number > 0),
        };
        let (first, last) = match part.split_once(['-', '–']) {
            Some((first, last)) => (number(first, 1)?, number(last, count)?),
            None => (number(part, 1)?, number(part, 1)?),
        };
        if first > last || first > count {
            return None;
        }
        chosen.extend((first..=last.min(count)).map(|number| number - 1));
    }
    if typed.trim().is_empty() {
        chosen.extend(0..count);
    }
    chosen.sort_unstable();
    chosen.dedup();
    (!chosen.is_empty()).then_some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheets_to_print() {
        assert_eq!(chosen_sheets("", 3), Some(vec![0, 1, 2]));
        assert_eq!(chosen_sheets("2", 3), Some(vec![1]));
        assert_eq!(chosen_sheets("3, 1-2,2", 5), Some(vec![0, 1, 2]));
        assert_eq!(chosen_sheets("4-", 5), Some(vec![3, 4]));
        assert_eq!(chosen_sheets("2-99", 3), Some(vec![1, 2]));
        for typed in ["0", "4", "a", "1-b", "-1-2", "3-2", ",", "1, 4-"] {
            assert_eq!(chosen_sheets(typed, 3), None, "{typed}");
        }
    }

    #[test]
    fn usual_paper() {
        assert_eq!(Paper::usual("en-US"), Paper::Letter);
        assert_eq!(Paper::usual("fr_CA.UTF-8"), Paper::Letter);
        assert_eq!(Paper::usual("de-DE"), Paper::A4);
        assert_eq!(Paper::usual("C"), Paper::A4);
    }
}
