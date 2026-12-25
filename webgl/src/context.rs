//! The commands of WebGL, with the names and types that `glow` has for them.

use std::cell::{RefCell, RefMut};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use glow::*;
use sanderling_picture::{Finishing, Front};
use sanderling_shader::InputKind;

use crate::copies::{self, ClearColor};
use crate::draw::Indices;
use crate::framebuffer::{Renderbuffer, Source};
use crate::gpu::Gpu;
use crate::pixels;
use crate::program::{Linked, ProgramObject, ShaderObject};
use crate::state::{Feedback, MAX_UNIFORM_BINDINGS, Query, QueryResult, Range, State, StencilFace};
use crate::texture::{self, Data, Pixels, SamplerState};
use crate::vertices::{Constant, Layout, MAX_ATTRIBUTES, VertexArray};

#[derive(Clone, Copy, Debug)]
pub struct ContextOptions {
    pub webgl2: bool,
    pub size: [u32; 2],
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub preserve_drawing_buffer: bool,
}

/// A WebGL context. Not all errors of OpenGL are noticed, since the page's side has checked
/// most arguments before.
pub struct Context {
    state: RefCell<State>,
}

type Outcome = Result<(), u32>;

fn unsigned<const N: usize>(values: [i32; N]) -> Result<[u32; N], u32> {
    if values.iter().any(|value| *value < 0) {
        return Err(INVALID_VALUE);
    }
    Ok(values.map(|value| value as u32))
}

impl State {
    fn image(
        &mut self,
        pixels: PixelUnpackData,
        format: u32,
        ty: u32,
        then: impl FnOnce(&mut Self, &Pixels) -> Outcome,
    ) -> Outcome {
        self.commands();
        self.texture_epoch += 1;
        let unpack = self.unpack;
        let new = |data| Pixels {
            format,
            ty,
            unpack,
            data,
        };
        match pixels {
            PixelUnpackData::Slice(data) => then(self, &new(data.into())),
            PixelUnpackData::BufferOffset(offset) => {
                let shared = self.buffer(PIXEL_UNPACK_BUFFER)?;
                let buffer = shared.borrow();
                let gpu = buffer.gpu.as_ref().ok_or(INVALID_OPERATION)?;
                if u64::from(offset) > buffer.size {
                    return Err(INVALID_OPERATION);
                }
                let data = Data::Buffer {
                    buffer: gpu,
                    in_use: &buffer.in_use,
                    offset: offset.into(),
                };
                then(self, &new(data))
            }
        }
    }

    fn tex_image(
        &mut self,
        target: u32,
        level: i32,
        internal: i32,
        size: [i32; 3],
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) -> Outcome {
        let texture = self.texture(target)?;
        let ([level], size) = (unsigned([level])?, unsigned(size)?);
        self.image(pixels, format, ty, |state, pixels| {
            texture.borrow_mut().tex_image(
                &mut state.recorder,
                target,
                level,
                internal as u32,
                size,
                pixels,
            )
        })
    }

    fn tex_sub_image(
        &mut self,
        target: u32,
        level: i32,
        offset: [i32; 3],
        size: [i32; 3],
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) -> Outcome {
        let texture = self.texture(target)?;
        let ([level], offset, size) = (unsigned([level])?, unsigned(offset)?, unsigned(size)?);
        self.image(pixels, format, ty, |state, pixels| {
            texture.borrow_mut().tex_sub_image(
                &mut state.recorder,
                target,
                level,
                offset,
                size,
                pixels,
            )
        })
    }

    fn tex_storage(&mut self, target: u32, levels: i32, format: u32, size: [i32; 3]) -> Outcome {
        let texture = self.texture(target)?;
        let ([levels], size) = (unsigned([levels])?, unsigned(size)?);
        self.texture_epoch += 1;
        texture
            .borrow_mut()
            .tex_storage(self.commands(), levels, format, size)
    }

    fn compressed_tex_image(
        &mut self,
        target: u32,
        level: i32,
        format: i32,
        size: [i32; 3],
        data: &[u8],
    ) -> Outcome {
        let texture = self.texture(target)?;
        let ([level], size) = (unsigned([level])?, unsigned(size)?);
        self.texture_epoch += 1;
        let data = Data::Bytes(data);
        texture.borrow_mut().compressed_tex_image(
            self.commands(),
            target,
            level,
            format as u32,
            size,
            data,
        )
    }

    fn compressed_tex_sub_image(
        &mut self,
        target: u32,
        level: i32,
        offset: [i32; 3],
        size: [i32; 3],
        format: u32,
        data: CompressedPixelUnpackData,
    ) -> Outcome {
        let texture = self.texture(target)?;
        let ([level], offset, size) = (unsigned([level])?, unsigned(offset)?, unsigned(size)?);
        self.commands();
        self.texture_epoch += 1;
        let mut texture = texture.borrow_mut();
        if texture.level(target, level).map(|(known, _)| known.gl) != Some(format) {
            return Err(INVALID_OPERATION);
        }
        let recorder = &mut self.recorder;
        match data {
            CompressedPixelUnpackData::Slice(data) => {
                let data = Data::Bytes(data);
                texture.compressed_tex_sub_image(recorder, target, level, offset, size, data)
            }
            CompressedPixelUnpackData::BufferRange(range) => {
                let shared = self
                    .bound
                    .get(&PIXEL_UNPACK_BUFFER)
                    .ok_or(INVALID_OPERATION)?;
                let buffer = shared.borrow();
                let data = Data::Buffer {
                    buffer: buffer.gpu.as_ref().ok_or(INVALID_OPERATION)?,
                    in_use: &buffer.in_use,
                    offset: range.start.into(),
                };
                texture.compressed_tex_sub_image(recorder, target, level, offset, size, data)
            }
        }
    }

    fn copy_tex_sub_image(
        &mut self,
        target: u32,
        level: i32,
        offset: [i32; 3],
        rect: [i32; 4],
    ) -> Outcome {
        let texture = self.texture(target)?;
        let ([level], offset) = (unsigned([level])?, unsigned(offset)?);
        let from = self.read_color().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
        self.texture_epoch += 1;
        texture.borrow_mut().copy_tex_sub_image(
            &mut self.recorder,
            target,
            level,
            offset,
            &from,
            rect,
        )
    }

    fn bind_range(&mut self, target: u32, index: u32, range: Option<Range>) -> Outcome {
        let index = index as usize;
        match target {
            UNIFORM_BUFFER => {
                *self.uniform_buffers.get_mut(index).ok_or(INVALID_VALUE)? = range.clone();
            }
            TRANSFORM_FEEDBACK_BUFFER => {
                let feedback = self.feedbacks.entry(self.feedback).or_default();
                *feedback.buffers.get_mut(index).ok_or(INVALID_VALUE)? = range.clone();
            }
            _ => return Err(INVALID_ENUM),
        }
        self.bind(target, range.map(|range| range.buffer));
        Ok(())
    }

    fn bind(&mut self, target: u32, buffer: Option<crate::buffer::SharedBuffer>) {
        if target == ELEMENT_ARRAY_BUFFER {
            self.vertex_array().indices = buffer;
        } else if let Some(buffer) = buffer {
            self.bound.insert(target, buffer);
        } else {
            self.bound.remove(&target);
        }
    }

    fn copy_buffer(&mut self, from: u32, to: u32, places: [i32; 3]) -> Outcome {
        let [start, target, size] = unsigned(places)?.map(u64::from);
        let (from, to) = (self.buffer(from)?, self.buffer(to)?);
        let same = Rc::ptr_eq(&from, &to);
        if start + size > from.borrow().size || target + size > to.borrow().size {
            return Err(INVALID_VALUE);
        }
        if size == 0 {
            return Ok(());
        }
        let aligned = [start, target, size].iter().all(|at| at.is_multiple_of(4));
        if same || !aligned {
            let bytes = {
                self.settle();
                let mut from = from.borrow_mut();
                let bytes = from.bytes(&mut self.recorder);
                bytes
                    .get(start as usize..(start + size) as usize)
                    .ok_or(OUT_OF_MEMORY)?
                    .to_vec()
            };
            return to.borrow_mut().set_part(&mut self.recorder, target, &bytes);
        }
        self.settle();
        let (from, mut to) = (from.borrow(), to.borrow_mut());
        let (Some(source), Some(goal)) = (&from.gpu, &to.gpu) else {
            return Err(INVALID_OPERATION);
        };
        self.recorder
            .main()
            .copy_buffer_to_buffer(source, start, goal, target, size);
        self.recorder.uses(&from.in_use);
        self.recorder.uses(&to.in_use);
        to.changed_there();
        Ok(())
    }

    fn read_pixels(
        &mut self,
        rect: [i32; 4],
        format: u32,
        ty: u32,
        pixels: PixelPackData,
    ) -> Outcome {
        let [_, _, width, height] = rect;
        unsigned([width, height])?;
        let from = self.read_color().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
        if width == 0 || height == 0 {
            return Ok(());
        }
        let size = [width as u32, height as u32, 1];
        let pixel = pixels::pixel_size(format, ty).ok_or(INVALID_ENUM)?;
        let layout = pixels::Layout::new(&self.pack, size, pixel).ok_or(INVALID_VALUE)?;
        match pixels {
            PixelPackData::BufferOffset(offset) => {
                let shared = self.buffer(PIXEL_PACK_BUFFER)?;
                let mut buffer = shared.borrow_mut();
                let offset = u64::from(offset);
                if offset + layout.end > buffer.size {
                    return Err(INVALID_OPERATION);
                }
                let gpu = buffer.gpu.clone().ok_or(INVALID_OPERATION)?;
                let row = u32::try_from(layout.row).map_err(|_| INVALID_VALUE)?;
                copies::read_pixels_to_buffer(
                    &mut self.recorder,
                    &from,
                    rect,
                    format,
                    ty,
                    &gpu,
                    &buffer.in_use,
                    offset + layout.start,
                    row,
                )?;
                buffer.changed_there();
                Ok(())
            }
            PixelPackData::Slice(None) => Ok(()),
            PixelPackData::Slice(Some(to)) => {
                if layout.end > to.len() as u64 {
                    return Err(INVALID_OPERATION);
                }
                let bytes = copies::read_pixels(&mut self.recorder, &from, rect, format, ty)
                    .ok_or(INVALID_OPERATION)?;
                let to = &mut to[layout.start as usize..];
                for (from, to) in bytes
                    .chunks_exact(width as usize * pixel)
                    .zip(to.chunks_mut(layout.row as usize))
                {
                    to[..from.len()].copy_from_slice(from);
                }
                Ok(())
            }
        }
    }

    fn blit(&mut self, from: [i32; 4], to: [i32; 4], mask: u32, filter: u32) -> Outcome {
        let targets = self.targets().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
        self.settle();
        let framebuffer = self.framebuffers.get(&self.read_framebuffer).cloned();
        let (color, depth_stencil) = match &framebuffer {
            None => {
                let buffer = &self.drawing_buffer;
                (
                    buffer.reads.then(|| buffer.color.clone()),
                    buffer.targets.depth_stencil.clone(),
                )
            }
            Some(framebuffer) => {
                let framebuffer = framebuffer.borrow();
                (
                    framebuffer.read_color(&mut self.recorder),
                    framebuffer.depth_stencil(&mut self.recorder),
                )
            }
        };
        let scissor = self.scissor(targets.size);
        let copier = self.recorder.copier.clone();
        let mut copy =
            |source: &texture::Attachment, target: &texture::Attachment, mask, linear| {
                if source.id == target.id {
                    return Err(INVALID_OPERATION);
                }
                let recorder = &mut self.recorder;
                copier.blit(recorder, source, target, from, to, scissor, linear, mask);
                Ok(())
            };
        if mask & COLOR_BUFFER_BIT != 0
            && let Some(color) = &color
        {
            for target in targets.colors.iter().flatten() {
                copy(color, target, COLOR_BUFFER_BIT, filter == LINEAR)?;
            }
        }
        let aspects = mask & (DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT);
        if aspects != 0
            && let (Some(source), Some(target)) = (&depth_stencil, &targets.depth_stencil)
        {
            copy(source, target, aspects, false)?;
        }
        Ok(())
    }

    fn attach(&mut self, target: u32, attachment: u32, source: Option<Source>) -> Outcome {
        self.settle();
        let framebuffer = self.framebuffer(target).ok_or(INVALID_OPERATION)?;
        framebuffer.borrow_mut().attach(attachment, source);
        Ok(())
    }

    fn renderbuffer_storage(&mut self, samples: i32, format: u32, size: [i32; 2]) -> Outcome {
        let ([samples], [width, height]) = (unsigned([samples])?, unsigned(size)?);
        let renderbuffer = self
            .renderbuffers
            .get(&self.renderbuffer)
            .cloned()
            .ok_or(INVALID_OPERATION)?;
        let attachment =
            texture::renderbuffer_storage(self.commands(), samples, format, width, height)?;
        let mut renderbuffer = renderbuffer.borrow_mut();
        renderbuffer.samples = attachment.as_ref().map_or(0, |a| a.samples as i32);
        if renderbuffer.samples == 1 {
            renderbuffer.samples = 0;
        }
        renderbuffer.attachment = attachment;
        renderbuffer.format = format;
        renderbuffer.size = size;
        renderbuffer.version += 1;
        Ok(())
    }

    fn uniform(
        &mut self,
        location: Option<&NativeUniformLocation>,
        shape: (u32, u32),
        words: &[u32],
        float: bool,
    ) {
        let Some(location) = location else { return };
        let Some(linked) = self.linked.clone() else {
            return self.check(Err(INVALID_OPERATION));
        };
        if linked.is_sampler(location.0) {
            self.texture_epoch += 1;
        }
        self.check(linked.set(location.0, shape.0, shape.1, words, float));
    }

    fn pointer(&mut self, index: u32, layout: Layout) -> Outcome {
        let buffer = self.bound.get(&ARRAY_BUFFER).cloned();
        let attribute = self
            .vertex_array()
            .attributes
            .get_mut(index as usize)
            .ok_or(INVALID_VALUE)?;
        attribute.buffer = buffer;
        attribute.layout = layout;
        Ok(())
    }

    fn stencil(&mut self, face: u32, change: impl Fn(&mut StencilFace)) {
        let [front, back] = &mut self.raster.stencil;
        if face != BACK {
            change(front);
        }
        if face != FRONT {
            change(back);
        }
    }

    fn begin_query(&mut self, target: u32, name: u32) -> Outcome {
        if !self.queries.contains_key(&name) {
            return Err(INVALID_OPERATION);
        }
        let mut query = Query {
            result: Arc::new(QueryResult::default()),
            ..Default::default()
        };
        if target != TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN {
            // Draws from here on belong to a new pass, which knows of the query.
            self.settle();
            self.recorder.end_pass();
            query.start(&self.gpu);
        }
        self.queries.insert(name, query);
        self.active_queries.insert(query_target(target), name);
        Ok(())
    }

    fn end_query(&mut self, target: u32) -> Outcome {
        let name = self
            .active_queries
            .remove(&query_target(target))
            .ok_or(INVALID_OPERATION)?;
        if target != TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN {
            self.settle();
            self.recorder.end_pass();
        }
        let query = self.queries.get_mut(&name).ok_or(INVALID_OPERATION)?;
        if let Some(waiting) = query.end(&mut self.recorder) {
            self.waiting_queries.push(waiting);
        }
        Ok(())
    }
}

/// Both kinds of occlusion queries say only whether there was anything.
pub fn query_target(target: u32) -> u32 {
    match target {
        ANY_SAMPLES_PASSED_CONSERVATIVE => ANY_SAMPLES_PASSED,
        target => target,
    }
}

/// Uniforms by the number of components.
macro_rules! uniforms {
    ($($one:ident $many:ident $ty:ty, $count:literal, $float:literal, ($($value:ident),+);)+) => {
        $(
            pub fn $one(&self, location: Option<&NativeUniformLocation>, $($value: $ty),+) {
                self.state().uniform(
                    location, ($count, 1), bytemuck::cast_slice(&[$($value),+]), $float,
                );
            }

            pub fn $many(&self, location: Option<&NativeUniformLocation>, values: &[$ty]) {
                self.state().uniform(location, ($count, 1), bytemuck::cast_slice(values), $float);
            }
        )+
    };
}

/// Matrices, by rows and columns.
macro_rules! matrices {
    ($($name:ident $rows:literal $columns:literal;)+) => {
        $(
            pub fn $name(
                &self,
                location: Option<&NativeUniformLocation>,
                transpose: bool,
                values: &[f32],
            ) {
                let turned: Vec<f32>;
                let mut words = values;
                if transpose {
                    turned = values
                        .chunks_exact($rows * $columns)
                        .flat_map(|matrix| {
                            (0..$columns).flat_map(move |column| {
                                (0..$rows).map(move |row| matrix[row * $columns + column])
                            })
                        })
                        .collect();
                    words = &turned;
                }
                let words = bytemuck::cast_slice(words);
                self.state().uniform(location, ($rows, $columns), words, true);
            }
        )+
    };
}

/// Functions that make objects.
macro_rules! create {
    ($($create:ident $delete:ident $handle:ident;)+) => {
        $(
            pub fn $create(&self) -> Result<$handle, String> {
                let mut state = self.state();
                let name = state.name();
                state.$create(name);
                Ok($handle(NonZeroU32::new(name).ok_or("There are too many objects")?))
            }

            pub fn $delete(&self, handle: $handle) {
                self.state().$delete(handle.0.get());
            }
        )+
    };
}

/// What creating and deleting means for each kind of object.
impl State {
    fn create_buffer(&mut self, name: u32) {
        self.buffers.insert(name, Rc::default());
    }

    fn delete_buffer(&mut self, name: u32) {
        let Some(buffer) = self.buffers.remove(&name) else {
            return;
        };
        self.purge = true;
        let is_it = |other: &Rc<_>| Rc::ptr_eq(&buffer, other);
        self.bound.retain(|_, bound| !is_it(bound));
        let feedback = self.feedbacks.get_mut(&self.feedback);
        let ranges = feedback.into_iter().flat_map(|f| &mut f.buffers);
        for range in self.uniform_buffers.iter_mut().chain(ranges) {
            if range.as_ref().is_some_and(|range| is_it(&range.buffer)) {
                *range = None;
            }
        }
        let array = self.vertex_arrays.entry(self.vertex_array).or_default();
        if array.indices.as_ref().is_some_and(is_it) {
            array.indices = None;
        }
        for attribute in &mut array.attributes {
            if attribute.buffer.as_ref().is_some_and(is_it) {
                attribute.buffer = None;
            }
        }
    }

    // A texture is made when the page first binds it, since only then its kind is known.
    fn create_texture(&mut self, _: u32) {}

    fn delete_texture(&mut self, name: u32) {
        self.settle();
        self.detach(name, true);
        self.textures.remove(&name);
        for unit in &mut self.units {
            for slot in [&mut unit.d2, &mut unit.cube, &mut unit.d3, &mut unit.array] {
                if slot.as_ref().is_some_and(|(id, _)| *id == name) {
                    *slot = None;
                }
            }
        }
        self.texture_epoch += 1;
        self.purge = true;
    }

    fn create_renderbuffer(&mut self, name: u32) {
        self.renderbuffers.insert(name, Rc::default());
    }

    fn delete_renderbuffer(&mut self, name: u32) {
        self.settle();
        self.detach(name, false);
        self.renderbuffers.remove(&name);
        if self.renderbuffer == name {
            self.renderbuffer = 0;
        }
    }

    fn create_framebuffer(&mut self, name: u32) {
        self.framebuffers.insert(name, Rc::default());
    }

    fn delete_framebuffer(&mut self, name: u32) {
        self.settle();
        self.framebuffers.remove(&name);
        for bound in [&mut self.draw_framebuffer, &mut self.read_framebuffer] {
            if *bound == name {
                *bound = 0;
            }
        }
    }

    fn create_vertex_array(&mut self, name: u32) {
        self.vertex_arrays.insert(name, VertexArray::default());
    }

    fn delete_vertex_array(&mut self, name: u32) {
        self.vertex_arrays.remove(&name);
        if self.vertex_array == name {
            self.vertex_array = 0;
        }
    }

    fn create_program(&mut self, name: u32) {
        self.programs.insert(name, ProgramObject::default());
    }

    fn delete_program(&mut self, name: u32) {
        if let Some(linked) = self
            .programs
            .remove(&name)
            .and_then(|program| program.linked)
        {
            self.pipelines.forget_program(linked.serial);
        }
    }

    fn create_sampler(&mut self, name: u32) {
        self.samplers.insert(name, Rc::default());
    }

    fn delete_sampler(&mut self, name: u32) {
        let Some(sampler) = self.samplers.remove(&name) else {
            return;
        };
        for unit in &mut self.units {
            if unit
                .sampler
                .as_ref()
                .is_some_and(|s| Rc::ptr_eq(s, &sampler))
            {
                unit.sampler = None;
            }
        }
        self.texture_epoch += 1;
    }

    fn create_query(&mut self, name: u32) {
        self.queries.insert(name, Query::default());
    }

    fn delete_query(&mut self, name: u32) {
        let active = self
            .active_queries
            .iter()
            .find(|(_, query)| **query == name);
        if let Some(target) = active.map(|(target, _)| *target) {
            let result = self.end_query(target);
            self.check(result);
        }
        self.queries.remove(&name);
    }

    fn create_transform_feedback(&mut self, name: u32) {
        self.feedbacks.insert(name, Feedback::default());
    }

    fn delete_transform_feedback(&mut self, name: u32) {
        self.feedbacks.remove(&name);
        if self.feedback == name {
            self.feedback = 0;
        }
    }
}

impl Context {
    pub fn new(gpu: &Rc<Gpu>, options: ContextOptions) -> Result<Self, String> {
        Ok(Self {
            state: RefCell::new(State::new(gpu, options)?),
        })
    }

    pub(crate) fn state(&self) -> RefMut<'_, State> {
        self.state.borrow_mut()
    }

    /// Does something that may fail, and keeps the error for the page.
    fn run(&self, command: impl FnOnce(&mut State) -> Outcome) {
        let mut state = self.state();
        let result = command(&mut state);
        state.check(result);
    }

    pub fn resize(&self, size: [u32; 2]) {
        self.state().resize(size);
    }

    pub fn drawing_buffer_size(&self) -> [i32; 2] {
        self.state().options.size.map(|side| side as i32)
    }

    /// Ends the frame. What has been drawn can be seen once somebody has waited for it, which
    /// another thread can do.
    pub fn present(&self) -> Option<Finishing> {
        self.state().present()
    }

    /// The page is quiet: gives back what is only kept to be faster.
    pub fn rest(&self) {
        self.state().rest();
    }

    /// Where the painter finds the pictures.
    pub fn front(&self) -> Front {
        self.state().chain.front()
    }

    create! {
        create_buffer delete_buffer NativeBuffer;
        create_texture delete_texture NativeTexture;
        create_renderbuffer delete_renderbuffer NativeRenderbuffer;
        create_framebuffer delete_framebuffer NativeFramebuffer;
        create_vertex_array delete_vertex_array NativeVertexArray;
        create_program delete_program NativeProgram;
        create_sampler delete_sampler NativeSampler;
        create_query delete_query NativeQuery;
        create_transform_feedback delete_transform_feedback NativeTransformFeedback;
    }

    // Shaders and programs.

    pub fn create_shader(&self, ty: u32) -> Result<NativeShader, String> {
        let mut state = self.state();
        let name = state.name();
        let shader = ShaderObject {
            ty,
            source: String::new(),
            parsed: None,
            log: String::new(),
        };
        state.shaders.insert(name, Rc::new(RefCell::new(shader)));
        Ok(NativeShader(
            NonZeroU32::new(name).ok_or("There are too many objects")?,
        ))
    }

    pub fn delete_shader(&self, shader: NativeShader) {
        self.state().shaders.remove(&shader.0.get());
    }

    pub fn shader_source(&self, shader: NativeShader, source: &str) {
        if let Some(shader) = self.state().shaders.get(&shader.0.get()) {
            shader.borrow_mut().source = source.into();
        }
    }

    pub fn compile_shader(&self, shader: NativeShader) {
        if let Some(shader) = self.state().shaders.get(&shader.0.get()) {
            shader.borrow_mut().compile();
        }
    }

    pub fn attach_shader(&self, program: NativeProgram, shader: NativeShader) {
        self.run(|state| {
            let name = shader.0.get();
            let shader = state.shaders.get(&name).ok_or(INVALID_VALUE)?.clone();
            let program = state
                .programs
                .get_mut(&program.0.get())
                .ok_or(INVALID_VALUE)?;
            program.shaders.push((name, shader));
            Ok(())
        });
    }

    pub fn detach_shader(&self, program: NativeProgram, shader: NativeShader) {
        if let Some(program) = self.state().programs.get_mut(&program.0.get()) {
            program.shaders.retain(|(name, _)| *name != shader.0.get());
        }
    }

    pub fn bind_attrib_location(&self, program: NativeProgram, index: u32, name: &str) {
        if let Some(program) = self.state().programs.get_mut(&program.0.get()) {
            program
                .attribute_locations
                .retain(|(known, _)| known != name);
            program.attribute_locations.push((name.into(), index));
        }
    }

    pub fn transform_feedback_varyings(
        &self,
        program: NativeProgram,
        varyings: &[&str],
        buffer_mode: u32,
    ) {
        if let Some(program) = self.state().programs.get_mut(&program.0.get()) {
            program.feedback_varyings = varyings.iter().map(|name| (*name).into()).collect();
            program.feedback_mode = buffer_mode;
        }
    }

    pub fn link_program(&self, program: NativeProgram) {
        self.run(|state| {
            let serial = state.serial();
            let name = program.0.get();
            let program = state.programs.get_mut(&name).ok_or(INVALID_VALUE)?;
            let old = program.linked.take();
            program.link(&state.gpu, serial);
            let linked = program.linked.clone();
            if let Some(old) = old {
                state.pipelines.forget_program(old.serial);
            }
            if let Some(linked) = &linked {
                state.pipelines.expect(&state.gpu, linked);
            }
            // The old one stays in use if the new one is broken.
            if state.program == name && linked.is_some() {
                state.linked = linked;
            }
            Ok(())
        });
    }

    pub fn use_program(&self, program: Option<NativeProgram>) {
        self.run(|state| {
            let Some(program) = program else {
                state.program = 0;
                state.linked = None;
                return Ok(());
            };
            let name = program.0.get();
            let known = state.programs.get(&name).ok_or(INVALID_VALUE)?;
            let linked = known.linked.clone().ok_or(INVALID_OPERATION)?;
            state.program = name;
            state.linked = Some(linked);
            Ok(())
        });
    }

    pub fn validate_program(&self, _: NativeProgram) {}

    pub(crate) fn linked(&self, program: NativeProgram) -> Option<Rc<Linked>> {
        self.state().programs.get(&program.0.get())?.linked.clone()
    }

    pub fn uniform_block_binding(&self, program: NativeProgram, index: u32, binding: u32) {
        self.run(|state| {
            let known = state.programs.get(&program.0.get()).ok_or(INVALID_VALUE)?;
            let linked = known.linked.as_ref().ok_or(INVALID_OPERATION)?;
            if binding as usize >= MAX_UNIFORM_BINDINGS {
                return Err(INVALID_VALUE);
            }
            let mut bindings = linked.block_bindings.borrow_mut();
            *bindings.get_mut(index as usize).ok_or(INVALID_VALUE)? = binding;
            Ok(())
        });
    }

    uniforms! {
        uniform_1_f32 uniform_1_f32_slice f32, 1, true, (x);
        uniform_2_f32 uniform_2_f32_slice f32, 2, true, (x, y);
        uniform_3_f32 uniform_3_f32_slice f32, 3, true, (x, y, z);
        uniform_4_f32 uniform_4_f32_slice f32, 4, true, (x, y, z, w);
        uniform_1_i32 uniform_1_i32_slice i32, 1, false, (x);
        uniform_2_i32 uniform_2_i32_slice i32, 2, false, (x, y);
        uniform_3_i32 uniform_3_i32_slice i32, 3, false, (x, y, z);
        uniform_4_i32 uniform_4_i32_slice i32, 4, false, (x, y, z, w);
        uniform_1_u32 uniform_1_u32_slice u32, 1, false, (x);
        uniform_2_u32 uniform_2_u32_slice u32, 2, false, (x, y);
        uniform_3_u32 uniform_3_u32_slice u32, 3, false, (x, y, z);
        uniform_4_u32 uniform_4_u32_slice u32, 4, false, (x, y, z, w);
    }

    // OpenGL names the columns first.
    matrices! {
        uniform_matrix_2_f32_slice 2 2;
        uniform_matrix_3_f32_slice 3 3;
        uniform_matrix_4_f32_slice 4 4;
        uniform_matrix_2x3_f32_slice 3 2;
        uniform_matrix_2x4_f32_slice 4 2;
        uniform_matrix_3x2_f32_slice 2 3;
        uniform_matrix_3x4_f32_slice 4 3;
        uniform_matrix_4x2_f32_slice 2 4;
        uniform_matrix_4x3_f32_slice 3 4;
    }

    // Buffers.

    pub fn bind_buffer(&self, target: u32, buffer: Option<NativeBuffer>) {
        let mut state = self.state();
        let buffer = buffer.and_then(|name| state.buffers.get(&name.0.get()).cloned());
        state.bind(target, buffer);
    }

    pub fn bind_buffer_base(&self, target: u32, index: u32, buffer: Option<NativeBuffer>) {
        self.run(|state| {
            let buffer = buffer.and_then(|name| state.buffers.get(&name.0.get()).cloned());
            let range = buffer.map(|buffer| Range {
                buffer,
                offset: 0,
                size: None,
            });
            state.bind_range(target, index, range)
        });
    }

    pub fn bind_buffer_range(
        &self,
        target: u32,
        index: u32,
        buffer: Option<NativeBuffer>,
        offset: i32,
        size: i32,
    ) {
        self.run(|state| {
            let [offset, size] = unsigned([offset, size])?.map(u64::from);
            let alignment = match target {
                UNIFORM_BUFFER => state.gpu.limits.min_uniform_buffer_offset_alignment.into(),
                _ => 4,
            };
            if !offset.is_multiple_of(alignment) {
                return Err(INVALID_VALUE);
            }
            let buffer = buffer.and_then(|name| state.buffers.get(&name.0.get()).cloned());
            let range = buffer.map(|buffer| Range {
                buffer,
                offset,
                size: Some(size),
            });
            state.bind_range(target, index, range)
        });
    }

    pub fn buffer_data_u8_slice(&self, target: u32, data: &[u8], usage: u32) {
        self.run(|state| {
            let buffer = state.buffer(target)?;
            if state.recorder.staged() > crate::state::MAX_STAGED {
                state.settle();
                state.submit();
            }
            let next_id = &mut state.next_serial;
            buffer
                .borrow_mut()
                .set(&mut state.recorder, data, usage, next_id)
        });
    }

    pub fn buffer_sub_data_u8_slice(&self, target: u32, offset: i32, data: &[u8]) {
        self.run(|state| {
            let [offset] = unsigned([offset])?;
            let buffer = state.buffer(target)?;
            if state.recorder.staged() > crate::state::MAX_STAGED {
                state.settle();
                state.submit();
            }
            buffer
                .borrow_mut()
                .set_part(&mut state.recorder, offset.into(), data)
        });
    }

    pub fn copy_buffer_sub_data(
        &self,
        source: u32,
        target: u32,
        source_offset: i32,
        target_offset: i32,
        size: i32,
    ) {
        self.run(|state| state.copy_buffer(source, target, [source_offset, target_offset, size]));
    }

    pub fn get_buffer_sub_data(&self, target: u32, offset: i32, to: &mut [u8]) {
        self.run(|state| {
            let [offset] = unsigned([offset])?;
            let buffer = state.buffer(target)?;
            state.settle();
            let mut buffer = buffer.borrow_mut();
            let bytes = buffer.bytes(&mut state.recorder);
            let start = offset as usize;
            let part = bytes.get(start..start + to.len()).ok_or(INVALID_VALUE)?;
            to.copy_from_slice(part);
            Ok(())
        });
    }

    // Vertex arrays.

    pub fn bind_vertex_array(&self, array: Option<NativeVertexArray>) {
        self.state().vertex_array = array.map_or(0, |array| array.0.get());
    }

    fn attribute(&self, index: u32, change: impl FnOnce(&mut crate::vertices::Attribute)) {
        self.run(|state| {
            let attributes = &mut state.vertex_array().attributes;
            change(attributes.get_mut(index as usize).ok_or(INVALID_VALUE)?);
            Ok(())
        });
    }

    pub fn enable_vertex_attrib_array(&self, index: u32) {
        self.attribute(index, |attribute| attribute.enabled = true);
    }

    pub fn disable_vertex_attrib_array(&self, index: u32) {
        self.attribute(index, |attribute| attribute.enabled = false);
    }

    pub fn vertex_attrib_divisor(&self, index: u32, divisor: u32) {
        self.attribute(index, |attribute| attribute.divisor = divisor);
    }

    pub fn vertex_attrib_pointer_f32(
        &self,
        index: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: i32,
    ) {
        self.run(|state| {
            let [stride, offset] = unsigned([stride, offset])?;
            let layout = Layout {
                size,
                ty,
                normalized,
                integer: false,
                stride,
                offset,
            };
            state.pointer(index, layout)
        });
    }

    pub fn vertex_attrib_pointer_i32(
        &self,
        index: u32,
        size: i32,
        ty: u32,
        stride: i32,
        offset: i32,
    ) {
        self.run(|state| {
            let [stride, offset] = unsigned([stride, offset])?;
            let layout = Layout {
                size,
                ty,
                normalized: false,
                integer: true,
                stride,
                offset,
            };
            state.pointer(index, layout)
        });
    }

    fn constant(&self, index: u32, words: [u32; 4], kind: InputKind) {
        if (index as usize) < MAX_ATTRIBUTES {
            self.state().constants[index as usize] = Constant { words, kind };
        }
    }

    pub fn vertex_attrib_4_f32(&self, index: u32, x: f32, y: f32, z: f32, w: f32) {
        self.constant(index, [x, y, z, w].map(f32::to_bits), InputKind::Float);
    }

    pub fn vertex_attrib_4_i32(&self, index: u32, x: i32, y: i32, z: i32, w: i32) {
        self.constant(
            index,
            [x, y, z, w].map(|value| value as u32),
            InputKind::Int,
        );
    }

    pub fn vertex_attrib_4_u32(&self, index: u32, x: u32, y: u32, z: u32, w: u32) {
        self.constant(index, [x, y, z, w], InputKind::Uint);
    }

    // Drawing.

    pub fn draw_arrays(&self, mode: u32, first: i32, count: i32) {
        self.run(|state| state.draw(mode, first, count, 1, None));
    }

    pub fn draw_arrays_instanced(&self, mode: u32, first: i32, count: i32, instances: i32) {
        self.run(|state| state.draw(mode, first, count, instances, None));
    }

    pub fn draw_elements(&self, mode: u32, count: i32, ty: u32, offset: i32) {
        self.draw_elements_instanced(mode, count, ty, offset, 1);
    }

    pub fn draw_elements_instanced(
        &self,
        mode: u32,
        count: i32,
        ty: u32,
        offset: i32,
        instances: i32,
    ) {
        self.run(|state| {
            let [offset] = unsigned([offset])?;
            state.draw(mode, 0, count, instances, Some(Indices { ty, offset }))
        });
    }

    pub fn clear(&self, mask: u32) {
        self.run(|state| {
            let raster = &state.raster;
            let color = (mask & COLOR_BUFFER_BIT != 0)
                .then_some((ClearColor::Float(raster.clear_color), u32::MAX));
            let depth = (mask & DEPTH_BUFFER_BIT != 0).then_some(raster.clear_depth);
            let stencil = (mask & STENCIL_BUFFER_BIT != 0).then_some(raster.clear_stencil);
            state.clear(color, depth, stencil)
        });
    }

    fn clear_buffer(&self, target: u32, number: u32, color: Option<ClearColor>, value: ClearOne) {
        self.run(|state| {
            let depth_stencil = match (target, value) {
                (COLOR, _) => {
                    if number >= 32 {
                        return Err(INVALID_VALUE);
                    }
                    let color = color.ok_or(INVALID_VALUE)?;
                    return state.clear(Some((color, 1 << number)), None, None);
                }
                (DEPTH, ClearOne::Depth(depth)) => (Some(depth), None),
                (STENCIL, ClearOne::Stencil(stencil)) => (None, Some(stencil)),
                (DEPTH_STENCIL, ClearOne::Both(depth, stencil)) => (Some(depth), Some(stencil)),
                _ => return Err(INVALID_ENUM),
            };
            let (depth, stencil) = depth_stencil;
            state.clear(None, depth.map(|depth: f32| depth.clamp(0., 1.)), stencil)
        });
    }

    pub fn clear_buffer_f32_slice(&self, target: u32, number: u32, values: &[f32]) {
        let color = values.try_into().ok().map(ClearColor::Float);
        let depth = values.first().copied().unwrap_or_default();
        self.clear_buffer(target, number, color, ClearOne::Depth(depth));
    }

    pub fn clear_buffer_i32_slice(&self, target: u32, number: u32, values: &[i32]) {
        let color = values.try_into().ok().map(ClearColor::Int);
        let stencil = values.first().copied().unwrap_or_default();
        self.clear_buffer(target, number, color, ClearOne::Stencil(stencil));
    }

    pub fn clear_buffer_u32_slice(&self, target: u32, number: u32, values: &[u32]) {
        let color = values.try_into().ok().map(ClearColor::Uint);
        self.clear_buffer(target, number, color, ClearOne::Nothing);
    }

    pub fn clear_buffer_depth_stencil(&self, target: u32, number: u32, depth: f32, stencil: i32) {
        self.clear_buffer(target, number, None, ClearOne::Both(depth, stencil));
    }

    pub fn flush(&self) {
        let mut state = self.state();
        state.settle();
        state.submit();
    }

    pub fn finish(&self) {
        let mut state = self.state();
        state.settle();
        state.submit();
        state.recorder.finish();
    }

    // State.

    fn capability(&self, name: u32, on: bool) {
        self.run(|state| {
            let raster = &mut state.raster;
            *match name {
                BLEND => &mut raster.blend,
                CULL_FACE => &mut raster.cull,
                DEPTH_TEST => &mut raster.depth_test,
                DITHER => &mut raster.dither,
                POLYGON_OFFSET_FILL => &mut raster.offset_fill,
                SAMPLE_ALPHA_TO_COVERAGE => &mut raster.alpha_to_coverage,
                SAMPLE_COVERAGE => &mut raster.sample_coverage,
                SCISSOR_TEST => &mut raster.scissor_test,
                STENCIL_TEST => &mut raster.stencil_test,
                RASTERIZER_DISCARD => &mut raster.discard,
                // It is always on, as WebGL wants it.
                PRIMITIVE_RESTART_FIXED_INDEX => return Ok(()),
                _ => return Err(INVALID_ENUM),
            } = on;
            Ok(())
        });
    }

    pub fn enable(&self, name: u32) {
        self.capability(name, true);
    }

    pub fn disable(&self, name: u32) {
        self.capability(name, false);
    }

    pub fn blend_color(&self, red: f32, green: f32, blue: f32, alpha: f32) {
        self.state().raster.blend_color = [red, green, blue, alpha];
    }

    pub fn blend_equation(&self, mode: u32) {
        self.blend_equation_separate(mode, mode);
    }

    pub fn blend_equation_separate(&self, color: u32, alpha: u32) {
        self.state().raster.blend_equation = [color, alpha];
    }

    pub fn blend_func(&self, source: u32, target: u32) {
        self.blend_func_separate(source, target, source, target);
    }

    pub fn blend_func_separate(
        &self,
        source: u32,
        target: u32,
        source_alpha: u32,
        target_alpha: u32,
    ) {
        self.state().raster.blend_function = [source, target, source_alpha, target_alpha];
    }

    pub fn color_mask(&self, red: bool, green: bool, blue: bool, alpha: bool) {
        self.state().raster.color_mask = [red, green, blue, alpha];
    }

    pub fn clear_color(&self, red: f32, green: f32, blue: f32, alpha: f32) {
        self.state().raster.clear_color = [red, green, blue, alpha];
    }

    pub fn clear_depth(&self, depth: f64) {
        self.state().raster.clear_depth = depth.clamp(0., 1.) as f32;
    }

    pub fn clear_stencil(&self, stencil: i32) {
        self.state().raster.clear_stencil = stencil;
    }

    pub fn cull_face(&self, face: u32) {
        self.state().raster.cull_face = face;
    }

    pub fn front_face(&self, turn: u32) {
        self.state().raster.front_face = turn;
    }

    pub fn depth_func(&self, function: u32) {
        self.state().raster.depth_function = function;
    }

    pub fn depth_mask(&self, write: bool) {
        self.state().raster.depth_mask = write;
    }

    pub fn depth_range(&self, near: f64, far: f64) {
        self.state().raster.depth_range = [near, far].map(|value| value.clamp(0., 1.) as f32);
    }

    pub fn hint(&self, target: u32, mode: u32) {
        self.state().hints.insert(target, mode);
    }

    pub fn line_width(&self, width: f32) {
        self.state().raster.line_width = width;
    }

    pub fn polygon_offset(&self, factor: f32, units: f32) {
        self.state().raster.offset = [factor, units];
    }

    pub fn sample_coverage(&self, value: f32, invert: bool) {
        self.state().raster.sample_coverage_value = (value.clamp(0., 1.), invert);
    }

    pub fn scissor(&self, x: i32, y: i32, width: i32, height: i32) {
        self.state().raster.scissor = [x, y, width, height];
    }

    pub fn viewport(&self, x: i32, y: i32, width: i32, height: i32) {
        self.state().raster.viewport = [x, y, width, height];
    }

    pub fn stencil_func(&self, function: u32, reference: i32, mask: u32) {
        self.stencil_func_separate(FRONT_AND_BACK, function, reference, mask);
    }

    pub fn stencil_func_separate(&self, face: u32, function: u32, reference: i32, mask: u32) {
        self.state().stencil(face, |stencil| {
            stencil.function = function;
            stencil.reference = reference;
            stencil.read_mask = mask;
        });
    }

    pub fn stencil_mask(&self, mask: u32) {
        self.stencil_mask_separate(FRONT_AND_BACK, mask);
    }

    pub fn stencil_mask_separate(&self, face: u32, mask: u32) {
        self.state()
            .stencil(face, |stencil| stencil.write_mask = mask);
    }

    pub fn stencil_op(&self, fail: u32, depth_fail: u32, pass: u32) {
        self.stencil_op_separate(FRONT_AND_BACK, fail, depth_fail, pass);
    }

    pub fn stencil_op_separate(&self, face: u32, fail: u32, depth_fail: u32, pass: u32) {
        self.state().stencil(face, |stencil| {
            stencil.fail = fail;
            stencil.depth_fail = depth_fail;
            stencil.pass = pass;
        });
    }

    pub fn pixel_store_i32(&self, name: u32, value: i32) {
        self.run(|state| {
            let [value] = unsigned([value])?;
            let (pack, unpack) = (&mut state.pack, &mut state.unpack);
            *match name {
                PACK_ALIGNMENT => &mut pack.alignment,
                PACK_ROW_LENGTH => &mut pack.row_length,
                PACK_SKIP_PIXELS => &mut pack.skip_pixels,
                PACK_SKIP_ROWS => &mut pack.skip_rows,
                UNPACK_ALIGNMENT => &mut unpack.alignment,
                UNPACK_ROW_LENGTH => &mut unpack.row_length,
                UNPACK_IMAGE_HEIGHT => &mut unpack.image_height,
                UNPACK_SKIP_PIXELS => &mut unpack.skip_pixels,
                UNPACK_SKIP_ROWS => &mut unpack.skip_rows,
                UNPACK_SKIP_IMAGES => &mut unpack.skip_images,
                _ => return Err(INVALID_ENUM),
            } = value;
            Ok(())
        });
    }

    // Textures.

    pub fn active_texture(&self, unit: u32) {
        self.run(|state| {
            let unit = unit.wrapping_sub(TEXTURE0) as usize;
            if unit >= state.units.len() {
                return Err(INVALID_ENUM);
            }
            state.active_unit = unit;
            Ok(())
        });
    }

    pub fn bind_texture(&self, target: u32, texture: Option<NativeTexture>) {
        self.run(|state| {
            let bound = texture.map(|name| {
                let name = name.0.get();
                let texture = state.textures.get(&name).cloned().unwrap_or_else(|| {
                    let texture = Rc::new(RefCell::new(state.new_texture(target)));
                    state.textures.insert(name, texture.clone());
                    texture
                });
                (name, texture)
            });
            if let Some((_, texture)) = &bound
                && texture.borrow().target != target
            {
                return Err(INVALID_OPERATION);
            }
            state.texture_epoch += 1;
            let unit = state.active_unit;
            *state.units[unit].slot(target).ok_or(INVALID_ENUM)? = bound;
            Ok(())
        });
    }

    pub fn tex_image_2d(
        &self,
        target: u32,
        level: i32,
        internal_format: i32,
        width: i32,
        height: i32,
        _border: i32,
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) {
        let size = [width, height, 1];
        self.run(|state| state.tex_image(target, level, internal_format, size, format, ty, pixels));
    }

    pub fn tex_image_3d(
        &self,
        target: u32,
        level: i32,
        internal_format: i32,
        width: i32,
        height: i32,
        depth: i32,
        _border: i32,
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) {
        let size = [width, height, depth];
        self.run(|state| state.tex_image(target, level, internal_format, size, format, ty, pixels));
    }

    pub fn tex_sub_image_2d(
        &self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) {
        let (offset, size) = ([x, y, 0], [width, height, 1]);
        self.run(|state| state.tex_sub_image(target, level, offset, size, format, ty, pixels));
    }

    pub fn tex_sub_image_3d(
        &self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        pixels: PixelUnpackData,
    ) {
        let (offset, size) = ([x, y, z], [width, height, depth]);
        self.run(|state| state.tex_sub_image(target, level, offset, size, format, ty, pixels));
    }

    pub fn tex_storage_2d(&self, target: u32, levels: i32, format: u32, width: i32, height: i32) {
        self.run(|state| state.tex_storage(target, levels, format, [width, height, 1]));
    }

    pub fn tex_storage_3d(
        &self,
        target: u32,
        levels: i32,
        format: u32,
        width: i32,
        height: i32,
        depth: i32,
    ) {
        self.run(|state| state.tex_storage(target, levels, format, [width, height, depth]));
    }

    pub fn compressed_tex_image_2d(
        &self,
        target: u32,
        level: i32,
        format: i32,
        width: i32,
        height: i32,
        _border: i32,
        _image_size: i32,
        data: &[u8],
    ) {
        let size = [width, height, 1];
        self.run(|state| state.compressed_tex_image(target, level, format, size, data));
    }

    pub fn compressed_tex_image_3d(
        &self,
        target: u32,
        level: i32,
        format: i32,
        width: i32,
        height: i32,
        depth: i32,
        _border: i32,
        _image_size: i32,
        data: &[u8],
    ) {
        let size = [width, height, depth];
        self.run(|state| state.compressed_tex_image(target, level, format, size, data));
    }

    pub fn compressed_tex_sub_image_2d(
        &self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        data: CompressedPixelUnpackData,
    ) {
        let (offset, size) = ([x, y, 0], [width, height, 1]);
        self.run(|state| state.compressed_tex_sub_image(target, level, offset, size, format, data));
    }

    pub fn compressed_tex_sub_image_3d(
        &self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        data: CompressedPixelUnpackData,
    ) {
        let (offset, size) = ([x, y, z], [width, height, depth]);
        self.run(|state| state.compressed_tex_sub_image(target, level, offset, size, format, data));
    }

    pub fn copy_tex_image_2d(
        &self,
        target: u32,
        level: i32,
        format: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        _border: i32,
    ) {
        self.run(|state| {
            let texture = state.texture(target)?;
            let [level] = unsigned([level])?;
            let from = state.read_color().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
            state.texture_epoch += 1;
            texture.borrow_mut().copy_tex_image(
                &mut state.recorder,
                target,
                level,
                format,
                &from,
                [x, y, width, height],
            )
        });
    }

    pub fn copy_tex_sub_image_2d(
        &self,
        target: u32,
        level: i32,
        to_x: i32,
        to_y: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        let rect = [x, y, width, height];
        self.run(|state| state.copy_tex_sub_image(target, level, [to_x, to_y, 0], rect));
    }

    pub fn copy_tex_sub_image_3d(
        &self,
        target: u32,
        level: i32,
        to_x: i32,
        to_y: i32,
        to_z: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        let rect = [x, y, width, height];
        self.run(|state| state.copy_tex_sub_image(target, level, [to_x, to_y, to_z], rect));
    }

    pub fn generate_mipmap(&self, target: u32) {
        self.run(|state| {
            let texture = state.texture(target)?;
            state.texture_epoch += 1;
            texture.borrow_mut().generate_mipmap(state.commands())
        });
    }

    pub fn tex_parameter_i32(&self, target: u32, name: u32, value: i32) {
        self.run(|state| {
            let texture = state.texture(target)?;
            state.texture_epoch += 1;
            texture.borrow_mut().set_parameter_i32(name, value)
        });
    }

    pub fn tex_parameter_f32(&self, target: u32, name: u32, value: f32) {
        self.run(|state| {
            let texture = state.texture(target)?;
            state.texture_epoch += 1;
            texture.borrow_mut().set_parameter_f32(name, value)
        });
    }

    pub fn bind_sampler(&self, unit: u32, sampler: Option<NativeSampler>) {
        self.run(|state| {
            let sampler = sampler.and_then(|name| state.samplers.get(&name.0.get()).cloned());
            state.texture_epoch += 1;
            let unit = state.units.get_mut(unit as usize).ok_or(INVALID_VALUE)?;
            unit.sampler = sampler;
            Ok(())
        });
    }

    fn change_sampler(
        &self,
        sampler: NativeSampler,
        change: impl FnOnce(&mut SamplerState) -> Outcome,
    ) {
        self.run(|state| {
            state.texture_epoch += 1;
            let sampler = state
                .samplers
                .get(&sampler.0.get())
                .ok_or(INVALID_OPERATION)?;
            change(&mut sampler.borrow_mut())
        });
    }

    pub fn sampler_parameter_i32(&self, sampler: NativeSampler, name: u32, value: i32) {
        self.change_sampler(sampler, |sampler| sampler.set_i32(name, value));
    }

    pub fn sampler_parameter_f32(&self, sampler: NativeSampler, name: u32, value: f32) {
        self.change_sampler(sampler, |sampler| sampler.set_f32(name, value));
    }

    // Framebuffers.

    pub fn bind_framebuffer(&self, target: u32, framebuffer: Option<NativeFramebuffer>) {
        let mut state = self.state();
        let name = framebuffer.map_or(0, |framebuffer| framebuffer.0.get());
        if target != READ_FRAMEBUFFER {
            state.draw_framebuffer = name;
        }
        if target != DRAW_FRAMEBUFFER {
            state.read_framebuffer = name;
        }
    }

    pub fn framebuffer_texture_2d(
        &self,
        target: u32,
        attachment: u32,
        texture_target: u32,
        texture: Option<NativeTexture>,
        level: i32,
    ) {
        self.attach_texture(target, attachment, texture_target, texture, level, 0);
    }

    pub fn framebuffer_texture_layer(
        &self,
        target: u32,
        attachment: u32,
        texture: Option<NativeTexture>,
        level: i32,
        layer: i32,
    ) {
        self.attach_texture(target, attachment, 0, texture, level, layer);
    }

    fn attach_texture(
        &self,
        target: u32,
        attachment: u32,
        texture_target: u32,
        texture: Option<NativeTexture>,
        level: i32,
        layer: i32,
    ) {
        self.run(|state| {
            let [level, layer] = unsigned([level, layer])?;
            let source = match texture {
                None => None,
                Some(name) => {
                    let id = name.0.get();
                    let texture = state.textures.get(&id).ok_or(INVALID_OPERATION)?.clone();
                    Some(Source::Texture {
                        id,
                        texture,
                        target: texture_target,
                        level,
                        layer,
                    })
                }
            };
            state.attach(target, attachment, source)
        });
    }

    pub fn framebuffer_renderbuffer(
        &self,
        target: u32,
        attachment: u32,
        _renderbuffer_target: u32,
        renderbuffer: Option<NativeRenderbuffer>,
    ) {
        self.run(|state| {
            let source = match renderbuffer {
                None => None,
                Some(name) => {
                    let id = name.0.get();
                    let known = state.renderbuffers.get(&id);
                    let renderbuffer: Rc<RefCell<Renderbuffer>> =
                        known.ok_or(INVALID_OPERATION)?.clone();
                    Some(Source::Renderbuffer { id, renderbuffer })
                }
            };
            state.attach(target, attachment, source)
        });
    }

    pub fn bind_renderbuffer(&self, _target: u32, renderbuffer: Option<NativeRenderbuffer>) {
        self.state().renderbuffer = renderbuffer.map_or(0, |name| name.0.get());
    }

    pub fn renderbuffer_storage(&self, _target: u32, format: u32, width: i32, height: i32) {
        self.run(|state| state.renderbuffer_storage(0, format, [width, height]));
    }

    pub fn renderbuffer_storage_multisample(
        &self,
        _target: u32,
        samples: i32,
        format: u32,
        width: i32,
        height: i32,
    ) {
        self.run(|state| state.renderbuffer_storage(samples, format, [width, height]));
    }

    pub fn draw_buffers(&self, buffers: &[u32]) {
        let mut state = self.state();
        if let Some(framebuffer) = state.framebuffer(DRAW_FRAMEBUFFER) {
            framebuffer.borrow_mut().set_draw_buffers(buffers);
        } else {
            state.drawing_buffer.draws = buffers.first() == Some(&BACK);
        }
    }

    pub fn read_buffer(&self, buffer: u32) {
        let mut state = self.state();
        if let Some(framebuffer) = state.framebuffer(READ_FRAMEBUFFER) {
            framebuffer.borrow_mut().read_buffer = buffer;
        } else {
            state.drawing_buffer.reads = buffer == BACK;
        }
    }

    pub fn blit_framebuffer(
        &self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        to_x0: i32,
        to_y0: i32,
        to_x1: i32,
        to_y1: i32,
        mask: u32,
        filter: u32,
    ) {
        let (from, to) = ([x0, y0, x1, y1], [to_x0, to_y0, to_x1, to_y1]);
        self.run(|state| state.blit(from, to, mask, filter));
    }

    // Only a hint. The contents may as well stay.
    pub fn invalidate_framebuffer(&self, _target: u32, _attachments: &[u32]) {}

    pub fn invalidate_sub_framebuffer(
        &self,
        _target: u32,
        _attachments: &[u32],
        _x: i32,
        _y: i32,
        _width: i32,
        _height: i32,
    ) {
    }

    pub fn read_pixels(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        pixels: PixelPackData,
    ) {
        self.run(|state| state.read_pixels([x, y, width, height], format, ty, pixels));
    }

    // Queries, fences and transform feedback.

    pub fn begin_query(&self, target: u32, query: NativeQuery) {
        self.run(|state| state.begin_query(target, query.0.get()));
    }

    pub fn end_query(&self, target: u32) {
        self.run(|state| state.end_query(target));
    }

    /// The next object gets this name. Whoever chooses names can use an object without waiting
    /// until it is there. The names have to be new, and large, such as from
    /// 2^31 on, as the others are counted from 1.
    pub fn name_next(&self, name: u32) {
        self.state().given_name = Some(name);
    }

    pub fn fence_sync(&self, _condition: u32, _flags: u32) -> Result<NativeFence, String> {
        let mut state = self.state();
        state.settle();
        state.submit();
        let done = Arc::new(AtomicBool::new(false));
        let name = state.name() as usize;
        state.fences.insert(name, done.clone());
        state
            .gpu
            .queue
            .on_submitted_work_done(move || done.store(true, Ordering::Release));
        // The type wants a pointer. Nobody follows it.
        Ok(NativeFence(std::ptr::without_provenance_mut(name)))
    }

    pub fn is_sync(&self, fence: NativeFence) -> bool {
        self.state().fences.contains_key(&fence.0.addr())
    }

    pub fn delete_sync(&self, fence: NativeFence) {
        self.state().fences.remove(&fence.0.addr());
    }

    pub(crate) fn is_signaled(&self, fence: NativeFence) -> Option<bool> {
        let state = self.state();
        let done = state.fences.get(&fence.0.addr())?;
        if !done.load(Ordering::Acquire) {
            let _ = state.gpu.device.poll(wgpu::PollType::Poll);
        }
        Some(done.load(Ordering::Acquire))
    }

    /// `timeout` is in nanoseconds.
    pub fn client_wait_sync(&self, fence: NativeFence, _flags: u32, timeout: i32) -> u32 {
        let start = Instant::now();
        let timeout = Duration::from_nanos(timeout.max(0) as u64);
        loop {
            match self.is_signaled(fence) {
                None => return WAIT_FAILED,
                Some(true) if start.elapsed() < Duration::from_micros(50) => {
                    return ALREADY_SIGNALED;
                }
                Some(true) => return CONDITION_SATISFIED,
                Some(false) if start.elapsed() >= timeout => return TIMEOUT_EXPIRED,
                Some(false) => std::thread::sleep(Duration::from_micros(100)),
            }
        }
    }

    // Commands run in order anyway.
    pub fn wait_sync(&self, _fence: NativeFence, _flags: u32, _timeout: u64) {}

    pub fn is_transform_feedback(&self, feedback: NativeTransformFeedback) -> bool {
        self.state().feedbacks.contains_key(&feedback.0.get())
    }

    pub fn bind_transform_feedback(&self, _target: u32, feedback: Option<NativeTransformFeedback>) {
        self.state().feedback = feedback.map_or(0, |name| name.0.get());
    }

    fn change_feedback(&self, change: impl FnOnce(&mut Feedback)) {
        let mut state = self.state();
        let name = state.feedback;
        change(state.feedbacks.entry(name).or_default());
    }

    pub fn begin_transform_feedback(&self, mode: u32) {
        self.change_feedback(|feedback| {
            feedback.active = true;
            feedback.paused = false;
            feedback.mode = mode;
            feedback.written = 0;
        });
    }

    pub fn end_transform_feedback(&self) {
        self.change_feedback(|feedback| {
            feedback.active = false;
            feedback.paused = false;
        });
    }

    pub fn pause_transform_feedback(&self) {
        self.change_feedback(|feedback| feedback.paused = true);
    }

    pub fn resume_transform_feedback(&self) {
        self.change_feedback(|feedback| feedback.paused = false);
    }
}

/// The value for glClearBuffer, apart from colours.
#[derive(Clone, Copy)]
enum ClearOne {
    Nothing,
    Depth(f32),
    Stencil(i32),
    Both(f32, i32),
}
