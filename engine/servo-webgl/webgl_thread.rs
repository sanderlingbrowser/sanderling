/* This Source Code Form is subject to the terms of the Mozilla Public *
License, v. 2.0. If a copy of the MPL was not distributed with this *
file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::num::NonZeroU32;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

use byteorder::{ByteOrder, NativeEndian};
use euclid::default::Size2D;
use glow::{
    self as gl, ActiveTransformFeedback, NativeTransformFeedback, NativeUniformLocation,
    PixelUnpackData, ShaderPrecisionFormat, bytes_per_type,
};
use half::f16;
use itertools::Itertools;
use log::{debug, error, trace, warn};
use paint_api::{
    CrossProcessPaintApi, SerializableImageData, WebRenderExternalImageIdManager,
    WebRenderImageHandlerType,
};
use parking_lot::RwLock;
use pixels::{self, PixelFormat, SnapshotAlphaMode, unmultiply_inplace};
use rustc_hash::FxHashMap;
use sanderling_picture::{Front, RECTANGLES};
use sanderling_webgl::{Context as Gl, ContextOptions, Gpu, stats};
use servo_base::Epoch;
use servo_base::generic_channel::{
    GenericReceiver, GenericSender, GenericSharedMemory, RoutedReceiver,
};
use servo_base::id::PipelineId;
use servo_canvas_traits::webgl::{
    ActiveAttribInfo, ActiveUniformBlockInfo, ActiveUniformInfo, AlphaTreatment,
    GLContextAttributes, GlType, InternalFormatIntVec, ParameterString, ProgramLinkInfo,
    MAY_EXIT, TexDataType, TexFormat, UPLOADS, WebGLBufferId, WebGLChan, WebGLCommand, WebGLCommandBacktrace,
    WebGLContextId, WebGLCreateContextResult, WebGLFramebufferBindingRequest,
    WebGLMsg, WebGLMsgSender, WebGLProgramId, WebGLRenderbufferId, WebGLSLVersion,
    WebGLShaderId, WebGLTextureId, WebGLVersion, WebGLVertexArrayId,
    YAxisTreatment,
};
use webrender_api::units::DeviceIntSize;
use webrender_api::{
    ExternalImageData, ExternalImageId, ExternalImageType, ImageBufferKind, ImageDescriptor,
    ImageDescriptorFlags, ImageFormat, ImageKey,
};

use crate::webgl_limits;

/// Where the painter finds the last finished picture of each canvas.
pub type WebGLFronts = Arc<RwLock<FxHashMap<WebGLContextId, Front>>>;

/// Programs of which nobody has asked yet how linking went.
type PendingLinks = FxHashMap<WebGLProgramId, GenericSender<ProgramLinkInfo>>;

fn native_uniform_location(location: i32) -> Option<NativeUniformLocation> {
    location.try_into().ok().map(NativeUniformLocation)
}

/// A page's WebGL context.
struct ContextData {
    gl: Gl,
    /// `None` for a context that goes right away.
    page: Option<PipelineId>,
    attributes: GLContextAttributes,
    pending_links: PendingLinks,
    image_key: Option<ImageKey>,
}

impl ContextData {
    fn image_descriptor(&self) -> ImageDescriptor {
        let mut flags = ImageDescriptorFlags::empty();
        flags.set(ImageDescriptorFlags::IS_OPAQUE, !self.attributes.alpha);
        let [width, height] = self.gl.drawing_buffer_size();
        ImageDescriptor {
            size: DeviceIntSize::new(width, height),
            stride: None,
            format: ImageFormat::BGRA8,
            offset: 0,
            flags,
        }
    }
}

/// How long pages draw nothing before memory that only makes them faster is given back.
const TIME_TO_REST: Duration = Duration::from_secs(5);

/// A WebGLThread manages the life cycle and message multiplexing of
/// a set of WebGLContexts living in the same thread.
pub(crate) struct WebGLThread {
    /// The graphics card, once a page has asked for a context.
    gpu: Option<Rc<Gpu>>,
    /// The thread that waits for pictures and tells the painter about them. All that the painter
    /// hears about images goes this way, so that the order stays.
    messenger: Messenger,
    /// Map of live WebGLContexts.
    contexts: FxHashMap<WebGLContextId, ContextData>,
    /// A [`WebRenderExternalImageIdManager`] used to generate new [`ExternalImageId`]s for our
    /// WebGL contexts.
    external_image_id_manager: WebRenderExternalImageIdManager,
    /// The receiver that will be used for processing WebGL messages.
    receiver: RoutedReceiver<WebGLMsg>,
    /// The receiver that should be used to send WebGL messages for processing.
    sender: GenericSender<WebGLMsg>,
    fronts: WebGLFronts,
}

/// The data required to initialize an instance of the WebGLThread type.
pub(crate) struct WebGLThreadInit {
    pub paint_api: CrossProcessPaintApi,
    pub external_image_id_manager: WebRenderExternalImageIdManager,
    pub sender: GenericSender<WebGLMsg>,
    pub receiver: GenericReceiver<WebGLMsg>,
    pub fronts: WebGLFronts,
}

impl WebGLThread {
    /// Create a new instance of WebGLThread.
    pub(crate) fn new(init: WebGLThreadInit) -> Self {
        WebGLThread {
            gpu: None,
            messenger: Messenger::new(init.paint_api),
            contexts: Default::default(),
            external_image_id_manager: init.external_image_id_manager,
            sender: init.sender,
            receiver: init.receiver.route_preserving_errors(),
            fronts: init.fronts,
        }
    }

    /// Perform all initialization required to run an instance of WebGLThread
    /// in parallel on its own dedicated thread.
    pub(crate) fn run_on_own_thread(init: WebGLThreadInit) -> JoinHandle<()> {
        thread::Builder::new()
            .name("WebGL".to_owned())
            .spawn(move || {
                let mut data = WebGLThread::new(init);
                data.process();
            })
            .expect("Thread spawning failed")
    }

    fn process(&mut self) {
        let webgl_chan = WebGLChan(self.sender.clone());
        UPLOADS.count(true);
        // Changed for Sanderling: a page in another process can send anything. What makes no sense
        // must not end WebGL for all pages.
        let mut is_resting = true;
        loop {
            let received = if is_resting {
                self.receiver.recv().ok()
            } else {
                match self.receiver.recv_timeout(TIME_TO_REST) {
                    Err(error) if error.is_timeout() => {
                        self.rest();
                        is_resting = true;
                        continue;
                    },
                    received => received.ok(),
                }
            };
            let Some(msg) = received else {
                break;
            };
            is_resting = false;
            let Ok(msg) = msg else {
                warn!("Could not read a message for the WebGL thread");
                continue;
            };
            let context = match &msg {
                WebGLMsg::Exit if !MAY_EXIT.load(Ordering::Acquire) => continue,
                WebGLMsg::WebGLCommand(id, ..) |
                WebGLMsg::WebGLCommands(id, _) |
                WebGLMsg::ResizeContext(id, ..) => Some(*id),
                _ => None,
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                stats::COMMANDS.time(|| self.handle_msg(msg, &webgl_chan))
            }));
            match result {
                Ok(true) => break,
                Ok(false) => {},
                Err(_) => {
                    // Nobody knows what state it is in.
                    if let Some(context) = context {
                        self.remove_webgl_context(context);
                    }
                },
            }
        }
        UPLOADS.count(false);
    }

    /// Gives back memory, as no page draws at the moment.
    fn rest(&mut self) {
        for data in self.contexts.values() {
            data.gl.rest();
        }
        if self.contexts.is_empty() {
            // The driver keeps much memory for it. The next context opens it again.
            self.gpu = None;
        }
    }

    /// Handles a generic WebGLMsg message
    fn handle_msg(&mut self, msg: WebGLMsg, webgl_chan: &WebGLChan) -> bool {
        trace!("processing {:?}", msg);
        match msg {
            WebGLMsg::CreateContext(page, version, size, attributes, result_sender) => {
                let result = self.create_webgl_context(Some(page), version, size, attributes);
                let _ = result_sender.send(result.map(|id| {
                    let gl = &self.contexts[&id].gl;
                    WebGLCreateContextResult {
                        sender: WebGLMsgSender::new(id, webgl_chan.clone()),
                        limits: webgl_limits::detect(gl, version),
                        drawing_buffer_size: gl.drawing_buffer_size().into(),
                        // What `sanderling_webgl` reads.
                        glsl_version: WebGLSLVersion { major: 3, minor: 0 },
                        api_type: GlType::Gles,
                    }
                }));
            },
            WebGLMsg::SetImageKey(ctx_id, image_key) => {
                self.handle_set_image_key(ctx_id, image_key);
            },
            WebGLMsg::ResizeContext(ctx_id, size, sender) => {
                let _ = sender.send(self.resize_webgl_context(ctx_id, size));
            },
            WebGLMsg::RemoveContext(ctx_id) => {
                self.remove_webgl_context(ctx_id);
            },
            WebGLMsg::RemoveContextsOf(page) => {
                let of_page = |(id, data): (&WebGLContextId, &ContextData)| {
                    (data.page == Some(page)).then_some(*id)
                };
                let context_ids: Vec<_> = self.contexts.iter().filter_map(of_page).collect();
                for id in context_ids {
                    self.remove_webgl_context(id);
                }
            },
            WebGLMsg::WebGLCommand(ctx_id, command, backtrace) => {
                let bytes = command.upload_bytes();
                if !self.contexts.contains_key(&ctx_id) {
                    self.answer_without_context([command]);
                    UPLOADS.remove(bytes);
                    return false;
                }
                self.with_context(ctx_id, |data| WebGLImpl::apply(data, command, backtrace));
                UPLOADS.remove(bytes);
            },
            #[cfg(feature = "webgl_backtrace")]
            WebGLMsg::WebGLCommands(..) => {
                unreachable!("Commands are sent one by one, each with its backtrace");
            },
            #[cfg(not(feature = "webgl_backtrace"))]
            WebGLMsg::WebGLCommands(ctx_id, commands) => {
                if !self.contexts.contains_key(&ctx_id) {
                    self.answer_without_context(commands);
                    return false;
                }
                self.with_context(ctx_id, |data| {
                    for command in commands {
                        WebGLImpl::apply(data, command, WebGLCommandBacktrace {});
                    }
                });
            },
            // There is no WebXR.
            WebGLMsg::WebXRCommand(_) => {},
            WebGLMsg::SwapBuffers(swap_ids, canvas_epoch, _sent_time) => {
                for context_id in swap_ids {
                    let Some(finishing) = self.with_context(context_id, |data| data.gl.present())
                    else {
                        continue;
                    };
                    // This thread goes on with the next frame while the graphics card draws
                    // this one.
                    if let Some(finishing) = finishing {
                        self.messenger
                            .tell(move |_| stats::PICTURES.time(|| finishing.wait()));
                    }
                    self.update_webrender_image_for_context(context_id, canvas_epoch);
                }
            },
            WebGLMsg::Exit => {
                // Call remove_context functions in order to correctly delete WebRender image keys.
                let context_ids: Vec<WebGLContextId> = self.contexts.keys().copied().collect();
                for id in context_ids {
                    self.remove_webgl_context(id);
                }
                return true;
            },
        }

        false
    }

    /// Another page can still have a context of a page that is gone, and would wait for an answer.
    /// It gets one from an empty context, which goes right away. That is rare.
    fn answer_without_context(&mut self, commands: impl IntoIterator<Item = WebGLCommand>) {
        let questions = commands
            .into_iter()
            .filter(|command| !command.can_wait() && command.upload_bytes() == 0);
        for question in questions {
            let attributes = GLContextAttributes {
                alpha: true,
                depth: false,
                stencil: false,
                antialias: false,
                premultiplied_alpha: true,
                preserve_drawing_buffer: false,
            };
            let size = Size2D::new(1, 1);
            let version = WebGLVersion::WebGL2;
            if let Ok(id) = self.create_webgl_context(None, version, size, attributes) {
                self.with_context(id, |data| {
                    WebGLImpl::apply(data, question, WebGLCommandBacktrace {});
                });
                self.remove_webgl_context(id);
            }
        }
    }

    /// Does something with a context. If that panics, only this context is gone, and not the
    /// thread with the contexts of all other pages.
    fn with_context<T>(
        &mut self,
        context_id: WebGLContextId,
        action: impl FnOnce(&mut ContextData) -> T,
    ) -> Option<T> {
        let data = self.contexts.get_mut(&context_id)?;
        let result = catch_unwind(AssertUnwindSafe(|| action(data)));
        if result.is_err() {
            error!("WebGL: {context_id:?} is lost after a panic");
            // Letting go of what it was in the middle of may panic again.
            let _ = catch_unwind(AssertUnwindSafe(|| self.remove_webgl_context(context_id)));
        }
        result.ok()
    }

    /// Creates a new WebGLContext
    fn create_webgl_context(
        &mut self,
        page: Option<PipelineId>,
        webgl_version: WebGLVersion,
        requested_size: Size2D<u32>,
        attributes: GLContextAttributes,
    ) -> Result<WebGLContextId, String> {
        debug!(
            "WebGLThread::create_webgl_context({:?}, {:?}, {:?})",
            webgl_version, requested_size, attributes
        );

        let gpu = match &self.gpu {
            Some(gpu) => gpu,
            None => self.gpu.insert(Gpu::new()?),
        };
        let gl = Gl::new(
            gpu,
            ContextOptions {
                webgl2: webgl_version == WebGLVersion::WebGL2,
                size: clamp_size(gpu, requested_size),
                alpha: attributes.alpha,
                depth: attributes.depth,
                stencil: attributes.stencil,
                antialias: attributes.antialias,
                preserve_drawing_buffer: attributes.preserve_drawing_buffer,
            },
        )?;

        let context_id = WebGLContextId(
            self.external_image_id_manager
                .next_id(WebRenderImageHandlerType::WebGl)
                .0,
        );
        self.fronts.write().insert(context_id, gl.front());
        self.contexts.insert(
            context_id,
            ContextData {
                gl,
                page,
                attributes,
                pending_links: Default::default(),
                image_key: None,
            },
        );
        Ok(context_id)
    }

    /// Resizes a WebGLContext
    fn resize_webgl_context(
        &mut self,
        context_id: WebGLContextId,
        requested_size: Size2D<u32>,
    ) -> Result<Size2D<i32>, String> {
        let missing = || "Missing WebGL context!".to_owned();
        let gpu = self.gpu.as_ref().ok_or_else(missing)?;
        let size = clamp_size(gpu, requested_size);
        let resize = |data: &mut ContextData| {
            data.gl.resize(size);
            data.gl.drawing_buffer_size()
        };
        let size = self.with_context(context_id, resize).ok_or_else(missing)?;
        self.update_webrender_image_for_context(context_id, None);
        Ok(size.into())
    }

    /// Removes a WebGLContext and releases attached resources. A picture that the painter is
    /// drawing stays until it is done, as the painter has a share in it.
    fn remove_webgl_context(&mut self, context_id: WebGLContextId) {
        self.fronts.write().remove(&context_id);
        if let Some(image_key) = self
            .contexts
            .remove(&context_id)
            .and_then(|data| data.image_key)
        {
            self.messenger
                .tell(move |paint_api| paint_api.delete_image(image_key));
        }
        if let Some(gpu) = &self.gpu {
            // wgpu frees what the last commands used when somebody looks if they are done.
            let finish = gpu.finisher();
            self.messenger.tell(move |_| finish());
        }
        // Sanderling: both threads would keep what was theirs for later.
        servo_allocator::release_memory();
        self.messenger.tell(|_| servo_allocator::release_memory());
    }

    /// Tell WebRender to invalidate any cached tiles for a given `WebGLContextId`
    /// when the underlying surface has changed e.g due to resize or buffer swap
    fn update_webrender_image_for_context(
        &self,
        context_id: WebGLContextId,
        canvas_epoch: Option<Epoch>,
    ) {
        let data = &self.contexts[&context_id];
        if let Some(image_key) = data.image_key {
            let descriptor = data.image_descriptor();
            self.messenger.tell(move |paint_api| {
                paint_api.update_image(
                    image_key,
                    descriptor,
                    external_image_data(context_id),
                    canvas_epoch,
                );
            });
        }
    }

    fn handle_set_image_key(&mut self, context_id: WebGLContextId, image_key: ImageKey) {
        let Some(data) = self.contexts.get_mut(&context_id) else {
            self.messenger
                .tell(move |paint_api| paint_api.delete_image(image_key));
            return;
        };

        if let Some(old_image_key) = data.image_key.replace(image_key) {
            self.messenger
                .tell(move |paint_api| paint_api.delete_image(old_image_key));
        }

        let descriptor = data.image_descriptor();
        self.messenger.tell(move |paint_api| {
            paint_api.add_image(
                image_key,
                descriptor,
                external_image_data(context_id),
                false,
            );
        });
    }
}

type Message = Box<dyn FnOnce(&CrossProcessPaintApi) + Send>;

/// Does things in order on a thread of its own, which ends with this.
struct Messenger {
    messages: Option<mpsc::Sender<Message>>,
    thread: Option<JoinHandle<()>>,
}

impl Messenger {
    fn new(paint_api: CrossProcessPaintApi) -> Self {
        let (messages, receiver) = mpsc::channel::<Message>();
        let thread = thread::Builder::new()
            .name("WebGLPictures".to_owned())
            .spawn(move || {
                for message in receiver {
                    message(&paint_api);
                }
            })
            .expect("Thread spawning failed");
        Self {
            messages: Some(messages),
            thread: Some(thread),
        }
    }

    fn tell(&self, message: impl FnOnce(&CrossProcessPaintApi) + Send + 'static) {
        if let Some(messages) = &self.messages {
            let _ = messages.send(Box::new(message));
        }
    }
}

impl Drop for Messenger {
    fn drop(&mut self) {
        self.messages = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Helper function to create a `ImageData::External` instance.
fn external_image_data(context_id: WebGLContextId) -> SerializableImageData {
    let kind = if RECTANGLES {
        ImageBufferKind::TextureRect
    } else {
        ImageBufferKind::Texture2D
    };
    SerializableImageData::External(ExternalImageData {
        id: ExternalImageId(context_id.0),
        channel_index: 0,
        image_type: ExternalImageType::TextureHandle(kind),
        normalized_uvs: false,
    })
}

/// Pages may ask for more than there can be, and learn what they got from `drawingBufferWidth`.
fn clamp_size(gpu: &Gpu, size: Size2D<u32>) -> [u32; 2] {
    let max = gpu.limits.max_texture_dimension_2d;
    [size.width.clamp(1, max), size.height.clamp(1, max)]
}

/// WebGL Commands Implementation
struct WebGLImpl;

impl WebGLImpl {
    fn apply(data: &mut ContextData, command: WebGLCommand, _backtrace: WebGLCommandBacktrace) {
        let ContextData {
            gl,
            attributes,
            pending_links,
            ..
        } = data;
        let command = match command {
            WebGLCommand::Decoded {
                pixels, command, ..
            } => match pixels.try_recv_timeout(Duration::from_secs(10)) {
                Ok(pixels) => command.with_pixels(pixels),
                // The picture could not be decoded a second time, or a page process that was
                // taken over wants all others to wait.
                Err(_) => return,
            },
            command => command,
        };
        match command {
            WebGLCommand::Decoded { .. } => unreachable!("Never one in another"),
            WebGLCommand::GetContextAttributes(ref sender) => sender.send(*attributes).unwrap_or_default(),
            WebGLCommand::ActiveTexture(target) => gl.active_texture(target),
            WebGLCommand::AttachShader(program_id, shader_id) => {
                gl.attach_shader(program_id.glow(), shader_id.glow())
            },
            WebGLCommand::DetachShader(program_id, shader_id) => {
                gl.detach_shader(program_id.glow(), shader_id.glow())
            },
            WebGLCommand::BindAttribLocation(program_id, index, ref name) => {
                gl.bind_attrib_location(program_id.glow(), index, &to_name_in_compiled_shader(name))
            },
            WebGLCommand::BlendColor(r, g, b, a) => gl.blend_color(r, g, b, a),
            WebGLCommand::BlendEquation(mode) => gl.blend_equation(mode),
            WebGLCommand::BlendEquationSeparate(mode_rgb, mode_alpha) => {
                gl.blend_equation_separate(mode_rgb, mode_alpha)
            },
            WebGLCommand::BlendFunc(src, dest) => gl.blend_func(src, dest),
            WebGLCommand::BlendFuncSeparate(src_rgb, dest_rgb, src_alpha, dest_alpha) => {
                gl.blend_func_separate(src_rgb, dest_rgb, src_alpha, dest_alpha)
            },
            WebGLCommand::BufferData(buffer_type, ref data, usage) => {
                gl.buffer_data_u8_slice(buffer_type, data, usage)
            },
            WebGLCommand::BufferSubData(buffer_type, offset, ref data) => {
                gl.buffer_sub_data_u8_slice(buffer_type, offset as i32, data)
            },
            WebGLCommand::CopyBufferSubData(src, dst, src_offset, dst_offset, size) => {
                gl.copy_buffer_sub_data(
                    src,
                    dst,
                    src_offset as i32,
                    dst_offset as i32,
                    size as i32,
                );
            },
            WebGLCommand::GetBufferSubData(buffer_type, offset, length, ref sender) => {
                let mut data = vec![0; length];
                gl.get_buffer_sub_data(buffer_type, offset as i32, &mut data);
                sender.send(GenericSharedMemory::from_vec(data)).unwrap_or_default();
            },
            WebGLCommand::Clear(mask) => gl.clear(mask),
            WebGLCommand::ClearColor(r, g, b, a) => gl.clear_color(r, g, b, a),
            WebGLCommand::ClearDepth(depth) => gl.clear_depth(depth.clamp(0., 1.) as f64),
            WebGLCommand::ClearStencil(stencil) => gl.clear_stencil(stencil),
            WebGLCommand::ColorMask(r, g, b, a) => gl.color_mask(r, g, b, a),
            WebGLCommand::CopyTexImage2D(
                target,
                level,
                internal_format,
                x,
                y,
                width,
                height,
                border,
            ) => gl.copy_tex_image_2d(target, level, internal_format, x, y, width, height, border),
            WebGLCommand::CopyTexSubImage2D(
                target,
                level,
                xoffset,
                yoffset,
                x,
                y,
                width,
                height,
            ) => gl.copy_tex_sub_image_2d(target, level, xoffset, yoffset, x, y, width, height),
            WebGLCommand::CullFace(mode) => gl.cull_face(mode),
            WebGLCommand::DepthFunc(func) => gl.depth_func(func),
            WebGLCommand::DepthMask(flag) => gl.depth_mask(flag),
            WebGLCommand::DepthRange(near, far) => {
                gl.depth_range(near.clamp(0., 1.) as f64, far.clamp(0., 1.) as f64)
            },
            WebGLCommand::Disable(cap) => gl.disable(cap),
            WebGLCommand::Enable(cap) => gl.enable(cap),
            WebGLCommand::FramebufferRenderbuffer(target, attachment, renderbuffertarget, rb) => {
                let attach = |attachment| {
                    gl.framebuffer_renderbuffer(
                        target,
                        attachment,
                        renderbuffertarget,
                        rb.map(WebGLRenderbufferId::glow),
                    )
                };
                if attachment == gl::DEPTH_STENCIL_ATTACHMENT {
                    attach(gl::DEPTH_ATTACHMENT);
                    attach(gl::STENCIL_ATTACHMENT);
                } else {
                    attach(attachment);
                }
            },
            WebGLCommand::FramebufferTexture2D(target, attachment, textarget, texture, level) => {
                let attach = |attachment| {
                    gl.framebuffer_texture_2d(
                        target,
                        attachment,
                        textarget,
                        texture.map(WebGLTextureId::glow),
                        level,
                    )
                };
                if attachment == gl::DEPTH_STENCIL_ATTACHMENT {
                    attach(gl::DEPTH_ATTACHMENT);
                    attach(gl::STENCIL_ATTACHMENT);
                } else {
                    attach(attachment)
                }
            },
            WebGLCommand::FrontFace(mode) => gl.front_face(mode),
            WebGLCommand::DisableVertexAttribArray(attrib_id) => {
                gl.disable_vertex_attrib_array(attrib_id)
            },
            WebGLCommand::EnableVertexAttribArray(attrib_id) => {
                gl.enable_vertex_attrib_array(attrib_id)
            },
            WebGLCommand::Hint(name, val) => gl.hint(name, val),
            WebGLCommand::LineWidth(width) => gl.line_width(width),
            WebGLCommand::PixelStorei(name, val) => gl.pixel_store_i32(name, val),
            WebGLCommand::PolygonOffset(factor, units) => gl.polygon_offset(factor, units),
            WebGLCommand::ReadPixels(rect, format, pixel_type, ref sender) => {
                let len =
                    read_pixels_bytes_per_pixel(format, pixel_type) * rect.size.area() as usize;
                let mut pixels = vec![0; len];
                // Only the pixels, whatever an earlier `ReadPixelsPP` has set.
                gl.pixel_store_i32(gl::PACK_ALIGNMENT, 1);
                for skip in [
                    gl::PACK_ROW_LENGTH,
                    gl::PACK_SKIP_PIXELS,
                    gl::PACK_SKIP_ROWS,
                ] {
                    gl.pixel_store_i32(skip, 0);
                }
                gl.read_pixels(
                    rect.origin.x as i32,
                    rect.origin.y as i32,
                    rect.size.width as i32,
                    rect.size.height as i32,
                    format,
                    pixel_type,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
                let alpha_mode = match (attributes.alpha, attributes.premultiplied_alpha) {
                    (true, premultiplied) => SnapshotAlphaMode::Transparent { premultiplied },
                    (false, _) => SnapshotAlphaMode::Opaque,
                };
                sender
                    .send((GenericSharedMemory::from_vec(pixels), alpha_mode))
                    .unwrap_or_default();
            },
            WebGLCommand::ReadPixelsPP(rect, format, pixel_type, offset) => {
                gl.read_pixels(
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                    format,
                    pixel_type,
                    glow::PixelPackData::BufferOffset(offset as u32),
                );
            },
            WebGLCommand::RenderbufferStorage(target, format, width, height) => {
                gl.renderbuffer_storage(target, format, width, height)
            },
            WebGLCommand::RenderbufferStorageMultisample(
                target,
                samples,
                format,
                width,
                height,
            ) => gl.renderbuffer_storage_multisample(target, samples, format, width, height),
            WebGLCommand::SampleCoverage(value, invert) => gl.sample_coverage(value, invert),
            WebGLCommand::Scissor(x, y, width, height) => {
                // FIXME(nox): Kinda unfortunate that some u32 values could
                // end up as negative numbers here, but I don't even think
                // that can happen in the real world.
                gl.scissor(x, y, width as i32, height as i32);
            },
            WebGLCommand::StencilFunc(func, ref_, mask) => gl.stencil_func(func, ref_, mask),
            WebGLCommand::StencilFuncSeparate(face, func, ref_, mask) => {
                gl.stencil_func_separate(face, func, ref_, mask)
            },
            WebGLCommand::StencilMask(mask) => gl.stencil_mask(mask),
            WebGLCommand::StencilMaskSeparate(face, mask) => gl.stencil_mask_separate(face, mask),
            WebGLCommand::StencilOp(fail, zfail, zpass) => gl.stencil_op(fail, zfail, zpass),
            WebGLCommand::StencilOpSeparate(face, fail, zfail, zpass) => {
                gl.stencil_op_separate(face, fail, zfail, zpass)
            },
            WebGLCommand::GetRenderbufferParameter(target, pname, ref chan) => {
                Self::get_renderbuffer_parameter(gl, target, pname, chan)
            },
            WebGLCommand::CreateTransformFeedback(id) => {
                create_named(gl, id, Gl::create_transform_feedback);
            },
            WebGLCommand::DeleteTransformFeedback(id) => {
                if let Some(tf) = NonZeroU32::new(id) {
                    gl.delete_transform_feedback(NativeTransformFeedback(tf));
                }
            },
            WebGLCommand::IsTransformFeedback(id, ref sender) => {
                let value = NonZeroU32::new(id)
                    .map(|id| gl.is_transform_feedback(NativeTransformFeedback(id)))
                    .unwrap_or_default();
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::BindTransformFeedback(target, id) => {
                gl.bind_transform_feedback(
                    target,
                    NonZeroU32::new(id).map(NativeTransformFeedback),
                );
            },
            WebGLCommand::BeginTransformFeedback(mode) => {
                gl.begin_transform_feedback(mode);
            },
            WebGLCommand::EndTransformFeedback() => {
                gl.end_transform_feedback();
            },
            WebGLCommand::PauseTransformFeedback() => {
                gl.pause_transform_feedback();
            },
            WebGLCommand::ResumeTransformFeedback() => {
                gl.resume_transform_feedback();
            },
            WebGLCommand::GetTransformFeedbackVarying(program, index, ref sender) => {
                // Sanderling: the page's idea of the program may be older than the program.
                let varying = gl.get_transform_feedback_varying(program.glow(), index);
                let answer = varying.map(|ActiveTransformFeedback { size, tftype, name }| {
                    // We need to split, because the name starts with '_u' prefix.
                    (size, tftype, from_name_in_compiled_shader(&name))
                });
                sender.send(answer.unwrap_or_default()).unwrap_or_default();
            },
            WebGLCommand::TransformFeedbackVaryings(program, ref varyings, buffer_mode) => {
                let varyings: Vec<String> = varyings
                    .iter()
                    .map(|varying| to_name_in_compiled_shader(varying))
                    .collect();
                let varyings_refs: Vec<&str> = varyings.iter().map(String::as_ref).collect();
                gl.transform_feedback_varyings(
                    program.glow(),
                    varyings_refs.as_slice(),
                    buffer_mode,
                );
            },
            WebGLCommand::GetFramebufferAttachmentParameter(
                target,
                attachment,
                pname,
                ref chan,
            ) => Self::get_framebuffer_attachment_parameter(gl, target, attachment, pname, chan),
            WebGLCommand::GetShaderPrecisionFormat(shader_type, precision_type, ref chan) => {
                Self::shader_precision_format(gl, shader_type, precision_type, chan)
            },
            WebGLCommand::GetExtensions(ref chan) => Self::get_extensions(gl, chan),
            WebGLCommand::GetFragDataLocation(program_id, ref name, ref sender) => {
                let location =
                    gl.get_frag_data_location(program_id.glow(), &to_name_in_compiled_shader(name));
                sender.send(location).unwrap_or_default();
            },
            WebGLCommand::GetUniformLocation(program_id, ref name, ref chan) => {
                Self::uniform_location(gl, program_id, name, chan)
            },
            WebGLCommand::GetShaderInfoLog(shader_id, ref chan) => {
                Self::shader_info_log(gl, shader_id, chan)
            },
            WebGLCommand::GetProgramInfoLog(program_id, ref chan) => {
                Self::program_info_log(gl, program_id, chan)
            },
            WebGLCommand::CompileShader(shader_id, ref source) => {
                Self::compile_shader(gl, shader_id, source)
            },
            WebGLCommand::CreateBuffer(id) => {
                create_named(gl, id.get(), Gl::create_buffer);
            },
            WebGLCommand::CreateFramebuffer(id) => {
                create_named(gl, id.get(), Gl::create_framebuffer);
            },
            WebGLCommand::CreateRenderbuffer(id) => {
                create_named(gl, id.get(), Gl::create_renderbuffer);
            },
            WebGLCommand::CreateTexture(id) => {
                create_named(gl, id.get(), Gl::create_texture);
            },
            WebGLCommand::CreateProgram(id) => {
                create_named(gl, id.get(), Gl::create_program);
            },
            WebGLCommand::CreateShader(shader_type, id) => {
                create_named(gl, id.get(), |gl| gl.create_shader(shader_type));
            },
            WebGLCommand::DeleteBuffer(id) => gl.delete_buffer(id.glow()),
            WebGLCommand::DeleteFramebuffer(id) => gl.delete_framebuffer(id.glow()),
            WebGLCommand::DeleteRenderbuffer(id) => gl.delete_renderbuffer(id.glow()),
            WebGLCommand::DeleteTexture(id) => gl.delete_texture(id.glow()),
            WebGLCommand::DeleteProgram(id) => {
                pending_links.remove(&id);
                gl.delete_program(id.glow())
            },
            WebGLCommand::DeleteShader(id) => gl.delete_shader(id.glow()),
            WebGLCommand::BindBuffer(target, id) => {
                gl.bind_buffer(target, id.map(WebGLBufferId::glow))
            },
            WebGLCommand::BindFramebuffer(target, request) => {
                let framebuffer = match request {
                    WebGLFramebufferBindingRequest::Explicit(id) => Some(id.glow()),
                    WebGLFramebufferBindingRequest::Default => None,
                };
                gl.bind_framebuffer(target, framebuffer)
            },
            WebGLCommand::BindRenderbuffer(target, id) => {
                gl.bind_renderbuffer(target, id.map(WebGLRenderbufferId::glow))
            },
            WebGLCommand::BindTexture(target, id) => {
                gl.bind_texture(target, id.map(WebGLTextureId::glow))
            },
            WebGLCommand::BlitFrameBuffer(
                src_x0,
                src_y0,
                src_x1,
                src_y1,
                dst_x0,
                dst_y0,
                dst_x1,
                dst_y1,
                mask,
                filter,
            ) => {
                gl.blit_framebuffer(
                    src_x0, src_y0, src_x1, src_y1, dst_x0, dst_y0, dst_x1, dst_y1, mask, filter,
                );
            },
            WebGLCommand::Uniform1f(uniform_id, v) => {
                gl.uniform_1_f32(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform1fv(uniform_id, ref v) => {
                gl.uniform_1_f32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform1i(uniform_id, v) => {
                gl.uniform_1_i32(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform1iv(uniform_id, ref v) => {
                gl.uniform_1_i32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform1ui(uniform_id, v) => {
                gl.uniform_1_u32(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform1uiv(uniform_id, ref v) => {
                gl.uniform_1_u32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform2f(uniform_id, x, y) => {
                gl.uniform_2_f32(native_uniform_location(uniform_id).as_ref(), x, y)
            },
            WebGLCommand::Uniform2fv(uniform_id, ref v) => {
                gl.uniform_2_f32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform2i(uniform_id, x, y) => {
                gl.uniform_2_i32(native_uniform_location(uniform_id).as_ref(), x, y)
            },
            WebGLCommand::Uniform2iv(uniform_id, ref v) => {
                gl.uniform_2_i32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform2ui(uniform_id, x, y) => {
                gl.uniform_2_u32(native_uniform_location(uniform_id).as_ref(), x, y)
            },
            WebGLCommand::Uniform2uiv(uniform_id, ref v) => {
                gl.uniform_2_u32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform3f(uniform_id, x, y, z) => {
                gl.uniform_3_f32(native_uniform_location(uniform_id).as_ref(), x, y, z)
            },
            WebGLCommand::Uniform3fv(uniform_id, ref v) => {
                gl.uniform_3_f32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform3i(uniform_id, x, y, z) => {
                gl.uniform_3_i32(native_uniform_location(uniform_id).as_ref(), x, y, z)
            },
            WebGLCommand::Uniform3iv(uniform_id, ref v) => {
                gl.uniform_3_i32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform3ui(uniform_id, x, y, z) => {
                gl.uniform_3_u32(native_uniform_location(uniform_id).as_ref(), x, y, z)
            },
            WebGLCommand::Uniform3uiv(uniform_id, ref v) => {
                gl.uniform_3_u32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform4f(uniform_id, x, y, z, w) => {
                gl.uniform_4_f32(native_uniform_location(uniform_id).as_ref(), x, y, z, w)
            },
            WebGLCommand::Uniform4fv(uniform_id, ref v) => {
                gl.uniform_4_f32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform4i(uniform_id, x, y, z, w) => {
                gl.uniform_4_i32(native_uniform_location(uniform_id).as_ref(), x, y, z, w)
            },
            WebGLCommand::Uniform4iv(uniform_id, ref v) => {
                gl.uniform_4_i32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::Uniform4ui(uniform_id, x, y, z, w) => {
                gl.uniform_4_u32(native_uniform_location(uniform_id).as_ref(), x, y, z, w)
            },
            WebGLCommand::Uniform4uiv(uniform_id, ref v) => {
                gl.uniform_4_u32_slice(native_uniform_location(uniform_id).as_ref(), v)
            },
            WebGLCommand::UniformMatrix2fv(uniform_id, ref v) => gl.uniform_matrix_2_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix3fv(uniform_id, ref v) => gl.uniform_matrix_3_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix4fv(uniform_id, ref v) => gl.uniform_matrix_4_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix3x2fv(uniform_id, ref v) => gl.uniform_matrix_3x2_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix4x2fv(uniform_id, ref v) => gl.uniform_matrix_4x2_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix2x3fv(uniform_id, ref v) => gl.uniform_matrix_2x3_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix4x3fv(uniform_id, ref v) => gl.uniform_matrix_4x3_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix2x4fv(uniform_id, ref v) => gl.uniform_matrix_2x4_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::UniformMatrix3x4fv(uniform_id, ref v) => gl.uniform_matrix_3x4_f32_slice(
                native_uniform_location(uniform_id).as_ref(),
                false,
                v,
            ),
            WebGLCommand::ValidateProgram(program_id) => gl.validate_program(program_id.glow()),
            WebGLCommand::VertexAttrib(attrib_id, x, y, z, w) => {
                gl.vertex_attrib_4_f32(attrib_id, x, y, z, w)
            },
            WebGLCommand::VertexAttribI(attrib_id, x, y, z, w) => {
                gl.vertex_attrib_4_i32(attrib_id, x, y, z, w)
            },
            WebGLCommand::VertexAttribU(attrib_id, x, y, z, w) => {
                gl.vertex_attrib_4_u32(attrib_id, x, y, z, w)
            },
            WebGLCommand::VertexAttribPointer2f(attrib_id, size, normalized, stride, offset) => gl
                .vertex_attrib_pointer_f32(
                    attrib_id,
                    size,
                    gl::FLOAT,
                    normalized,
                    stride,
                    offset as _,
                ),
            WebGLCommand::VertexAttribPointer(
                attrib_id,
                size,
                data_type,
                normalized,
                stride,
                offset,
            ) => gl.vertex_attrib_pointer_f32(
                attrib_id,
                size,
                data_type,
                normalized,
                stride,
                offset as _,
            ),
            WebGLCommand::VertexAttribIPointer(attrib_id, size, data_type, stride, offset) => {
                gl.vertex_attrib_pointer_i32(attrib_id, size, data_type, stride, offset as _)
            },
            WebGLCommand::SetViewport(x, y, width, height) => gl.viewport(x, y, width, height),
            WebGLCommand::TexImage3D {
                target,
                level,
                internal_format,
                size,
                depth,
                format,
                data_type,
                effective_data_type,
                unpacking_alignment,
                alpha_treatment,
                y_axis_treatment,
                pixel_format,
                ref data,
            } => {
                let pixels = prepare_pixels(
                    format,
                    data_type,
                    size,
                    unpacking_alignment,
                    alpha_treatment,
                    y_axis_treatment,
                    pixel_format,
                    Cow::Borrowed(data),
                );

                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_image_3d(
                    target,
                    level as i32,
                    internal_format.as_gl_constant() as i32,
                    size.width as i32,
                    size.height as i32,
                    depth as i32,
                    0,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::Slice((!pixels.is_empty()).then_some(&pixels)),
                );
            },
            WebGLCommand::TexImage2D {
                target,
                level,
                internal_format,
                size,
                format,
                data_type,
                effective_data_type,
                unpacking_alignment,
                alpha_treatment,
                y_axis_treatment,
                pixel_format,
                ref data,
            } => {
                let pixels = prepare_pixels(
                    format,
                    data_type,
                    size,
                    unpacking_alignment,
                    alpha_treatment,
                    y_axis_treatment,
                    pixel_format,
                    Cow::Borrowed(data),
                );

                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_image_2d(
                    target,
                    level as i32,
                    internal_format.as_gl_constant() as i32,
                    size.width as i32,
                    size.height as i32,
                    0,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::Slice((!pixels.is_empty()).then_some(&pixels)),
                );
            },
            WebGLCommand::TexImage2DPBO {
                target,
                level,
                internal_format,
                size,
                format,
                effective_data_type,
                unpacking_alignment,
                offset,
            } => {
                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);

                gl.tex_image_2d(
                    target,
                    level as i32,
                    internal_format.as_gl_constant() as i32,
                    size.width as i32,
                    size.height as i32,
                    0,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::BufferOffset(offset as u32),
                );
            },
            WebGLCommand::TexSubImage2D {
                target,
                level,
                xoffset,
                yoffset,
                size,
                format,
                data_type,
                effective_data_type,
                unpacking_alignment,
                alpha_treatment,
                y_axis_treatment,
                pixel_format,
                ref data,
            } => {
                let pixels = prepare_pixels(
                    format,
                    data_type,
                    size,
                    unpacking_alignment,
                    alpha_treatment,
                    y_axis_treatment,
                    pixel_format,
                    Cow::Borrowed(data),
                );

                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_sub_image_2d(
                    target,
                    level as i32,
                    xoffset,
                    yoffset,
                    size.width as i32,
                    size.height as i32,
                    format.as_gl_constant(),
                    effective_data_type,
                    glow::PixelUnpackData::Slice(Some(&pixels)),
                );
            },
            WebGLCommand::TexSubImage3D {
                target,
                level,
                offset: [x, y, z],
                size,
                depth,
                format,
                data_type,
                effective_data_type,
                unpacking_alignment,
                alpha_treatment,
                y_axis_treatment,
                pixel_format,
                ref data,
            } => {
                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                // Pictures are turned over one by one.
                let (layers, depth) = match pixel_format {
                    Some(_) => (depth, 1),
                    None => (1, depth),
                };
                let layer_len = data.len() / layers.max(1) as usize;
                for layer in 0..layers {
                    let start = layer as usize * layer_len;
                    let pixels = prepare_pixels(
                        format,
                        data_type,
                        size,
                        unpacking_alignment,
                        alpha_treatment,
                        y_axis_treatment,
                        pixel_format,
                        Cow::Borrowed(&data[start..start + layer_len]),
                    );
                    gl.tex_sub_image_3d(
                        target,
                        level as i32,
                        x,
                        y,
                        z + layer as i32,
                        size.width as i32,
                        size.height as i32,
                        depth as i32,
                        format.as_gl_constant(),
                        effective_data_type,
                        PixelUnpackData::Slice(Some(&pixels)),
                    );
                }
            },
            WebGLCommand::TexSubImage2DPBO {
                target,
                level,
                xoffset,
                yoffset,
                size,
                format,
                effective_data_type,
                unpacking_alignment,
                offset,
            } => {
                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_sub_image_2d(
                    target,
                    level as i32,
                    xoffset,
                    yoffset,
                    size.width as i32,
                    size.height as i32,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::BufferOffset(offset as u32),
                );
            },
            WebGLCommand::TexImage3DPBO {
                target,
                level,
                internal_format,
                size,
                depth,
                format,
                effective_data_type,
                unpacking_alignment,
                offset,
            } => {
                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_image_3d(
                    target,
                    level as i32,
                    internal_format.as_gl_constant() as i32,
                    size.width as i32,
                    size.height as i32,
                    depth as i32,
                    0,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::BufferOffset(offset as u32),
                );
            },
            WebGLCommand::TexSubImage3DPBO {
                target,
                level,
                offset: [x, y, z],
                size,
                depth,
                format,
                effective_data_type,
                unpacking_alignment,
                buffer_offset,
            } => {
                gl.pixel_store_i32(gl::UNPACK_ALIGNMENT, unpacking_alignment as i32);
                gl.tex_sub_image_3d(
                    target,
                    level as i32,
                    x,
                    y,
                    z,
                    size.width as i32,
                    size.height as i32,
                    depth as i32,
                    format.as_gl_constant(),
                    effective_data_type,
                    PixelUnpackData::BufferOffset(buffer_offset as u32),
                );
            },
            WebGLCommand::CopyTexSubImage3D {
                target,
                level,
                offset: [x_offset, y_offset, z_offset],
                x,
                y,
                width,
                height,
            } => gl.copy_tex_sub_image_3d(
                target, level, x_offset, y_offset, z_offset, x, y, width, height,
            ),
            WebGLCommand::CompressedTexImage3D {
                target,
                level,
                internal_format,
                size,
                depth,
                ref data,
            } => gl.compressed_tex_image_3d(
                target,
                level as i32,
                internal_format as i32,
                size.width as i32,
                size.height as i32,
                depth as i32,
                0,
                data.len() as i32,
                data,
            ),
            WebGLCommand::CompressedTexSubImage3D {
                target,
                level,
                offset: [x, y, z],
                size,
                depth,
                format,
                ref data,
            } => gl.compressed_tex_sub_image_3d(
                target,
                level,
                x,
                y,
                z,
                size.width as i32,
                size.height as i32,
                depth as i32,
                format,
                glow::CompressedPixelUnpackData::Slice(data),
            ),
            WebGLCommand::CompressedTexImage2D {
                target,
                level,
                internal_format,
                size,
                ref data,
            } => gl.compressed_tex_image_2d(
                target,
                level as i32,
                internal_format as i32,
                size.width as i32,
                size.height as i32,
                0,
                data.len() as i32,
                data,
            ),
            WebGLCommand::CompressedTexSubImage2D {
                target,
                level,
                xoffset,
                yoffset,
                size,
                format,
                ref data,
            } => {
                gl.compressed_tex_sub_image_2d(
                    target,
                    level,
                    xoffset,
                    yoffset,
                    size.width as i32,
                    size.height as i32,
                    format,
                    glow::CompressedPixelUnpackData::Slice(data),
                );
            },
            WebGLCommand::TexStorage2D(target, levels, internal_format, width, height) => {
                gl.tex_storage_2d(
                    target,
                    levels as i32,
                    internal_format.as_gl_constant(),
                    width as i32,
                    height as i32,
                );
            },
            WebGLCommand::TexStorage3D(target, levels, internal_format, width, height, depth) => {
                gl.tex_storage_3d(
                    target,
                    levels as i32,
                    internal_format.as_gl_constant(),
                    width as i32,
                    height as i32,
                    depth as i32,
                );
            },
            WebGLCommand::Finish(ref sender) => Self::finish(gl, sender),
            WebGLCommand::Flush => gl.flush(),
            WebGLCommand::GenerateMipmap(target) => gl.generate_mipmap(target),
            WebGLCommand::CreateVertexArray(id) => {
                create_named(gl, id.get(), Gl::create_vertex_array);
            },
            WebGLCommand::DeleteVertexArray(id) => {
                gl.delete_vertex_array(id.glow());
            },
            WebGLCommand::BindVertexArray(id) => {
                gl.bind_vertex_array(id.map(WebGLVertexArrayId::glow))
            },
            WebGLCommand::GetParameterBool(param, ref sender) => {
                sender.send(gl.get_parameter_bool(param as u32)).unwrap_or_default()
            },
            WebGLCommand::FenceSync(id) => {
                create_named(gl, id.get() as u32, |gl| {
                    gl.fence_sync(gl::SYNC_GPU_COMMANDS_COMPLETE, 0)
                });
            },
            WebGLCommand::IsSync(sync_id, ref sender) => {
                let value = gl.is_sync(sync_id.glow());
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::ClientWaitSync(sync_id, flags, timeout, ref sender) => {
                let value = gl.client_wait_sync(sync_id.glow(), flags, timeout as _);
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::WaitSync(sync_id, flags, timeout) => {
                gl.wait_sync(sync_id.glow(), flags, timeout as u64);
            },
            WebGLCommand::GetSyncParameter(sync_id, param, ref sender) => {
                let value = gl.get_sync_parameter_i32(sync_id.glow(), param);
                sender.send(value as u32).unwrap_or_default();
            },
            WebGLCommand::DeleteSync(sync_id) => {
                gl.delete_sync(sync_id.glow());
            },
            WebGLCommand::GetParameterBool4(param, ref sender) => {
                let value = gl.get_parameter_bool_array::<4>(param as u32);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetParameterInt(param, ref sender) => {
                sender.send(gl.get_parameter_i32(param as u32)).unwrap_or_default()
            },
            WebGLCommand::GetParameterUInt(param, ref sender) => {
                // All 32 bits of masks.
                sender
                    .send(gl.get_parameter_i32(param as u32) as u32)
                    .unwrap_or_default()
            },
            WebGLCommand::GetParameterInt2(param, ref sender) => {
                let mut value = [0; 2];
                gl.get_parameter_i32_slice(param as u32, &mut value);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetParameterInt4(param, ref sender) => {
                let mut value = [0; 4];
                gl.get_parameter_i32_slice(param as u32, &mut value);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetParameterFloat(param, ref sender) => {
                let mut value = [0.];
                gl.get_parameter_f32_slice(param as u32, &mut value);
                sender.send(value[0]).unwrap_or_default()
            },
            WebGLCommand::GetParameterFloat2(param, ref sender) => {
                let mut value = [0.; 2];
                gl.get_parameter_f32_slice(param as u32, &mut value);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetParameterFloat4(param, ref sender) => {
                let mut value = [0.; 4];
                gl.get_parameter_f32_slice(param as u32, &mut value);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetParameterString(param, ref sender) => {
                let gl_param = match param {
                    ParameterString::UnmaskedVendor => gl::VENDOR,
                    ParameterString::UnmaskedRenderer => gl::RENDERER,
                };
                let value = gl.get_parameter_string(gl_param);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetProgramValidateStatus(program, ref sender) => sender
                .send(gl.get_program_validate_status(program.glow()))
                .unwrap_or_default(),
            WebGLCommand::GetProgramActiveUniforms(program, ref sender) => sender
                .send(gl.get_program_parameter_i32(program.glow(), gl::ACTIVE_UNIFORMS))
                .unwrap_or_default(),
            WebGLCommand::GetCurrentVertexAttrib(index, ref sender) => {
                let mut value = [0.; 4];
                gl.get_vertex_attrib_parameter_f32_slice(
                    index,
                    gl::CURRENT_VERTEX_ATTRIB,
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetTexParameterFloat(target, param, ref sender) => {
                sender
                    .send(gl.get_tex_parameter_f32(target, param as u32))
                    .unwrap_or_default();
            },
            WebGLCommand::GetTexParameterInt(target, param, ref sender) => {
                sender
                    .send(gl.get_tex_parameter_i32(target, param as u32))
                    .unwrap_or_default();
            },
            WebGLCommand::GetTexParameterBool(target, param, ref sender) => {
                sender
                    .send(gl.get_tex_parameter_i32(target, param as u32) != 0)
                    .unwrap_or_default();
            },
            WebGLCommand::GetInternalFormatIntVec(target, internal_format, param, ref sender) => {
                match param {
                    InternalFormatIntVec::Samples => {
                        let mut count = [0; 1];
                        gl.get_internal_format_i32_slice(
                            target,
                            internal_format,
                            gl::NUM_SAMPLE_COUNTS,
                            &mut count,
                        );
                        assert!(count[0] >= 0);

                        let mut values = vec![0; count[0] as usize];
                        gl.get_internal_format_i32_slice(
                            target,
                            internal_format,
                            param as u32,
                            &mut values,
                        );
                        sender.send(values).unwrap_or_default()
                    },
                }
            },
            WebGLCommand::TexParameteri(target, param, value) => {
                gl.tex_parameter_i32(target, param, value)
            },
            WebGLCommand::TexParameterf(target, param, value) => {
                gl.tex_parameter_f32(target, param, value)
            },
            WebGLCommand::LinkProgram(program_id, ref sender) => {
                gl.link_program(program_id.glow());
                pending_links.insert(program_id, sender.clone());
            },
            WebGLCommand::FinishLink(program_id, wait) => {
                let done = wait || gl.get_program_completion_status(program_id.glow());
                if done && let Some(sender) = pending_links.remove(&program_id) {
                    // The page may have linked again, or gone.
                    let _ = sender.send(Self::link_info(gl, program_id));
                }
            },
            WebGLCommand::UseProgram(program_id) => gl.use_program(program_id.map(|p| p.glow())),
            WebGLCommand::DrawArrays { mode, first, count } => gl.draw_arrays(mode, first, count),
            WebGLCommand::DrawArraysInstanced {
                mode,
                first,
                count,
                primcount,
            } => gl.draw_arrays_instanced(mode, first, count, primcount),
            WebGLCommand::DrawElements {
                mode,
                count,
                type_,
                offset,
            } => gl.draw_elements(mode, count, type_, offset as _),
            WebGLCommand::DrawElementsInstanced {
                mode,
                count,
                type_,
                offset,
                primcount,
            } => gl.draw_elements_instanced(mode, count, type_, offset as i32, primcount),
            WebGLCommand::VertexAttribDivisor { index, divisor } => {
                gl.vertex_attrib_divisor(index, divisor)
            },
            WebGLCommand::GetUniformBool(program_id, loc, ref sender) => {
                let mut value = [0];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value[0] != 0).unwrap_or_default();
            },
            WebGLCommand::GetUniformBool2(program_id, loc, ref sender) => {
                let mut value = [0; 2];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                let value = [value[0] != 0, value[1] != 0];
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformBool3(program_id, loc, ref sender) => {
                let mut value = [0; 3];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                let value = [value[0] != 0, value[1] != 0, value[2] != 0];
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformBool4(program_id, loc, ref sender) => {
                let mut value = [0; 4];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                let value = [value[0] != 0, value[1] != 0, value[2] != 0, value[3] != 0];
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformInt(program_id, loc, ref sender) => {
                let mut value = [0];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value[0]).unwrap_or_default();
            },
            WebGLCommand::GetUniformInt2(program_id, loc, ref sender) => {
                let mut value = [0; 2];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformInt3(program_id, loc, ref sender) => {
                let mut value = [0; 3];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformInt4(program_id, loc, ref sender) => {
                let mut value = [0; 4];
                gl.get_uniform_i32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformUint(program_id, loc, ref sender) => {
                let mut value = [0];
                gl.get_uniform_u32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value[0]).unwrap_or_default();
            },
            WebGLCommand::GetUniformUint2(program_id, loc, ref sender) => {
                let mut value = [0; 2];
                gl.get_uniform_u32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformUint3(program_id, loc, ref sender) => {
                let mut value = [0; 3];
                gl.get_uniform_u32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformUint4(program_id, loc, ref sender) => {
                let mut value = [0; 4];
                gl.get_uniform_u32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat(program_id, loc, ref sender) => {
                let mut value = [0.];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value[0]).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat2(program_id, loc, ref sender) => {
                let mut value = [0.; 2];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat3(program_id, loc, ref sender) => {
                let mut value = [0.; 3];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat4(program_id, loc, ref sender) => {
                let mut value = [0.; 4];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat9(program_id, loc, ref sender) => {
                let mut value = [0.; 9];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat16(program_id, loc, ref sender) => {
                let mut value = [0.; 16];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetUniformFloat2x3(program_id, loc, ref sender) => {
                let mut value = [0.; 2 * 3];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformFloat2x4(program_id, loc, ref sender) => {
                let mut value = [0.; 2 * 4];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformFloat3x2(program_id, loc, ref sender) => {
                let mut value = [0.; 3 * 2];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformFloat3x4(program_id, loc, ref sender) => {
                let mut value = [0.; 3 * 4];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformFloat4x2(program_id, loc, ref sender) => {
                let mut value = [0.; 4 * 2];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformFloat4x3(program_id, loc, ref sender) => {
                let mut value = [0.; 4 * 3];
                gl.get_uniform_f32(
                    program_id.glow(),
                    &NativeUniformLocation(loc as u32),
                    &mut value,
                );
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GetUniformBlockIndex(program_id, ref name, ref sender) => {
                let name = to_name_in_compiled_shader(name);
                let index = gl.get_uniform_block_index(program_id.glow(), &name);
                // TODO(#34300): use Option<u32>
                sender.send(index.unwrap_or(gl::INVALID_INDEX)).unwrap_or_default();
            },
            WebGLCommand::GetUniformIndices(program_id, ref names, ref sender) => {
                let names = names
                    .iter()
                    .map(|name| to_name_in_compiled_shader(name))
                    .collect::<Vec<_>>();
                let name_strs = names.iter().map(|name| name.as_str()).collect::<Vec<_>>();
                let indices = gl
                    .get_uniform_indices(program_id.glow(), &name_strs)
                    .iter()
                    .map(|index| index.unwrap_or(gl::INVALID_INDEX))
                    .collect();
                sender.send(indices).unwrap_or_default();
            },
            WebGLCommand::GetActiveUniforms(program_id, ref indices, pname, ref sender) => {
                let results = gl.get_active_uniforms_parameter(program_id.glow(), indices, pname);
                sender.send(results).unwrap_or_default();
            },
            WebGLCommand::GetActiveUniformBlockName(program_id, block_idx, ref sender) => {
                let name = gl.get_active_uniform_block_name(program_id.glow(), block_idx);
                let name = from_name_in_compiled_shader(&name);
                sender.send(name).unwrap_or_default();
            },
            WebGLCommand::GetActiveUniformBlockParameter(
                program_id,
                block_idx,
                pname,
                ref sender,
            ) => {
                let size = match pname {
                    gl::UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => gl
                        .get_active_uniform_block_parameter_i32(
                            program_id.glow(),
                            block_idx,
                            gl::UNIFORM_BLOCK_ACTIVE_UNIFORMS,
                        ) as usize,
                    _ => 1,
                };
                let mut result = vec![0; size];
                gl.get_active_uniform_block_parameter_i32_slice(
                    program_id.glow(),
                    block_idx,
                    pname,
                    &mut result,
                );
                sender.send(result).unwrap_or_default();
            },
            WebGLCommand::UniformBlockBinding(program_id, block_idx, block_binding) => {
                gl.uniform_block_binding(program_id.glow(), block_idx, block_binding)
            },
            WebGLCommand::InitializeFramebuffer {
                color,
                depth,
                stencil,
            } => Self::initialize_framebuffer(gl, color, depth, stencil),
            WebGLCommand::BeginQuery(target, query_id) => {
                gl.begin_query(target, query_id.glow());
            },
            WebGLCommand::EndQuery(target) => {
                gl.end_query(target);
            },
            WebGLCommand::DeleteQuery(query_id) => {
                gl.delete_query(query_id.glow());
            },
            WebGLCommand::GenerateQuery(id) => {
                create_named(gl, id.get(), Gl::create_query);
            },
            WebGLCommand::GetQueryState(ref sender, query_id, pname) => {
                let value = gl.get_query_parameter_u32(query_id.glow(), pname);
                sender.send(value).unwrap_or_default()
            },
            WebGLCommand::GenerateSampler(id) => {
                create_named(gl, id.get(), Gl::create_sampler);
            },
            WebGLCommand::DeleteSampler(sampler_id) => {
                gl.delete_sampler(sampler_id.glow());
            },
            WebGLCommand::BindSampler(unit, sampler_id) => {
                gl.bind_sampler(unit, Some(sampler_id.glow()));
            },
            WebGLCommand::SetSamplerParameterInt(sampler_id, pname, value) => {
                gl.sampler_parameter_i32(sampler_id.glow(), pname, value);
            },
            WebGLCommand::SetSamplerParameterFloat(sampler_id, pname, value) => {
                gl.sampler_parameter_f32(sampler_id.glow(), pname, value);
            },
            WebGLCommand::GetSamplerParameterInt(sampler_id, pname, ref sender) => {
                let value = gl.get_sampler_parameter_i32(sampler_id.glow(), pname);
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::GetSamplerParameterFloat(sampler_id, pname, ref sender) => {
                let value = gl.get_sampler_parameter_f32(sampler_id.glow(), pname);
                sender.send(value).unwrap_or_default();
            },
            WebGLCommand::BindBufferBase(target, index, id) => {
                gl.bind_buffer_base(target, index, id.map(WebGLBufferId::glow))
            },
            WebGLCommand::BindBufferRange(target, index, id, offset, size) => {
                let id = id.map(WebGLBufferId::glow);
                gl.bind_buffer_range(target, index, id, offset as i32, size as i32)
            },
            WebGLCommand::ClearBufferfv(buffer, draw_buffer, ref value) => {
                gl.clear_buffer_f32_slice(buffer, draw_buffer as u32, value)
            },
            WebGLCommand::ClearBufferiv(buffer, draw_buffer, ref value) => {
                gl.clear_buffer_i32_slice(buffer, draw_buffer as u32, value)
            },
            WebGLCommand::ClearBufferuiv(buffer, draw_buffer, ref value) => {
                gl.clear_buffer_u32_slice(buffer, draw_buffer as u32, value)
            },
            WebGLCommand::ClearBufferfi(buffer, draw_buffer, depth, stencil) => {
                gl.clear_buffer_depth_stencil(buffer, draw_buffer as u32, depth, stencil)
            },
            WebGLCommand::InvalidateFramebuffer(target, ref attachments) => {
                gl.invalidate_framebuffer(target, attachments)
            },
            WebGLCommand::InvalidateSubFramebuffer(target, ref attachments, x, y, w, h) => {
                gl.invalidate_sub_framebuffer(target, attachments, x, y, w, h)
            },
            WebGLCommand::FramebufferTextureLayer(target, attachment, tex_id, level, layer) => {
                let tex_id = tex_id.map(WebGLTextureId::glow);
                let attach = |attachment| {
                    gl.framebuffer_texture_layer(target, attachment, tex_id, level, layer)
                };

                if attachment == gl::DEPTH_STENCIL_ATTACHMENT {
                    attach(gl::DEPTH_ATTACHMENT);
                    attach(gl::STENCIL_ATTACHMENT);
                } else {
                    attach(attachment)
                }
            },
            WebGLCommand::ReadBuffer(buffer) => gl.read_buffer(buffer),
            WebGLCommand::DrawBuffers(ref buffers) => gl.draw_buffers(buffers),
        }

        // If debug asertions are enabled, then check the error state.
        #[cfg(debug_assertions)]
        {
            let error = gl.get_error();
            if error != gl::NO_ERROR {
                log::error!("Last GL operation failed: {:?}", command);
                if error == gl::INVALID_FRAMEBUFFER_OPERATION {
                    let framebuffer_bindings =
                        gl.get_parameter_framebuffer(gl::DRAW_FRAMEBUFFER_BINDING);
                    debug!(
                        "(thread {:?}) Current draw framebuffer binding: {:?}",
                        ::std::thread::current().id(),
                        framebuffer_bindings
                    );
                }
                #[cfg(feature = "webgl_backtrace")]
                {
                    error!("Backtrace from failed WebGL API:\n{}", _backtrace.backtrace);
                    if let Some(backtrace) = _backtrace.js_backtrace {
                        error!("JS backtrace from failed WebGL API:\n{}", backtrace);
                    }
                }
                // TODO(servo#30568) revert to panic!() once underlying bug is fixed
                log::warn!(
                    "debug assertion failed! Unexpected WebGL error: 0x{:x} ({}) [{:?}]",
                    error,
                    error,
                    command
                );
            }
        }
    }

    /// Clears new attachments of the framebuffer, whatever the page has set.
    fn initialize_framebuffer(gl: &Gl, color: bool, depth: bool, stencil: bool) {
        let bits = [
            (color, gl::COLOR_BUFFER_BIT),
            (depth, gl::DEPTH_BUFFER_BIT),
            (stencil, gl::STENCIL_BUFFER_BIT),
        ]
        .iter()
        .fold(0, |bits, &(enabled, bit)| {
            bits | if enabled { bit } else { 0 }
        });

        let scissor = gl.is_enabled(gl::SCISSOR_TEST);
        let [red, green, blue, alpha] = gl.get_parameter_bool_array(gl::COLOR_WRITEMASK);
        let depth_mask = gl.get_parameter_bool(gl::DEPTH_WRITEMASK);
        let stencil_front = gl.get_parameter_i32(gl::STENCIL_WRITEMASK) as u32;
        let stencil_back = gl.get_parameter_i32(gl::STENCIL_BACK_WRITEMASK) as u32;
        let mut clear_color = [0.; 4];
        gl.get_parameter_f32_slice(gl::COLOR_CLEAR_VALUE, &mut clear_color);
        let clear_depth = gl.get_parameter_f32(gl::DEPTH_CLEAR_VALUE);
        let clear_stencil = gl.get_parameter_i32(gl::STENCIL_CLEAR_VALUE);

        gl.disable(gl::SCISSOR_TEST);
        gl.color_mask(true, true, true, true);
        gl.clear_color(0., 0., 0., 0.);
        gl.depth_mask(true);
        gl.clear_depth(1.);
        gl.stencil_mask(u32::MAX);
        gl.clear_stencil(0);
        gl.clear(bits);

        if scissor {
            gl.enable(gl::SCISSOR_TEST);
        }
        gl.color_mask(red, green, blue, alpha);
        let [r, g, b, a] = clear_color;
        gl.clear_color(r, g, b, a);
        gl.depth_mask(depth_mask);
        gl.clear_depth(clear_depth as f64);
        gl.stencil_mask_separate(gl::FRONT, stencil_front);
        gl.stencil_mask_separate(gl::BACK, stencil_back);
        gl.clear_stencil(clear_stencil);
    }

    fn link_info(gl: &Gl, program: WebGLProgramId) -> ProgramLinkInfo {
        let linked = gl.get_program_link_status(program.glow());
        if !linked {
            return ProgramLinkInfo {
                linked: false,
                active_attribs: vec![].into(),
                active_uniforms: vec![].into(),
                active_uniform_blocks: vec![].into(),
                transform_feedback_length: Default::default(),
                transform_feedback_mode: Default::default(),
            };
        }
        let num_active_attribs =
            gl.get_program_parameter_i32(program.glow(), gl::ACTIVE_ATTRIBUTES);
        let active_attribs = (0..num_active_attribs as u32)
            .map(|i| {
                let active_attribute = gl.get_active_attribute(program.glow(), i).unwrap();
                let name = &active_attribute.name;
                let location = if name.starts_with("gl_") {
                    None
                } else {
                    gl.get_attrib_location(program.glow(), name)
                };
                ActiveAttribInfo {
                    name: from_name_in_compiled_shader(name),
                    size: active_attribute.size,
                    type_: active_attribute.atype,
                    location,
                }
            })
            .collect::<Vec<_>>()
            .into();

        let num_active_uniforms = gl.get_program_parameter_i32(program.glow(), gl::ACTIVE_UNIFORMS);
        let active_uniforms = (0..num_active_uniforms as u32)
            .map(|i| {
                let active_uniform = gl.get_active_uniform(program.glow(), i).unwrap();
                let is_array = active_uniform.name.ends_with("[0]");
                let active_uniform_name = active_uniform
                    .name
                    .strip_suffix("[0]")
                    .unwrap_or_else(|| &active_uniform.name);
                ActiveUniformInfo {
                    base_name: from_name_in_compiled_shader(active_uniform_name).into(),
                    size: if is_array {
                        Some(active_uniform.size)
                    } else {
                        None
                    },
                    type_: active_uniform.utype,
                }
            })
            .collect::<Vec<_>>()
            .into();

        let num_active_uniform_blocks =
            gl.get_program_parameter_i32(program.glow(), gl::ACTIVE_UNIFORM_BLOCKS);
        let active_uniform_blocks = (0..num_active_uniform_blocks as u32)
            .map(|i| {
                let name = gl.get_active_uniform_block_name(program.glow(), i);
                let name = from_name_in_compiled_shader(&name);
                let size = gl.get_active_uniform_block_parameter_i32(
                    program.glow(),
                    i,
                    gl::UNIFORM_BLOCK_DATA_SIZE,
                );
                ActiveUniformBlockInfo {
                    name,
                    size,
                    binding: 0,
                }
            })
            .collect::<Vec<_>>()
            .into();

        let transform_feedback_length =
            gl.get_program_parameter_i32(program.glow(), gl::TRANSFORM_FEEDBACK_VARYINGS);
        let transform_feedback_mode =
            gl.get_program_parameter_i32(program.glow(), gl::TRANSFORM_FEEDBACK_BUFFER_MODE);

        ProgramLinkInfo {
            linked: true,
            active_attribs,
            active_uniforms,
            active_uniform_blocks,
            transform_feedback_length,
            transform_feedback_mode,
        }
    }

    fn finish(gl: &Gl, chan: &GenericSender<()>) {
        gl.finish();
        chan.send(()).unwrap_or_default();
    }

    fn shader_precision_format(
        gl: &Gl,
        shader_type: u32,
        precision_type: u32,
        chan: &GenericSender<(i32, i32, i32)>,
    ) {
        let format = gl
            .get_shader_precision_format(shader_type, precision_type)
            .unwrap_or_else(|| {
                ShaderPrecisionFormat::common_desktop_hardware(precision_type, true)
            });
        chan.send((format.range_min, format.range_max, format.precision))
            .unwrap_or_default();
    }

    /// This is an implementation of `getSupportedExtensions()` from
    /// <https://registry.khronos.org/webgl/specs/latest/1.0/#5.14>
    fn get_extensions(gl: &Gl, result_sender: &GenericSender<String>) {
        let _ = result_sender.send(gl.supported_extensions().iter().join(" "));
    }

    /// <https://www.khronos.org/registry/webgl/specs/latest/1.0/#5.14.6>
    fn get_framebuffer_attachment_parameter(
        gl: &Gl,
        target: u32,
        attachment: u32,
        pname: u32,
        chan: &GenericSender<i32>,
    ) {
        let parameter = gl.get_framebuffer_attachment_parameter_i32(target, attachment, pname);
        chan.send(parameter).unwrap_or_default();
    }

    /// <https://www.khronos.org/registry/webgl/specs/latest/1.0/#5.14.7>
    fn get_renderbuffer_parameter(gl: &Gl, target: u32, pname: u32, chan: &GenericSender<i32>) {
        let parameter = gl.get_renderbuffer_parameter_i32(target, pname);
        chan.send(parameter).unwrap_or_default();
    }

    fn uniform_location(
        gl: &Gl,
        program_id: WebGLProgramId,
        name: &str,
        chan: &GenericSender<Option<i32>>,
    ) {
        let location =
            gl.get_uniform_location(program_id.glow(), &to_name_in_compiled_shader(name));
        // (#34300): replace this with WebGLUniformId
        chan.send(location.map(|l| l.0 as i32)).unwrap_or_default();
    }

    fn shader_info_log(gl: &Gl, shader_id: WebGLShaderId, chan: &GenericSender<String>) {
        let log = gl.get_shader_info_log(shader_id.glow());
        chan.send(log).unwrap_or_default();
    }

    fn program_info_log(gl: &Gl, program_id: WebGLProgramId, chan: &GenericSender<String>) {
        let log = gl.get_program_info_log(program_id.glow());
        chan.send(log).unwrap_or_default();
    }

    #[inline]
    fn compile_shader(gl: &Gl, shader_id: WebGLShaderId, source: &str) {
        gl.shader_source(shader_id.glow(), source);
        gl.compile_shader(shader_id.glow());
    }
}

/// ANGLE adds a `_u` prefix to variable names:
///
/// <https://chromium.googlesource.com/angle/angle/+/855d964bd0d05f6b2cb303f625506cf53d37e94f>
///
/// To avoid hard-coding this we would need to use the `sh::GetAttributes` and `sh::GetUniforms`
/// API to look up the `x.name` and `x.mappedName` members.
const ANGLE_NAME_PREFIX: &str = "_u";

/// Adds `_u` prefix to variable names
fn to_name_in_compiled_shader(s: &str) -> String {
    map_dot_separated(s, |s, mapped| {
        mapped.push_str(ANGLE_NAME_PREFIX);
        mapped.push_str(s);
    })
}

/// Removes `_u` prefix from variable names
fn from_name_in_compiled_shader(s: &str) -> String {
    map_dot_separated(s, |s, mapped| {
        mapped.push_str(if let Some(stripped) = s.strip_prefix(ANGLE_NAME_PREFIX) {
            stripped
        } else {
            s
        })
    })
}

fn map_dot_separated<F: Fn(&str, &mut String)>(s: &str, f: F) -> String {
    let mut iter = s.split('.');
    let mut mapped = String::new();
    f(iter.next().unwrap(), &mut mapped);
    for s in iter {
        mapped.push('.');
        f(s, &mut mapped);
    }
    mapped
}

#[expect(clippy::too_many_arguments)]
fn prepare_pixels(
    internal_format: TexFormat,
    data_type: TexDataType,
    size: Size2D<u32>,
    unpacking_alignment: u32,
    alpha_treatment: Option<AlphaTreatment>,
    y_axis_treatment: YAxisTreatment,
    pixel_format: Option<PixelFormat>,
    mut pixels: Cow<[u8]>,
) -> Cow<[u8]> {
    // The page gave none. The contents are 0 then.
    if pixels.is_empty() {
        return pixels;
    }

    match alpha_treatment {
        Some(AlphaTreatment::Premultiply) => {
            if let Some(pixel_format) = pixel_format {
                match pixel_format {
                    PixelFormat::BGRA8 | PixelFormat::RGBA8 => {},
                    _ => unimplemented!("unsupported pixel format ({:?})", pixel_format),
                }
                premultiply_inplace(TexFormat::RGBA, TexDataType::UnsignedByte, pixels.to_mut());
            } else {
                premultiply_inplace(internal_format, data_type, pixels.to_mut());
            }
        },
        Some(AlphaTreatment::Unmultiply) => {
            assert!(pixel_format.is_some());
            unmultiply_inplace::<false>(pixels.to_mut());
        },
        None => {},
    }

    // There is nothing to change in a picture that has the right form.
    let pixel_format = pixel_format.filter(|pixel_format| {
        (*pixel_format, internal_format, data_type) !=
            (
                PixelFormat::RGBA8,
                TexFormat::RGBA,
                TexDataType::UnsignedByte,
            )
    });
    if let Some(pixel_format) = pixel_format {
        pixels = image_to_tex_image_data(
            pixel_format,
            internal_format,
            data_type,
            pixels.into_owned(),
        )
        .into();
    }

    if y_axis_treatment == YAxisTreatment::Flipped {
        // FINISHME: Consider doing premultiply and flip in a single mutable Vec.
        pixels = flip_pixels_y(
            internal_format,
            data_type,
            size.width as usize,
            size.height as usize,
            unpacking_alignment as usize,
            pixels.into_owned(),
        )
        .into();
    }

    pixels
}

/// Translates an image in rgba8 (red in the first byte) format to
/// the format that was requested of TexImage.
fn image_to_tex_image_data(
    pixel_format: PixelFormat,
    format: TexFormat,
    data_type: TexDataType,
    mut pixels: Vec<u8>,
) -> Vec<u8> {
    // hint for vector allocation sizing.
    let pixel_count = pixels.len() / 4;

    match pixel_format {
        PixelFormat::BGRA8 => pixels::rgba8_byte_swap_colors_inplace(&mut pixels),
        PixelFormat::RGBA8 => {},
        _ => unimplemented!("unsupported pixel format ({:?})", pixel_format),
    }

    match (format, data_type) {
        (TexFormat::RGBA, TexDataType::UnsignedByte) |
        (TexFormat::RGBA8, TexDataType::UnsignedByte) => pixels,
        (TexFormat::RGB, TexDataType::UnsignedByte) |
        (TexFormat::RGB8, TexDataType::UnsignedByte) => {
            for i in 0..pixel_count {
                let rgb = {
                    let rgb = &pixels[i * 4..i * 4 + 3];
                    [rgb[0], rgb[1], rgb[2]]
                };
                pixels[i * 3..i * 3 + 3].copy_from_slice(&rgb);
            }
            pixels.truncate(pixel_count * 3);
            pixels
        },
        (TexFormat::Alpha, TexDataType::UnsignedByte) => {
            for i in 0..pixel_count {
                let p = pixels[i * 4 + 3];
                pixels[i] = p;
            }
            pixels.truncate(pixel_count);
            pixels
        },
        (TexFormat::Luminance, TexDataType::UnsignedByte) => {
            for i in 0..pixel_count {
                let p = pixels[i * 4];
                pixels[i] = p;
            }
            pixels.truncate(pixel_count);
            pixels
        },
        (TexFormat::LuminanceAlpha, TexDataType::UnsignedByte) => {
            for i in 0..pixel_count {
                let (lum, a) = {
                    let rgba = &pixels[i * 4..i * 4 + 4];
                    (rgba[0], rgba[3])
                };
                pixels[i * 2] = lum;
                pixels[i * 2 + 1] = a;
            }
            pixels.truncate(pixel_count * 2);
            pixels
        },
        (TexFormat::RGBA, TexDataType::UnsignedShort4444) => {
            for i in 0..pixel_count {
                let p = {
                    let rgba = &pixels[i * 4..i * 4 + 4];
                    ((rgba[0] as u16 & 0xf0) << 8) |
                        ((rgba[1] as u16 & 0xf0) << 4) |
                        (rgba[2] as u16 & 0xf0) |
                        ((rgba[3] as u16 & 0xf0) >> 4)
                };
                NativeEndian::write_u16(&mut pixels[i * 2..i * 2 + 2], p);
            }
            pixels.truncate(pixel_count * 2);
            pixels
        },
        (TexFormat::RGBA, TexDataType::UnsignedShort5551) => {
            for i in 0..pixel_count {
                let p = {
                    let rgba = &pixels[i * 4..i * 4 + 4];
                    ((rgba[0] as u16 & 0xf8) << 8) |
                        ((rgba[1] as u16 & 0xf8) << 3) |
                        ((rgba[2] as u16 & 0xf8) >> 2) |
                        ((rgba[3] as u16) >> 7)
                };
                NativeEndian::write_u16(&mut pixels[i * 2..i * 2 + 2], p);
            }
            pixels.truncate(pixel_count * 2);
            pixels
        },
        (TexFormat::RGB, TexDataType::UnsignedShort565) => {
            for i in 0..pixel_count {
                let p = {
                    let rgb = &pixels[i * 4..i * 4 + 3];
                    ((rgb[0] as u16 & 0xf8) << 8) |
                        ((rgb[1] as u16 & 0xfc) << 3) |
                        ((rgb[2] as u16 & 0xf8) >> 3)
                };
                NativeEndian::write_u16(&mut pixels[i * 2..i * 2 + 2], p);
            }
            pixels.truncate(pixel_count * 2);
            pixels
        },
        _ => convert_rgba8(format, data_type, &pixels),
    }
}

/// Turns RGBA pixels with 8 bits for each color into those of another format. Floats are 0 to 1,
/// and integers are as they were.
fn convert_rgba8(format: TexFormat, data_type: TexDataType, pixels: &[u8]) -> Vec<u8> {
    use TexDataType::*;
    let channels: &[usize] = match format.to_unsized() {
        TexFormat::Red | TexFormat::RedInteger | TexFormat::Luminance => &[0],
        TexFormat::RG | TexFormat::RGInteger => &[0, 1],
        TexFormat::RGB | TexFormat::RGBInteger => &[0, 1, 2],
        TexFormat::RGBA | TexFormat::RGBAInteger => &[0, 1, 2, 3],
        TexFormat::LuminanceAlpha => &[0, 3],
        TexFormat::Alpha => &[3],
        _ => {
            warn!("Cannot put a picture into {format:?}");
            &[]
        },
    };
    let size = match data_type.components_per_element() {
        1 => channels.len() * data_type.element_size() as usize,
        _ => data_type.element_size() as usize,
    };
    let mut converted = Vec::with_capacity(pixels.len() / 4 * size);
    let float = |value: u8| value as f32 / 255.;
    for pixel in pixels.chunks_exact(4) {
        // The formats that pack a pixel into one number.
        let packed = match data_type {
            UnsignedInt2101010Rev => {
                let part = |value: u8, max: f32| (float(value) * max).round() as u32;
                part(pixel[0], 1023.) |
                    part(pixel[1], 1023.) << 10 |
                    part(pixel[2], 1023.) << 20 |
                    part(pixel[3], 3.) << 30
            },
            UnsignedInt10f11f11fRev => {
                // Such floats are the upper bits of a half float without its sign.
                let half = |value: u8| f16::from_f32(float(value)).to_bits() as u32;
                half(pixel[0]) >> 4 | half(pixel[1]) >> 4 << 11 | half(pixel[2]) >> 5 << 22
            },
            UnsignedInt5999Rev => {
                // With this exponent, 256 is 1.
                let part = |value: u8| (float(value) * 256.).round() as u32;
                part(pixel[0]) | part(pixel[1]) << 9 | part(pixel[2]) << 18 | 16 << 27
            },
            _ => {
                for &channel in channels {
                    let value = pixel[channel];
                    match data_type {
                        UnsignedByte => converted.push(value),
                        Float => converted.extend_from_slice(&float(value).to_ne_bytes()),
                        HalfFloat => {
                            let half = f16::from_f32(float(value));
                            converted.extend_from_slice(&half.to_bits().to_ne_bytes())
                        },
                        // No picture may go into any other, but the size must be right.
                        _ => converted
                            .resize(converted.len() + data_type.element_size() as usize, value),
                    }
                }
                continue;
            },
        };
        converted.extend_from_slice(&packed.to_ne_bytes());
    }
    converted
}

fn premultiply_inplace(format: TexFormat, data_type: TexDataType, pixels: &mut [u8]) {
    match (format, data_type) {
        (TexFormat::RGBA, TexDataType::UnsignedByte) => {
            pixels::rgba8_premultiply_inplace(pixels);
        },
        (TexFormat::LuminanceAlpha, TexDataType::UnsignedByte) => {
            for la in pixels.chunks_mut(2) {
                la[0] = pixels::multiply_u8_color(la[0], la[1]);
            }
        },
        (TexFormat::RGBA, TexDataType::UnsignedShort5551) => {
            for rgba in pixels.chunks_mut(2) {
                if NativeEndian::read_u16(rgba) & 1 == 0 {
                    NativeEndian::write_u16(rgba, 0);
                }
            }
        },
        (TexFormat::RGBA, TexDataType::UnsignedShort4444) => {
            for rgba in pixels.chunks_mut(2) {
                let pix = NativeEndian::read_u16(rgba);
                let extend_to_8_bits = |val| (val | (val << 4)) as u8;
                let r = extend_to_8_bits((pix >> 12) & 0x0f);
                let g = extend_to_8_bits((pix >> 8) & 0x0f);
                let b = extend_to_8_bits((pix >> 4) & 0x0f);
                let a = extend_to_8_bits(pix & 0x0f);
                NativeEndian::write_u16(
                    rgba,
                    (((pixels::multiply_u8_color(r, a) & 0xf0) as u16) << 8) |
                        (((pixels::multiply_u8_color(g, a) & 0xf0) as u16) << 4) |
                        ((pixels::multiply_u8_color(b, a) & 0xf0) as u16) |
                        ((a & 0x0f) as u16),
                );
            }
        },
        // Other formats don't have alpha, so return their data untouched.
        _ => {},
    }
}

/// Flips the pixels in the Vec on the Y axis.
fn flip_pixels_y(
    internal_format: TexFormat,
    data_type: TexDataType,
    width: usize,
    height: usize,
    unpacking_alignment: usize,
    pixels: Vec<u8>,
) -> Vec<u8> {
    let cpp = (data_type.element_size() * internal_format.components() /
        data_type.components_per_element()) as usize;

    let stride = (width * cpp + unpacking_alignment - 1) & !(unpacking_alignment - 1);

    let mut flipped = Vec::<u8>::with_capacity(pixels.len());

    for y in 0..height {
        let flipped_y = height - 1 - y;
        let start = flipped_y * stride;

        flipped.extend_from_slice(&pixels[start..(start + width * cpp)]);
        flipped.resize((y + 1) * stride, 0);
    }

    flipped
}

/// Returns the bytes per pixel of a `readPixels` format and type, including the integer
/// formats and the packed types that glow's size helpers reject.
fn read_pixels_bytes_per_pixel(format: u32, pixel_type: u32) -> usize {
    let components = match format {
        gl::RED | gl::RED_INTEGER | gl::ALPHA | gl::LUMINANCE => 1,
        gl::RG | gl::RG_INTEGER | gl::LUMINANCE_ALPHA => 2,
        gl::RGB | gl::RGB_INTEGER => 3,
        gl::RGBA | gl::RGBA_INTEGER => 4,
        _ => unreachable!("readPixels formats are validated on the script side"),
    };
    match pixel_type {
        gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 | gl::UNSIGNED_SHORT_5_6_5 => 2,
        gl::UNSIGNED_INT_2_10_10_10_REV |
        gl::UNSIGNED_INT_10F_11F_11F_REV |
        gl::UNSIGNED_INT_5_9_9_9_REV => 4,
        _ => components * bytes_per_type(pixel_type),
    }
}

/// Makes an object with the name that the page has chosen for it.
fn create_named<T>(gl: &Gl, name: u32, create: impl Fn(&Gl) -> Result<T, String>) {
    gl.name_next(name);
    if let Err(error) = create(gl) {
        warn!("Could not make a WebGL object: {error}");
    }
}
