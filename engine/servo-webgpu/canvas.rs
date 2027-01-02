/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: shows what a page has drawn on a canvas, as the browser draws elsewhere. This is the
//! side with the card of [GPUCanvasContext](https://www.w3.org/TR/webgpu/#canvas-context).
//!
//! The browser opens the memory of finished pictures on the graphics card, as it does for WebGL (see
//! `sanderling_picture`). Where it cannot, the pixels go through main memory.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use log::{error, warn};
use pixels::{SharedSnapshot, Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use rustc_hash::FxHashMap;
use sanderling_picture::{Chain, Exporter, Finishing, Front, Look, Reply};
use servo_base::Epoch;
use servo_base::generic_channel::{GenericReceiver, GenericSender, GenericSharedMemoryPool};
use webgl::apart::Parcel;
use webgpu_traits::id::DeviceId;
use webgpu_traits::{ContextConfiguration, PendingTexture, WebGPUContextId};
use webrender_api::ImageFormat;
use wgpu_core::device::Device;
use wgpu_core::resource::{Buffer, BufferAccessResult, BufferDescriptor, Texture};
use wgpu_types::{
    BufferUsages, CommandBufferDescriptor, CommandEncoderDescriptor, Extent3d, MapMode, Origin3d,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect,
};

use crate::apart::{Answer, News, Picture, Shown};
use crate::wgpu_thread::{WGPU, quietly};

/// Larger canvases than any card can draw.
pub(crate) const MOST_PIXELS_A_SIDE: u32 = 32768;
/// How many buffers wait to be used again.
const MOST_SPARE: usize = 2;

/// A picture that is still on the card, in a buffer that can be read.
struct Kept {
    buffer: Arc<Buffer>,
    configuration: ContextConfiguration,
}

/// What the page has shown last, for when it asks for a copy.
enum Last {
    Buffer(Kept),
    /// The browser may be reading it too.
    Shared(Arc<Texture>, ContextConfiguration),
}

#[derive(Default)]
struct State {
    spare: Vec<(DeviceId, Arc<Buffer>)>,
    last: Option<Last>,
    memory: GenericSharedMemoryPool,
}

/// The pictures that the browser can open, for as long as the page draws with the same device.
struct Shared {
    device: DeviceId,
    exporter: Exporter,
    chain: Chain,
}

/// Which picture the browser has got.
#[derive(Default)]
struct Order {
    /// Counts what the page shows.
    started: u64,
    /// The newest one of these that the browser has.
    shown: u64,
    /// Whether that is a shared one.
    is_shared: bool,
}

/// A canvas of a page.
#[derive(Clone, Default)]
pub(crate) struct Canvas {
    state: Arc<Mutex<State>>,
    /// Only for the thread that draws, which may wait while it has this.
    shared: Arc<Mutex<Option<Shared>>>,
    order: Arc<Mutex<Order>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Something that the page shows. The browser waits for it, and hears in any case when this is gone.
struct Showing {
    context: WebGPUContextId,
    news: GenericSender<News>,
    order: Arc<Mutex<Order>>,
    number: u64,
    epoch: Option<Epoch>,
    is_told: bool,
}

impl Showing {
    fn show(mut self, shown: Shown) {
        self.tell(shown);
    }

    /// Copies take longer than what is shared. What comes too late is not shown.
    fn tell(&mut self, shown: Shown) {
        if std::mem::replace(&mut self.is_told, true) {
            return;
        }
        let mut order = lock(&self.order);
        let shown = if self.number < order.shown { Shown::Before } else { shown };
        if !matches!(shown, Shown::Before) {
            order.shown = self.number;
            order.is_shared = matches!(shown, Shown::Shared(_));
        }
        let _ = self.news.send(News::Show { context: self.context, shown, epoch: self.epoch });
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        self.tell(Shown::Before);
    }
}

type Fronts = Arc<Mutex<FxHashMap<WebGPUContextId, (Front, Canvas)>>>;

/// What the browser says about shared pictures.
pub(crate) struct Screen(Fronts);

impl Screen {
    pub(crate) fn new(news: GenericSender<News>, answers: GenericReceiver<Answer>) -> Self {
        let fronts = Fronts::default();
        let known = fronts.clone();
        let find = move |context| lock(&known).get(&context).cloned();
        let listen = move || {
            while let Ok(answer) = answers.recv() {
                match answer {
                    Answer::LetGo(context, picture) => {
                        if let Some((front, _)) = find(context) {
                            front.answer(Reply::LetGo(picture));
                        }
                    },
                    Answer::UseCopies(context) => {
                        let Some((front, canvas)) = find(context) else {
                            continue;
                        };
                        // The page may not draw again soon, so the browser gets a copy of the last one.
                        let again = front.answer(Reply::UseCopies).and_then(Parcel::pack);
                        let order = lock(&canvas.order);
                        if let Some(parcel) = again.filter(|_| order.is_shared) {
                            let shown = Shown::Shared(parcel);
                            let _ = news.send(News::Show { context, shown, epoch: None });
                        }
                    },
                }
            }
        };
        let thread = std::thread::Builder::new().name("WebGPUAnswers".to_owned()).spawn(listen);
        if let Err(error) = thread {
            error!("WebGPU: no thread for answers: {error}");
        }
        Self(fronts)
    }

    pub(crate) fn forget(&self, context: WebGPUContextId) {
        lock(&self.0).remove(&context);
    }
}

/// What came of sharing a picture.
enum Attempt {
    Shared(Finishing),
    /// The browser still has all pictures.
    NoRoom,
    /// The page has shown something that cannot be read.
    Failed,
    /// It has to go through main memory.
    Impossible,
}

impl Canvas {
    fn with<T>(&self, work: impl FnOnce(&mut State) -> T) -> T {
        work(&mut lock(&self.state))
    }

    fn start(&self, context: WebGPUContextId, news: GenericSender<News>, epoch: Option<Epoch>) -> Showing {
        let mut order = lock(&self.order);
        order.started += 1;
        let number = order.started;
        Showing { context, news, order: self.order.clone(), number, epoch, is_told: false }
    }

    /// The buffer has been read. Another copy of its picture can still be wanted.
    fn keep(&self, buffer: Arc<Buffer>, configuration: ContextConfiguration) {
        self.with(|state| {
            let before = state.last.replace(Last::Buffer(Kept { buffer, configuration }));
            if let Some(Last::Buffer(before)) = before
                && state.spare.len() < MOST_SPARE
            {
                state.spare.push((before.configuration.device_id, before.buffer));
            }
        });
    }

    fn buffer(
        &self,
        device: &Arc<Device>,
        configuration: &ContextConfiguration,
    ) -> Option<Arc<Buffer>> {
        let size = configuration.buffer_size();
        let spare = self.with(|state| {
            state.spare.retain(|(id, buffer)| {
                buffer.size() == size && *id == configuration.device_id
            });
            state.spare.pop()
        });
        spare.map(|(_, buffer)| buffer).or_else(|| {
            let descriptor = BufferDescriptor {
                label: None,
                size,
                usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            };
            quietly(device, || device.create_buffer(&descriptor))
        })
    }

    /// Without what the page has drawn until now.
    fn clear(&self) {
        self.with(|state| state.last = None);
    }
}

fn is_possible(configuration: &ContextConfiguration) -> bool {
    let size = configuration.size;
    (1..=MOST_PIXELS_A_SIDE).contains(&size.width) &&
        (1..=MOST_PIXELS_A_SIDE).contains(&size.height) &&
        matches!(configuration.format, ImageFormat::BGRA8 | ImageFormat::RGBA8)
}

/// Copies rows that follow each other with gaps, and makes the pixels opaque where the page says
/// that they are.
fn copy_rows(from: &[u8], to: &mut [u8], configuration: &ContextConfiguration) {
    let width = configuration.size.width as usize * 4;
    let rows = from.chunks(configuration.stride() as usize).zip(to.chunks_exact_mut(width));
    for (from, to) in rows {
        to.copy_from_slice(&from[..width]);
        if configuration.is_opaque {
            for pixel in to.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
    }
}

fn bytes(configuration: &ContextConfiguration) -> usize {
    configuration.size.width as usize * configuration.size.height as usize * 4
}

fn snapshot(from: &[u8], configuration: &ContextConfiguration) -> SharedSnapshot {
    let mut pixels = vec![0; bytes(configuration)];
    copy_rows(from, &mut pixels, configuration);
    let format = match configuration.format {
        ImageFormat::RGBA8 => SnapshotPixelFormat::RGBA,
        _ => SnapshotPixelFormat::BGRA,
    };
    let alpha_mode = if configuration.is_opaque {
        SnapshotAlphaMode::Opaque
    } else {
        SnapshotAlphaMode::Transparent { premultiplied: true }
    };
    Snapshot::from_vec(configuration.size, format, alpha_mode, pixels).into_shared()
}

impl WGPU {
    /// Shows what the page has drawn. The browser always gets an answer, as it waits for one.
    pub(crate) fn present(
        &self,
        context: WebGPUContextId,
        pending: Option<PendingTexture>,
        epoch: Option<Epoch>,
    ) {
        let Some(canvas) = self.canvases.get(&context).cloned() else {
            let news = News::Show { context, shown: Shown::Nothing, epoch };
            let _ = self.news.send(news);
            return;
        };
        let showing = canvas.start(context, self.news.clone(), epoch);
        let Some(pending) = pending.filter(|pending| is_possible(&pending.configuration)) else {
            canvas.clear();
            return showing.show(Shown::Nothing);
        };
        match self.share(context, &canvas, &pending) {
            Attempt::Shared(finishing) => {
                let Some(there) = self.devices.get(&pending.configuration.device_id) else {
                    return;
                };
                let token = self.poller.token();
                there.queue.on_submitted_work_done(Box::new(move || {
                    let _token = token;
                    let parcel = finishing.pack_finished().and_then(Parcel::pack);
                    showing.show(parcel.map_or(Shown::Before, Shown::Shared));
                }));
                self.poller.wake();
                return;
            },
            Attempt::NoRoom => return showing.show(Shown::Before),
            Attempt::Failed => {
                canvas.clear();
                return showing.show(Shown::Nothing);
            },
            Attempt::Impossible => {},
        }
        let Some((buffer, configuration)) = self.copy(&canvas, pending) else {
            canvas.clear();
            return showing.show(Shown::Nothing);
        };
        let there = canvas.clone();
        let pack = move |pixels: &[u8]| {
            let memory = there.with(|state| {
                state.memory.filled(bytes(&configuration), |memory| {
                    copy_rows(pixels, memory, &configuration);
                    Ok::<_, ()>(())
                })
            });
            Some(Picture {
                pixels: memory.ok()?,
                size: configuration.size,
                format: configuration.format,
                is_opaque: configuration.is_opaque,
            })
        };
        self.read(buffer, configuration.device_id, pack, move |buffer, picture| {
            canvas.keep(buffer, configuration);
            showing.show(picture.flatten().map_or(Shown::Nothing, Shown::Pixels));
        });
    }

    /// Copies what the page has drawn to a picture that the browser can open. As in
    /// [`copy`](Self::copy), nothing is an error of the page.
    fn share(
        &self,
        context: WebGPUContextId,
        canvas: &Canvas,
        PendingTexture { texture_id, configuration }: &PendingTexture,
    ) -> Attempt {
        let Some(there) = self.devices.get(&configuration.device_id) else {
            return Attempt::Failed;
        };
        let Ok(texture) = self.objects.textures.get(texture_id) else {
            return Attempt::Failed;
        };
        let mut shared = lock(&canvas.shared);
        if shared.as_ref().is_none_or(|shared| shared.device != configuration.device_id) {
            let device = wgpu::Device::from_core(there.device.clone());
            let queue = wgpu::Queue::from_core(there.queue.clone());
            let exporter = Exporter::new(&device, &queue);
            let chain = Chain::new(&exporter);
            lock(&self.screen.0).insert(context, (chain.front(), canvas.clone()));
            *shared = Some(Shared { device: configuration.device_id, exporter, chain });
        }
        let Some(Shared { exporter, chain, .. }) = &mut *shared else {
            return Attempt::Impossible;
        };
        if exporter.copies() {
            return Attempt::Impossible;
        }
        let look = Look {
            blue_first: configuration.format == ImageFormat::BGRA8,
            opaque: configuration.is_opaque,
            upright: true,
        };
        let size = [configuration.size.width, configuration.size.height];
        let attempt = quietly(&there.device, || {
            chain.wait_for_room();
            let Some(picture) = chain.next_like(size, look) else {
                return Attempt::NoRoom;
            };
            if exporter.copies() {
                return Attempt::Impossible;
            }
            let Some(picture) = picture.as_core() else {
                return Attempt::Impossible;
            };
            let whole = |texture| TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            };
            let extent = Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
            let is_copied = quietly(&there.device, || {
                let encoder =
                    there.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
                encoder.copy_texture_to_texture(&whole(texture), &whole(picture.clone()), &extent);
                let commands = encoder.finish(&CommandBufferDescriptor { label: None });
                there.queue.submit(&[commands]);
            });
            if is_copied.is_none() {
                return Attempt::Failed;
            }
            let Some(finishing) = chain.hand_over() else {
                return Attempt::Failed;
            };
            canvas.with(|state| {
                state.last = Some(Last::Shared(picture, *configuration));
                state.spare.clear();
            });
            Attempt::Shared(finishing)
        });
        attempt.unwrap_or(Attempt::Failed)
    }

    /// A copy for the page, which waits for it.
    pub(crate) fn get_image(
        &self,
        context: WebGPUContextId,
        pending: Option<PendingTexture>,
        sender: GenericSender<SharedSnapshot>,
    ) {
        let found = self.canvases.get(&context).and_then(|canvas| {
            let found = match pending {
                Some(pending) => self.copy(canvas, pending),
                None => match canvas.with(|state| state.last.take()) {
                    Some(Last::Buffer(Kept { buffer, configuration })) => {
                        Some((buffer, configuration))
                    },
                    Some(Last::Shared(texture, configuration)) => {
                        let copy = self.copy_texture(canvas, texture.clone(), configuration);
                        if let Some(shared) = &*lock(&canvas.shared)
                            && let Some(there) = self.devices.get(&configuration.device_id)
                        {
                            quietly(&there.device, || {
                                shared.exporter.give_back(&wgpu::Texture::from_core(texture));
                            });
                        }
                        copy
                    },
                    None => None,
                },
            };
            found.map(|found| (canvas.clone(), found))
        });
        let Some((canvas, (buffer, configuration))) = found else {
            let _ = sender.send(Snapshot::empty().into_shared());
            return;
        };
        let pack = move |pixels: &[u8]| snapshot(pixels, &configuration);
        self.read(buffer, configuration.device_id, pack, move |buffer, image| {
            canvas.keep(buffer, configuration);
            let _ = sender
                .send(image.unwrap_or_else(|| SharedSnapshot::cleared(configuration.size)));
        });
    }

    /// Copies a texture to a buffer that can be read. None of this is an error of the page, even if
    /// it has destroyed the texture.
    fn copy(
        &self,
        canvas: &Canvas,
        PendingTexture { texture_id, configuration }: PendingTexture,
    ) -> Option<(Arc<Buffer>, ContextConfiguration)> {
        let texture = self.objects.textures.get(&texture_id).ok()?;
        self.copy_texture(canvas, texture, configuration)
    }

    fn copy_texture(
        &self,
        canvas: &Canvas,
        texture: Arc<Texture>,
        configuration: ContextConfiguration,
    ) -> Option<(Arc<Buffer>, ContextConfiguration)> {
        if !is_possible(&configuration) {
            return None;
        }
        let there = self.devices.get(&configuration.device_id)?;
        let buffer = canvas.buffer(&there.device, &configuration)?;
        let source = TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        };
        let destination = TexelCopyBufferInfo {
            buffer: buffer.clone(),
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(configuration.stride()),
                rows_per_image: None,
            },
        };
        let size = Extent3d {
            width: configuration.size.width,
            height: configuration.size.height,
            depth_or_array_layers: 1,
        };
        quietly(&there.device, || {
            let encoder =
                there.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
            encoder.copy_texture_to_buffer(&source, &destination, &size);
            let commands = encoder.finish(&CommandBufferDescriptor { label: None });
            there.queue.submit(&[commands]);
        })?;
        Some((buffer, configuration))
    }

    /// Once the card has finished with the buffer, calls `read` with what is in it, and then `then`
    /// with the buffer, which is free again. Without a result if something goes wrong.
    fn read<T: 'static>(
        &self,
        buffer: Arc<Buffer>,
        device: DeviceId,
        read: impl FnOnce(&[u8]) -> T + Send + 'static,
        then: impl FnOnce(Arc<Buffer>, Option<T>) + Send + 'static,
    ) {
        let Some(there) = self.devices.get(&device) else {
            return then(buffer, None);
        };
        let token = self.poller.token();
        let device = there.device.clone();
        let same = buffer.clone();
        let callback = Box::new(move |result: BufferAccessResult| {
            let _token = token;
            let result = result
                .and_then(|_| buffer.get_mapped_range(0, None))
                .map(|mapping| read(mapping.read_slice()))
                .inspect_err(|error| warn!("Could not read a canvas: {error}"));
            quietly(&device, || buffer.unmap());
            then(buffer, result.ok());
        });
        quietly(&there.device, || same.map_async(MapMode::Read, 0, None, Some(callback)));
        self.poller.wake();
    }
}
