//! The thread that has the file. It reads and draws one thing after the other.

use std::io::Cursor;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use hayro::hayro_syntax::Pdf;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageEncoder as _};

use crate::document::{self, Document, Picture, Problem, View};

/// Larger files are only for saving.
pub const MOST_BYTES: usize = 512 * 1024 * 1024;

/// Files can have things in things, which needs room.
const STACK: usize = 32 * 1024 * 1024;

const JPEG_QUALITY: u8 = 92;

type Answer<T> = Box<dyn FnOnce(Result<T, Problem>) + Send>;

enum Order {
    Add(Bytes),
    /// Nothing more comes.
    End,
    Open(String, Answer<String>),
    Read(usize, u32, Answer<String>),
    Draw(usize, View, Answer<Picture>),
    Print(usize, View, Answer<String>),
    File(Answer<Arc<Vec<u8>>>),
}

impl Order {
    fn refuse(self, problem: Problem) {
        match self {
            Self::Add(_) | Self::End => {}
            Self::Open(_, answer) | Self::Read(_, _, answer) | Self::Print(_, _, answer) => {
                answer(Err(problem));
            }
            Self::Draw(_, _, answer) => answer(Err(problem)),
            Self::File(answer) => answer(Err(problem)),
        }
    }
}

/// Dropping it ends the thread, as soon as what it does now is done.
pub struct Worker {
    orders: Sender<Order>,
    is_stopped: Arc<AtomicBool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.is_stopped.store(true, Ordering::Relaxed);
    }
}

impl Worker {
    pub fn start() -> Self {
        let (orders, receiver) = channel();
        let is_stopped = Arc::new(AtomicBool::new(false));
        let stopped = is_stopped.clone();
        let thread = thread::Builder::new().name("PDF".into()).stack_size(STACK);
        if let Err(error) = thread.spawn(move || run(&receiver, &stopped)) {
            // Everything that is asked for is dropped, which the page notices.
            log::error!("No thread for a PDF file: {error}");
        }
        Self { orders, is_stopped }
    }

    fn order(&self, order: Order) {
        if let Err(error) = self.orders.send(order) {
            error.0.refuse(Problem::Broken);
        }
    }

    /// The next part of the file.
    pub fn add(&self, bytes: Bytes) {
        self.order(Order::Add(bytes));
    }

    pub fn end(&self) {
        self.order(Order::End);
    }

    /// Answers once the whole file is there, see [`Document::info`]. Until this has worked, nothing
    /// else does, except [`Worker::file`].
    pub fn open(
        &self,
        password: String,
        answer: impl FnOnce(Result<String, Problem>) + Send + 'static,
    ) {
        self.order(Order::Open(password, Box::new(answer)));
    }

    /// See [`Document::content`].
    pub fn read(
        &self,
        page: usize,
        turns: u32,
        answer: impl FnOnce(Result<String, Problem>) + Send + 'static,
    ) {
        self.order(Order::Read(page, turns, Box::new(answer)));
    }

    pub fn draw(
        &self,
        page: usize,
        view: View,
        answer: impl FnOnce(Result<Picture, Problem>) + Send + 'static,
    ) {
        self.order(Order::Draw(page, view, Box::new(answer)));
    }

    /// A picture for paper, as a `data:` address.
    pub fn print(
        &self,
        page: usize,
        view: View,
        answer: impl FnOnce(Result<String, Problem>) + Send + 'static,
    ) {
        self.order(Order::Print(page, view, Box::new(answer)));
    }

    /// The file as it came.
    pub fn file(&self, answer: impl FnOnce(Result<Arc<Vec<u8>>, Problem>) + Send + 'static) {
        self.order(Order::File(Box::new(answer)));
    }
}

/// A file that the reader fails on must not end the page.
fn guarded<T>(work: impl FnOnce() -> Result<T, Problem>) -> Result<T, Problem> {
    panic::catch_unwind(AssertUnwindSafe(work)).unwrap_or(Err(Problem::Page))
}

fn run(orders: &Receiver<Order>, is_stopped: &Arc<AtomicBool>) {
    let mut bytes = Vec::new();
    let mut waiting = Vec::new();
    loop {
        match orders.recv() {
            Ok(Order::Add(part)) => {
                if bytes.len() + part.len() <= MOST_BYTES {
                    bytes.extend_from_slice(&part);
                }
            }
            Ok(Order::End) => break,
            Ok(order) => waiting.push(order),
            Err(_) => return,
        }
    }
    let bytes = Arc::new(bytes);
    let mut orders = waiting.into_iter().chain(orders.iter());
    while let Some(order) = orders.next() {
        if is_stopped.load(Ordering::Relaxed) {
            return;
        }
        match order {
            Order::Open(password, answer) => {
                match guarded(|| document::open(bytes.clone(), &password)) {
                    Ok(pdf) => return serve(&pdf, &bytes, is_stopped, answer, orders),
                    // A page that could not be read is a file that could not be, here.
                    Err(Problem::Page) => answer(Err(Problem::Broken)),
                    Err(problem) => answer(Err(problem)),
                }
            }
            Order::File(answer) => answer(Ok(bytes.clone())),
            order => order.refuse(Problem::Broken),
        }
    }
}

fn serve(
    pdf: &Pdf,
    bytes: &Arc<Vec<u8>>,
    is_stopped: &Arc<AtomicBool>,
    opened: Answer<String>,
    orders: impl Iterator<Item = Order>,
) {
    let document = Document::new(pdf, is_stopped.clone());
    opened(guarded(|| Ok(document.info())));
    for order in orders {
        if is_stopped.load(Ordering::Relaxed) {
            return;
        }
        let draw = |page, view| {
            let picture = guarded(|| document.draw(page, view));
            if picture.is_err() {
                // It may have been left half done.
                document.forget();
            }
            picture
        };
        match order {
            Order::Add(_) | Order::End => {}
            Order::Open(_, answer) => answer(guarded(|| Ok(document.info()))),
            Order::Read(page, turns, answer) => answer(guarded(|| document.content(page, turns))),
            Order::Draw(page, view, answer) => answer(draw(page, view)),
            Order::Print(page, view, answer) => {
                answer(draw(page, view).and_then(|picture| jpeg(&picture)));
            }
            Order::File(answer) => answer(Ok(bytes.clone())),
        }
    }
}

fn jpeg(picture: &Picture) -> Result<String, Problem> {
    let pixels: Vec<u8> = picture
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect();
    let mut file = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut file, JPEG_QUALITY)
        .write_image(
            &pixels,
            picture.width,
            picture.height,
            ExtendedColorType::Rgb8,
        )
        .map_err(|_| Problem::Page)?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        BASE64_STANDARD.encode(file.into_inner())
    ))
}
