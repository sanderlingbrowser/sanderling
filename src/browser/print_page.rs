//! Printing the page, with Ctrl+P or when the page asks for it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use image::RgbaImage;
use image::imageops::thumbnail;
use servo::{EventLoopWaker, JSValue, WebView, WebViewId};
use url::Url;
use vello_cpu::Pixmap;
use vello_cpu::color::PremulRgba8;
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

use super::bookmark_bar::Choice;
use super::{Browser, edit};
use crate::files;
use crate::keys;
use crate::menu::Row;
use crate::print_window::{Content, Part, PrintWindow};
use crate::printing::printers::{self, Order, Printer, Step, Trouble};
use crate::printing::{self, Form, Paged, Paper, chosen_sheets};
use crate::window::Window;

/// How many copies the list offers.
const MOST_COPIES: u16 = 20;
const LONGEST_TITLE: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub enum PrintChoice {
    /// None saves a PDF.
    Printer(Option<String>),
    Paper(Paper),
    Landscape(bool),
    Copies(u16),
}

/// What a thread has for the window.
type Shared<T> = Arc<Mutex<Option<T>>>;

fn take<T>(shared: &Shared<T>) -> Option<T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn put<T>(shared: &Shared<T>, value: T) {
    *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
}

/// What a page says when it is to write itself down.
enum PageCopy {
    Html(String),
    /// It is a PDF file, with so many pages done of so many.
    Waiting(f64, f64),
    Failed,
}

/// How long a PDF file has until it is asked again whether it is ready.
const COPY_WAIT: Duration = Duration::from_millis(60);

/// Has the page write itself down.
fn ask_for_copy(page: &WebView, copy: &Rc<RefCell<Option<PageCopy>>>, window: &Rc<Window>) {
    let (answer, window) = (copy.clone(), window.clone());
    page.evaluate_javascript(format!("({})()", printing::COPY), move |html| {
        *answer.borrow_mut() = Some(match html {
            Ok(JSValue::String(html)) => PageCopy::Html(html),
            Ok(JSValue::Array(parts)) => match parts[..] {
                [JSValue::Number(done), JSValue::Number(count)] => PageCopy::Waiting(done, count),
                _ => PageCopy::Failed,
            },
            _ => PageCopy::Failed,
        });
        window.request_redraw();
    });
}

pub struct Printing {
    pub window: PrintWindow,
    page: WebViewId,
    url: Url,
    title: String,
    /// What the page has answered.
    copy: Rc<RefCell<Option<PageCopy>>>,
    /// When to ask it again.
    ask_again: Option<Instant>,
    html: Option<String>,
    paged: Option<Paged>,
    is_painting: bool,
    /// Small pictures of the sheets that were looked at.
    pictures: HashMap<usize, Arc<Pixmap>>,
    found_printers: Shared<Vec<Printer>>,
    printers: Vec<Printer>,
    /// For `--pdf`, which starts as soon as the sheets are known.
    save_to: Option<PathBuf>,
    /// The file for a PDF, once it is chosen. None in it if the user has changed their mind.
    file: Shared<Option<PathBuf>>,
    job: Option<Job>,
}

/// Sheets on their way to the printer or a file.
struct Job {
    /// Those that are still to be painted, the next one last.
    left: Vec<usize>,
    count: usize,
    sent: usize,
    /// Dropping it stops the printing.
    steps: SyncSender<Step>,
    done: Arc<AtomicUsize>,
    result: Shared<Result<(), Trouble>>,
}

impl Printing {
    fn index(&self) -> usize {
        self.window.content().sheet.map_or(0, |(index, _)| index)
    }

    fn change(&mut self, change: impl FnOnce(&mut Content)) {
        let mut content = self.window.content().clone();
        change(&mut content);
        self.window.set(content);
    }

    fn say(&mut self, message: &str, is_wrong: bool) {
        self.change(|content| {
            content.message = message.to_owned();
            content.is_wrong = is_wrong;
        });
    }

    fn show_sheet(&mut self) {
        let picture = self.pictures.get(&self.index()).cloned();
        self.window.show(picture);
    }

    fn turn_to(&mut self, index: usize) {
        self.change(|content| {
            if let Some((shown, count)) = &mut content.sheet {
                *shown = index.min(*count - 1);
            }
        });
        self.show_sheet();
    }

    /// Lays the page out again.
    fn start_over(&mut self) {
        self.paged = None;
        self.is_painting = false;
        self.pictures.clear();
        self.window.show(None);
        self.change(|content| content.sheet = None);
        self.say("Preparing the page…", false);
    }
}

impl Browser {
    pub(super) fn print_page(&mut self) {
        self.start_printing(None);
    }

    /// Saves the page for `--pdf`, without looking for printers. Call this until there is a result.
    pub(super) fn save_pdf(&mut self, path: &Path) -> Option<Result<(), String>> {
        match self.has_saved_pdf {
            None => {
                self.has_saved_pdf = Some(false);
                self.start_printing(Some(path.to_owned()));
            }
            Some(true) => return Some(Ok(())),
            Some(false) => {}
        }
        let Some(printing) = &self.printing else {
            return Some(Err("The page has gone.".to_owned()));
        };
        let content = printing.window.content();
        content.is_wrong.then(|| Err(content.message.clone()))
    }

    fn start_printing(&mut self, save_to: Option<PathBuf>) {
        let Some(page) = self.tabs.page() else { return };
        let Some(url) = self.tabs.url() else { return };
        if self.printing.is_some() || self.import.is_some() {
            return;
        }
        self.close_popup();
        self.close_lists();
        self.close_find_bar();
        if self.is_address_focused {
            self.focus_address(false);
        }
        self.focus = None;
        let copy = Rc::new(RefCell::new(None));
        ask_for_copy(&page, &copy, &self.window);

        let found_printers = Shared::default();
        if save_to.is_none() {
            let (found, waker) = (found_printers.clone(), self.waker.clone());
            thread::spawn(move || {
                put(&found, printers::list());
                waker.wake();
            });
        }

        let locale = sys_locale::get_locale().unwrap_or_default();
        let content = Content {
            form: Form {
                paper: self.settings.paper.unwrap_or_else(|| Paper::usual(&locale)),
                is_landscape: false,
                has_backgrounds: self.settings.print_backgrounds,
            },
            printer: None,
            copies: 1,
            sheet: None,
            message: "Preparing the page…".to_owned(),
            is_wrong: false,
            is_busy: false,
        };
        page.set_focused(false);
        self.printing = Some(Printing {
            window: PrintWindow::new(self.context.clone(), content, self.room()),
            page: page.id(),
            url,
            title: self.tabs.title().chars().take(LONGEST_TITLE).collect(),
            copy,
            ask_again: None,
            html: None,
            paged: None,
            is_painting: false,
            pictures: HashMap::new(),
            found_printers,
            printers: Vec::new(),
            save_to,
            file: Shared::default(),
            job: None,
        });
        self.point();
        self.window.request_redraw();
    }

    pub(super) fn close_printing(&mut self) {
        if self.printing.take().is_none() {
            return;
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(!self.is_address_focused && self.focus.is_none());
        }
        self.point();
        self.window.request_redraw();
    }

    /// Goes on with the work. Returns when to come again if nothing else happens.
    pub(super) fn update_printing(&mut self) -> Option<Instant> {
        if let Some(page) = self.tabs.print_request.take()
            && self.tabs.page().is_some_and(|shown| shown.id() == page)
        {
            self.print_page();
        }
        let printing = self.printing.as_mut()?;
        if self.tabs.page().map(|page| page.id()) != Some(printing.page) {
            self.close_printing();
            return None;
        }
        printing.follow_printers(&self.settings.printer);
        if let Some(copy) = printing.copy.take() {
            match copy {
                PageCopy::Html(html) => printing.html = Some(html),
                PageCopy::Waiting(done, count) => {
                    printing.say(&format!("Preparing page {} of {count}…", done + 1.0), false);
                    printing.ask_again = Some(Instant::now() + COPY_WAIT);
                }
                PageCopy::Failed => printing.say("This page cannot be printed.", true),
            }
        }
        if let Some(time) = printing.ask_again {
            if Instant::now() < time {
                return Some(time);
            }
            printing.ask_again = None;
            if let Some(page) = self.tabs.page() {
                ask_for_copy(&page, &printing.copy, &self.window);
            }
        }
        if printing.paged.is_none()
            && let Some(html) = &printing.html
        {
            printing.paged = Some(Paged::new(
                &self.servo,
                self.window.clone(),
                &self.context,
                printing.url.clone(),
                html.clone(),
                printing.window.content().form,
            ));
        }
        if let Some(file) = take(&printing.file)
            && let Some(path) = file
        {
            self.start_job(Some(path));
        }
        let printing = self.printing.as_mut()?;
        if printing.is_done() {
            self.has_saved_pdf = self.has_saved_pdf.map(|_| true);
            self.close_printing();
            return None;
        }
        let next = printing.follow_sheets();
        if printing.window.content().sheet.is_some()
            && let Some(path) = printing.save_to.take()
        {
            self.start_job(Some(path));
            self.waker.wake();
        }
        self.window.request_redraw();
        next
    }

    pub(super) fn click_printing(&mut self) {
        let shift = self.modifiers.shift_key();
        let Some(printing) = &mut self.printing else {
            return;
        };
        let part = printing.window.click(self.cursor, shift, &mut self.fonts);
        self.window.request_redraw();
        if let Some(part) = part {
            self.use_print_part(part);
        }
        self.update_ime();
    }

    fn use_print_part(&mut self, part: Part) {
        let Some(printing) = &mut self.printing else {
            return;
        };
        let index = printing.index();
        let content = printing.window.content();
        let choice = |label: &str, choice| Row::new(label, Choice::Print(choice));
        let rows = match part {
            Part::Printer => {
                let pdf = choice("PDF file", PrintChoice::Printer(None));
                let printers = printing.printers.iter().map(|printer| {
                    choice(
                        &printer.name,
                        PrintChoice::Printer(Some(printer.name.clone())),
                    )
                });
                printers.chain([pdf]).collect()
            }
            Part::Paper => (Paper::ALL.into_iter())
                .map(|paper| choice(paper.name(), PrintChoice::Paper(paper)))
                .collect(),
            Part::Layout => vec![
                choice("Portrait", PrintChoice::Landscape(false)),
                choice("Landscape", PrintChoice::Landscape(true)),
            ],
            Part::Copies => (1..=MOST_COPIES)
                .map(|copies| choice(&copies.to_string(), PrintChoice::Copies(copies)))
                .collect(),
            Part::Backgrounds => {
                let has_backgrounds = !content.form.has_backgrounds;
                printing.change(|content| content.form.has_backgrounds = has_backgrounds);
                printing.start_over();
                self.settings.print_backgrounds = has_backgrounds;
                return self.save_settings();
            }
            Part::Pages => return,
            Part::Previous => return printing.turn_to(index.saturating_sub(1)),
            Part::Next => return printing.turn_to(index + 1),
            Part::Accept => return self.accept_printing(),
            Part::Cancel => return self.close_printing(),
        };
        let area = printing.window.area_on_window(part);
        self.open_menu(rows, area, false);
    }

    pub(super) fn choose_for_printing(&mut self, choice: PrintChoice) {
        let Some(printing) = &mut self.printing else {
            return;
        };
        let before = printing.window.content().form;
        printing.change(|content| match &choice {
            PrintChoice::Printer(printer) => content.printer = printer.clone(),
            PrintChoice::Paper(paper) => content.form.paper = *paper,
            PrintChoice::Landscape(is_landscape) => content.form.is_landscape = *is_landscape,
            PrintChoice::Copies(copies) => content.copies = *copies,
        });
        if printing.window.content().form != before {
            printing.start_over();
        }
        match choice {
            PrintChoice::Printer(printer) => {
                // Nothing is the printer that the system prefers.
                self.settings.printer = Some(printer.unwrap_or_default());
            }
            PrintChoice::Paper(paper) => self.settings.paper = Some(paper),
            PrintChoice::Landscape(_) | PrintChoice::Copies(_) => return,
        }
        self.save_settings();
    }

    fn accept_printing(&mut self) {
        let Some(printing) = &mut self.printing else {
            return;
        };
        let content = printing.window.content();
        let Some((_, count)) = content.sheet.filter(|_| !content.is_busy) else {
            return;
        };
        if chosen_sheets(printing.window.pages.text(), count).is_none() {
            let message = format!("Pages go from 1 to {count}, such as 1-3, 5.");
            return printing.say(&message, true);
        }
        if content.printer.is_some() {
            return self.start_job(None);
        }
        let (file, waker) = (printing.file.clone(), self.waker.clone());
        files::save_as(
            &self.window,
            None,
            &format!("{}.pdf", printing.title),
            "pdf",
            move |path| {
                put(&file, path);
                waker.wake();
            },
        );
    }

    /// Prints, or saves a PDF if there is a path for it.
    fn start_job(&mut self, path: Option<PathBuf>) {
        let Some(printing) = &mut self.printing else {
            return;
        };
        let content = printing.window.content().clone();
        let Some((_, count)) = content.sheet.filter(|_| !content.is_busy) else {
            return;
        };
        let Some(mut left) = chosen_sheets(printing.window.pages.text(), count) else {
            return;
        };
        left.reverse();
        let order = Order {
            title: printing.title.clone(),
            form: content.form,
            copies: content.copies,
        };
        let (steps, receiver) = sync_channel(2);
        let done = Arc::new(AtomicUsize::new(0));
        let result = Shared::default();
        printing.job = Some(Job {
            count: left.len(),
            left,
            sent: 0,
            steps,
            done: done.clone(),
            result: result.clone(),
        });
        printing.change(|content| content.is_busy = true);
        let waker = self.waker.clone();
        thread::spawn(move || {
            let is_done = || {
                done.fetch_add(1, Ordering::Release);
                waker.wake();
            };
            let printed = match (path, content.printer) {
                (Some(path), _) => printers::save(&path, &order, &receiver, &is_done),
                (None, Some(printer)) => printers::print(&printer, &order, &receiver, &is_done),
                (None, None) => Err(Trouble::Cancelled),
            };
            put(&result, printed);
            waker.wake();
        });
    }

    /// Returns whether the key was for the window.
    pub(super) fn printing_key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed || !self.menus.is_empty() {
            return false;
        }
        let Some(printing) = &mut self.printing else {
            return false;
        };
        let index = printing.index();
        let is_typing = printing.window.is_typing;
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.close_printing(),
            Key::Named(NamedKey::Enter) if !event.repeat => self.accept_printing(),
            Key::Named(NamedKey::PageDown) => printing.turn_to(index + 1),
            Key::Named(NamedKey::PageUp) => printing.turn_to(index.saturating_sub(1)),
            Key::Named(NamedKey::ArrowRight) if !is_typing => printing.turn_to(index + 1),
            Key::Named(NamedKey::ArrowLeft) if !is_typing => {
                printing.turn_to(index.saturating_sub(1));
            }
            _ if is_typing && !printing.window.content().is_busy => {
                // Such as Ctrl+Tab, which still work.
                let is_text = matches!(
                    event.logical_key,
                    Key::Character(_) | Key::Named(NamedKey::Space)
                );
                let is_shortcut = keys::has_command(self.modifiers) || self.modifiers.alt_key();
                let before = printing.window.pages.text().to_owned();
                edit(&mut printing.window.pages, event, self.modifiers);
                printing.window.changed();
                let is_used = !is_shortcut || before != printing.window.pages.text();
                self.window.request_redraw();
                return is_used || is_text && !is_shortcut;
            }
            _ => return false,
        }
        self.window.request_redraw();
        true
    }

    /// Turns the sheets with the wheel.
    pub(super) fn scroll_printing(&mut self, y: f64) {
        if let Some(printing) = &mut self.printing
            && y != 0.0
        {
            let index = printing.index();
            printing.turn_to(if y < 0.0 {
                index + 1
            } else {
                index.saturating_sub(1)
            });
            self.window.request_redraw();
        }
    }

    /// The mouse was pressed or let go of over the page. Returns whether that was for the window.
    pub(super) fn press_on_printing(&mut self, is_down: bool, button: MouseButton) -> bool {
        if self.printing.is_none() || !self.is_on_page_area() {
            return false;
        }
        if is_down && button == MouseButton::Left {
            self.click_printing();
        }
        true
    }
}

impl Printing {
    /// Takes the printers once they are known, and chooses the last used one, or the usual one.
    fn follow_printers(&mut self, last: &Option<String>) {
        let Some(printers) = take(&self.found_printers) else {
            return;
        };
        let usual = match last.as_deref() {
            // A PDF.
            Some("") => None,
            last => printers
                .iter()
                .find(|printer| Some(printer.name.as_str()) == last)
                .or_else(|| printers.iter().find(|printer| printer.is_default))
                .map(|printer| printer.name.clone()),
        };
        self.printers = printers;
        if !self.window.content().is_busy {
            self.change(|content| content.printer = usual);
        }
    }

    /// Whether everything is printed. If it did not work, says so in the window.
    fn is_done(&mut self) -> bool {
        let Some(result) = self.job.as_ref().and_then(|job| take(&job.result)) else {
            return false;
        };
        self.job = None;
        self.is_painting = false;
        self.change(|content| content.is_busy = false);
        match result {
            Ok(()) => return true,
            Err(Trouble::Cancelled) => self.say("", false),
            Err(Trouble::Error(error)) => self.say(&format!("Not printed. {error}"), true),
        }
        false
    }

    /// Paints what is needed next, and hands over what is painted.
    fn follow_sheets(&mut self) -> Option<Instant> {
        let paged = self.paged.as_ref()?;
        let next = paged.tick();
        if paged.has_failed() {
            self.say("This page cannot be printed.", true);
            return None;
        }
        let Some(count) = paged.count() else {
            return next;
        };
        if self.window.content().sheet.is_none() {
            self.change(|content| content.sheet = Some((0, count)));
            self.say("", false);
        }
        match self.paged.as_ref().and_then(Paged::take) {
            Some(Ok((index, sheet))) => {
                self.is_painting = false;
                let size = self.window.picture_size(sheet.picture.dimensions());
                if let Some(picture) = small(&sheet.picture, size) {
                    self.pictures.insert(index, picture);
                }
                if index == self.index() {
                    self.show_sheet();
                }
                if let Some(job) = &mut self.job
                    && job.left.last() == Some(&index)
                {
                    job.left.pop();
                    job.sent += 1;
                    // The other end is only gone once there is a result.
                    let _ = job.steps.send(Step::Sheet(Box::new(sheet)));
                    if job.left.is_empty() {
                        let _ = job.steps.send(Step::End);
                    }
                }
            }
            Some(Err(error)) => {
                self.is_painting = false;
                self.job = None;
                self.change(|content| content.is_busy = false);
                self.say(&format!("This page cannot be drawn: {error}"), true);
                return None;
            }
            None => {}
        }
        if let Some(job) = &self.job {
            let done = job.done.load(Ordering::Acquire);
            let message = format!("Page {} of {}…", (done + 1).min(job.count), job.count);
            // Sheets are large, so there is never more than one waiting.
            let next = (job.sent <= done + 1)
                .then(|| job.left.last().copied())
                .flatten();
            self.say(&message, false);
            self.paint(next);
        } else {
            let index = self.index();
            let is_missing = !self.pictures.contains_key(&index);
            self.paint(is_missing.then_some(index));
        }
        next
    }

    fn paint(&mut self, index: Option<usize>) {
        if let (false, Some(index), Some(paged)) = (self.is_painting, index, &self.paged) {
            self.is_painting = true;
            paged.paint(index);
        }
    }
}

fn small(picture: &RgbaImage, (width, height): (u32, u32)) -> Option<Arc<Pixmap>> {
    let picture = thumbnail(picture, width, height);
    let pixels = picture
        .pixels()
        .map(|pixel| {
            let [r, g, b, _] = pixel.0;
            PremulRgba8 { r, g, b, a: 255 }
        })
        .collect();
    let side = |length: u32| u16::try_from(length).ok();
    Some(Arc::new(Pixmap::from_parts(
        pixels,
        side(width)?,
        side(height)?,
    )))
}
