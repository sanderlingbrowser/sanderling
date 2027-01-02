/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use pixels::Snapshot;
use script_bindings::cformat;
use script_bindings::codegen::GenericBindings::WebGPUBinding::{
    GPUTextureFormat, GPUTextureUsageConstants,
};
use script_bindings::reflector::{Reflector, reflect_weak_referenceable_dom_object};
use script_bindings::trace::RootedTraceableBox;
use script_webgpu::gpuconvert::convert_texture_descriptor;
use servo_base::{Epoch, generic_channel};
use servo_constellation_traits::ScriptToConstellationMessage;
use webgpu_traits::{
    ContextConfiguration, PendingTexture, WebGPU, WebGPUContextId, WebGPURequest,
};
use webrender_api::{ImageFormat, ImageKey};

use super::gputexture::GPUTexture;
use crate::canvas_context::{CanvasContext, HTMLCanvasElementOrOffscreenCanvas};
use crate::dom::bindings::codegen::Bindings::WebGPUBinding::GPUTexture_Binding::GPUTextureMethods;
use crate::dom::bindings::codegen::Bindings::WebGPUBinding::{
    GPUCanvasAlphaMode, GPUCanvasConfiguration, GPUCanvasContextMethods, GPUExtent3D,
    GPUExtent3DDict, GPUObjectDescriptorBase, GPUTextureDescriptor, GPUTextureDimension,
};
use crate::dom::bindings::codegen::UnionTypes::HTMLCanvasElementOrOffscreenCanvas as RootedHTMLCanvasElementOrOffscreenCanvas;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::USVString;
use crate::dom::globalscope::GlobalScope;

/// <https://gpuweb.github.io/gpuweb/#supported-context-formats>
fn supported_context_format(format: GPUTextureFormat) -> bool {
    // TODO: GPUTextureFormat::Rgba16float
    matches!(
        format,
        GPUTextureFormat::Bgra8unorm | GPUTextureFormat::Rgba8unorm
    )
}

#[derive(JSTraceable, MallocSizeOf)]
struct DroppableGPUCanvasContext {
    #[no_trace]
    context_id: Cell<WebGPUContextId>,
    #[no_trace]
    channel: RefCell<WebGPU>,
    /// Sanderling: see [`GPUCanvasContext::present_in_image`]. The image is the canvas element's.
    is_elsewhere: Cell<bool>,
}

impl Drop for DroppableGPUCanvasContext {
    fn drop(&mut self) {
        let context_id = self.context_id.get();
        let request = WebGPURequest::DestroyContext {
            context_id,
            keeps_picture: self.is_elsewhere.get(),
        };
        if let Err(error) = self.channel.borrow().0.send(request) {
            debug!("Failed to send DestroyContext({context_id:?}): {error}");
        }
    }
}

#[dom_struct]
pub(crate) struct GPUCanvasContext {
    reflector_: Reflector,
    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-canvas>
    canvas: HTMLCanvasElementOrOffscreenCanvas,
    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-configuration-slot>
    configuration: RefCell<Option<GPUCanvasConfiguration>>,
    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-texturedescriptor-slot>
    texture_descriptor: RefCell<Option<GPUTextureDescriptor>>,
    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-currenttexture-slot>
    current_texture: MutNullableDom<GPUTexture>,
    /// Set if image is cleared
    /// (usually done by [`GPUCanvasContext::replace_drawing_buffer`])
    cleared: Cell<bool>,
    /// Sanderling: see [`GPUCanvasContext::present_in_image`].
    #[no_trace]
    image_key_sent: Cell<Option<ImageKey>>,
    droppable: DroppableGPUCanvasContext,
}

impl GPUCanvasContext {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_inherited(
        global: &GlobalScope,
        canvas: HTMLCanvasElementOrOffscreenCanvas,
        channel: WebGPU,
    ) -> Self {
        let context_id = WebGPUContextId(global.wgpu_id_hub().create_context_id());
        if let Err(error) = channel.0.send(WebGPURequest::CreateContext { context_id }) {
            warn!("Failed to send CreateContext ({error:?})");
        }

        Self {
            reflector_: Reflector::new(),
            canvas,
            configuration: RefCell::new(None),
            texture_descriptor: RefCell::new(None),
            current_texture: MutNullableDom::default(),
            cleared: Cell::new(true),
            image_key_sent: Cell::new(None),
            droppable: DroppableGPUCanvasContext {
                context_id: Cell::new(context_id),
                channel: RefCell::new(channel),
                is_elsewhere: Cell::new(false),
            },
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        canvas: &RootedHTMLCanvasElementOrOffscreenCanvas,
        channel: WebGPU,
    ) -> DomRoot<Self> {
        reflect_weak_referenceable_dom_object(
            cx,
            Rc::new(GPUCanvasContext::new_inherited(
                global,
                HTMLCanvasElementOrOffscreenCanvas::from(canvas),
                channel,
            )),
            global,
        )
    }
}

// Abstract ops from spec
impl GPUCanvasContext {
    pub(crate) fn set_image_key(&self, image_key: ImageKey, proof: u64) {
        if let Err(error) = self.droppable.channel.borrow().0.send(WebGPURequest::SetImageKey {
            context_id: self.context_id(),
            image_key,
            proof,
        }) {
            warn!(
                "Failed to send WebGPURequest::SetImageKey({:?}) ({error})",
                self.context_id()
            );
        }
    }

    /// <https://gpuweb.github.io/gpuweb/#abstract-opdef-updating-the-rendering-of-a-webgpu-canvas>
    pub(crate) fn update_rendering(&self, canvas_epoch: Option<Epoch>) -> bool {
        // Present by updating the image in WebRender. This will copy the texture into
        // the presentation buffer and use it for presenting or send a cleared image to WebRender.
        let sent = self.droppable.channel.borrow().0.send(WebGPURequest::Present {
            context_id: self.context_id(),
            pending_texture: self.pending_texture(),
            canvas_epoch,
        });
        if let Err(error) = &sent {
            warn!(
                "Failed to send WebGPURequest::Present({:?}) ({error})",
                self.context_id()
            );
        }

        // 1. Expire the current texture of context.
        self.expire_current_texture(true);

        // Sanderling: nobody waits for a picture that will not come.
        sent.is_ok()
    }

    /// Sanderling: shows what was drawn in the image of a canvas element in another thread.
    pub(crate) fn present_in_image(&self, image_key: ImageKey, proof: u64) {
        if self.image_key_sent.replace(Some(image_key)) != Some(image_key) {
            self.droppable.is_elsewhere.set(true);
            self.set_image_key(image_key, proof);
        }
        self.update_rendering(None);
    }

    /// Sanderling: the process with WebGPU has crashed, and the page goes on with a device of the
    /// next one. That one does not know this canvas yet, and its image went with the old one.
    fn move_to(&self, no_gc: &NoGC, channel: WebGPU) {
        let context_id = WebGPUContextId(self.global().wgpu_id_hub().create_context_id());
        if let Err(error) = channel.0.send(WebGPURequest::CreateContext { context_id }) {
            warn!("Failed to send CreateContext ({error:?})");
        }
        self.droppable.context_id.set(context_id);
        self.droppable.channel.replace(channel);
        self.image_key_sent.set(None);
        let element = match self.canvas() {
            Some(RootedHTMLCanvasElementOrOffscreenCanvas::HTMLCanvasElement(canvas)) => {
                Some(canvas)
            },
            Some(RootedHTMLCanvasElementOrOffscreenCanvas::OffscreenCanvas(canvas)) => {
                canvas.placeholder()
            },
            None => None,
        };
        if let Some(element) = element {
            element.show_offscreen_context(no_gc);
        }
    }

    /// The way from this context to WebGPU. `None` if there is no WebGPU.
    pub(crate) fn request_channel(global: &GlobalScope) -> Option<WebGPU> {
        let (sender, receiver) = generic_channel::channel()?;
        global
            .script_to_constellation_chan()
            .send(ScriptToConstellationMessage::GetWebGPUChan(sender))
            .ok()?;
        receiver.recv().ok().flatten()
    }

    /// <https://gpuweb.github.io/gpuweb/#abstract-opdef-gputexturedescriptor-for-the-canvas-and-configuration>
    fn texture_descriptor_for_canvas_and_configuration(
        &self,
        configuration: &GPUCanvasConfiguration,
    ) -> GPUTextureDescriptor {
        let size = self.size();
        GPUTextureDescriptor {
            size: GPUExtent3D::GPUExtent3DDict(GPUExtent3DDict {
                width: size.width,
                height: size.height,
                depthOrArrayLayers: 1,
            }),
            format: configuration.format,
            usage: configuration.usage,
            viewFormats: configuration.viewFormats.clone(),
            // All other members set to their defaults.
            mipLevelCount: 1,
            sampleCount: 1,
            parent: GPUObjectDescriptorBase {
                label: USVString::default(),
            },
            dimension: GPUTextureDimension::_2d,
        }
    }

    /// <https://gpuweb.github.io/gpuweb/#abstract-opdef-expire-the-current-texture>
    fn expire_current_texture(&self, skip_dirty: bool) {
        // 1. If context.[[currentTexture]] is not null:

        if let Some(current_texture) = self.current_texture.take() {
            // 1.2 Set context.[[currentTexture]] to null.

            // 1.1 Call context.[[currentTexture]].destroy()
            // (without destroying context.[[drawingBuffer]])
            // to terminate write access to the image.
            current_texture.Destroy()
            // we can safely destroy content here,
            // because we already copied content when doing present
            // or current texture is getting cleared
        }
        // We skip marking the canvas as dirty again if we are already
        // in the process of updating the rendering.
        if !skip_dirty {
            // texture is either cleared or applied to canvas
            self.mark_as_dirty();
        }
    }

    /// <https://gpuweb.github.io/gpuweb/#abstract-opdef-replace-the-drawing-buffer>
    fn replace_drawing_buffer(&self) {
        // 1. Expire the current texture of context.
        self.expire_current_texture(false);
        // 2. Let configuration be context.[[configuration]].
        // 3. Set context.[[drawingBuffer]] to
        // a transparent black image of the same size as context.canvas
        self.cleared.set(true);
    }
}

// Internal helper methods
impl GPUCanvasContext {
    fn context_configuration(&self) -> Option<ContextConfiguration> {
        let configuration = self.configuration.borrow();
        let configuration = configuration.as_ref()?;
        Some(ContextConfiguration {
            device_id: configuration.device.id().0,
            queue_id: configuration.device.queue_id().0,
            format: match configuration.format {
                GPUTextureFormat::Bgra8unorm => ImageFormat::BGRA8,
                GPUTextureFormat::Rgba8unorm => ImageFormat::RGBA8,
                _ => unreachable!("Configure method should set valid texture format"),
            },
            is_opaque: matches!(configuration.alphaMode, GPUCanvasAlphaMode::Opaque),
            size: self.size(),
        })
    }

    fn pending_texture(&self) -> Option<PendingTexture> {
        self.current_texture.get().map(|texture| PendingTexture {
            texture_id: texture.id().0,
            configuration: self
                .context_configuration()
                .expect("Context should be configured if there is a texture."),
        })
    }
}

impl CanvasContext for GPUCanvasContext {
    type ID = WebGPUContextId;

    fn context_id(&self) -> WebGPUContextId {
        self.droppable.context_id.get()
    }

    /// <https://gpuweb.github.io/gpuweb/#abstract-opdef-update-the-canvas-size>
    fn resize(&self) {
        // 1. Replace the drawing buffer of context.
        self.replace_drawing_buffer();
        // 2. Let configuration be context.[[configuration]]
        let configuration = self.configuration.borrow();
        // 3. If configuration is not null:
        if let Some(configuration) = configuration.as_ref() {
            // 3.1. Set context.[[textureDescriptor]] to the
            // GPUTextureDescriptor for the canvas and configuration(canvas, configuration).
            self.texture_descriptor.replace(Some(
                self.texture_descriptor_for_canvas_and_configuration(configuration),
            ));
        }
    }

    fn reset_bitmap(&self) {
        self.replace_drawing_buffer();
    }

    /// <https://gpuweb.github.io/gpuweb/#ref-for-abstract-opdef-get-a-copy-of-the-image-contents-of-a-context%E2%91%A5>
    fn get_image_data(&self) -> Option<Snapshot> {
        // 1. Return a copy of the image contents of context.
        Some(if self.cleared.get() {
            Snapshot::cleared(self.size())
        } else {
            let (sender, receiver) = generic_channel::channel().unwrap();
            self.droppable
                .channel
                .borrow()
                .0
                .send(WebGPURequest::GetImage {
                    context_id: self.context_id(),
                    // We need to read from the pending texture, if one exists.
                    pending_texture: self.pending_texture(),
                    sender,
                })
                .ok()?;
            receiver.recv().ok()?.to_owned()
        })
    }

    fn canvas(&self) -> Option<RootedHTMLCanvasElementOrOffscreenCanvas> {
        Some(RootedHTMLCanvasElementOrOffscreenCanvas::from(&self.canvas))
    }

    fn mark_as_dirty(&self) {
        self.canvas.mark_as_dirty();
    }
}

impl GPUCanvasContextMethods<crate::DomTypeHolder> for GPUCanvasContext {
    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-canvas>
    fn Canvas(&self) -> RootedHTMLCanvasElementOrOffscreenCanvas {
        RootedHTMLCanvasElementOrOffscreenCanvas::from(&self.canvas)
    }

    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-configure>
    fn Configure(
        &self,
        cx: &mut JSContext,
        configuration: &GPUCanvasConfiguration,
    ) -> Fallible<()> {
        // 1. Let device be configuration.device
        let device = &configuration.device;

        // 6. Let descriptor be the GPUTextureDescriptor for the canvas and configuration.
        let descriptor = self.texture_descriptor_for_canvas_and_configuration(configuration);

        // 2. Validate texture format required features of configuration.format with device.[[device]].
        // 3. Validate texture format required features of each element of configuration.viewFormats with device.[[device]].
        let (mut wgpu_descriptor, _) =
            convert_texture_descriptor::<crate::DomTypeHolder>(&descriptor, device)?;
        wgpu_descriptor.label = Some(Cow::Borrowed(
            "dummy texture for texture descriptor validation",
        ));

        // 4. If Supported context formats does not contain configuration.format, throw a TypeError
        if !supported_context_format(configuration.format) {
            return Err(Error::Type(cformat!(
                "Unsupported context format: {:?}",
                configuration.format
            )));
        }

        // 5. If configuration.usage includes the TRANSIENT_ATTACHMENT bit, throw a TypeError.
        if configuration.usage & GPUTextureUsageConstants::TRANSIENT_ATTACHMENT != 0 {
            return Err(Error::Type(
                c"configuration.usage includes the TRANSIENT_ATTACHMENT bit".into(),
            ));
        }

        if !device.channel().0.is_same(&self.droppable.channel.borrow().0) {
            self.move_to(cx.no_gc(), device.channel());
        }

        // 7. Let this.[[configuration]] to configuration.
        self.configuration.replace(Some(configuration.clone()));

        // 8. Set this.[[textureDescriptor]] to descriptor.
        self.texture_descriptor.replace(Some(descriptor));

        // 9. Replace the drawing buffer of this.
        self.replace_drawing_buffer();

        // 10. Issue the subsequent steps on the Device timeline of device.
        // 10.1. Validate texture descriptor
        let texture_id = self.global().wgpu_id_hub().create_texture_id();
        let _ = self
            .droppable
            .channel
            .borrow()
            .0
            .send(WebGPURequest::ValidateTextureDescriptor {
                device_id: device.id().0,
                texture_id,
                descriptor: wgpu_descriptor,
            });

        Ok(())
    }

    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-unconfigure>
    fn Unconfigure(&self) {
        // 1. Set this.[[configuration]] to null.
        self.configuration.take();
        // 2. Set this.[[textureDescriptor]] to null.
        self.current_texture.take();
        // 3. Replace the drawing buffer of this.
        self.replace_drawing_buffer();
    }

    /// <https://www.w3.org/TR/webgpu/#dom-gpucanvascontext-getconfiguration>
    fn GetConfiguration(&self) -> Option<RootedTraceableBox<GPUCanvasConfiguration>> {
        self.configuration
            .borrow()
            .clone()
            .map(RootedTraceableBox::new)
    }

    /// <https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-getcurrenttexture>
    fn GetCurrentTexture(&self, cx: &mut JSContext) -> Fallible<DomRoot<GPUTexture>> {
        // 1. If this.[[configuration]] is null, throw an InvalidStateError and return.
        let configuration = self.configuration.borrow();
        let Some(configuration) = configuration.as_ref() else {
            return Err(Error::InvalidState(Some(
                "GPUCanvasContext is not configured".into(),
            )));
        };
        // 2. Assert this.[[textureDescriptor]] is not null.
        let texture_descriptor = self.texture_descriptor.borrow();
        let texture_descriptor = texture_descriptor.as_ref().unwrap();
        // 3. Let device be this.[[configuration]].device.
        let device = &configuration.device;
        let current_texture = if let Some(current_texture) = self.current_texture.get() {
            current_texture
        } else {
            // If this.[[currentTexture]] is null:
            // 4.1. Replace the drawing buffer of this.
            self.replace_drawing_buffer();
            // 4.2. Set this.[[currentTexture]] to the result of calling device.createTexture() with this.[[textureDescriptor]],
            // except with the GPUTexture’s underlying storage pointing to this.[[drawingBuffer]].
            let current_texture = GPUTexture::create(cx, device, texture_descriptor, true)?;
            self.current_texture.set(Some(&current_texture));

            // The content of the texture is the content of the canvas.
            self.cleared.set(false);

            current_texture
        };
        // 6. Return this.[[currentTexture]].
        Ok(current_texture)
    }
}
