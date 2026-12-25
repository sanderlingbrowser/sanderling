//! Drawing.

use std::rc::Rc;
use std::sync::Arc;

use glow::*;
use sanderling_shader::InputKind;
use wgpu::{TextureSampleType, TextureViewDimension};

use crate::format::{Format, Kind};
use crate::framebuffer::{MAX_COLORS, Targets};
use crate::gpu::Recorder;
use crate::pipeline::{self, ColorSlot, DepthSlot, Key, Slot, VertexSlot};
use crate::program::Linked;
use crate::state::{QUERY_PARTS, State};
use crate::vertices::{self, Conversion, Converted, MAX_ATTRIBUTES};

/// Converted copies of one buffer. A page with more different ones converts them again.
const MAX_CONVERSIONS: usize = 64;

/// What the open render pass has been told, to leave out what it knows.
#[derive(Default)]
pub struct PassState {
    targets: u64,
    pipeline: Option<Arc<wgpu::RenderPipeline>>,
    groups: [(Vec<u64>, Vec<u32>); 2],
    vertices: [Option<(u64, u64)>; MAX_ATTRIBUTES],
    indices: Option<(u64, wgpu::IndexFormat)>,
    viewport: Option<([i32; 4], [f32; 2])>,
    scissor: Option<[u32; 4]>,
    blend_color: Option<[f32; 4]>,
    stencil: Option<u32>,
}

impl PassState {
    pub fn new(targets: u64) -> Self {
        Self {
            targets,
            ..Self::default()
        }
    }
}

/// The indices of glDrawElements.
#[derive(Clone, Copy)]
pub struct Indices {
    pub ty: u32,
    pub offset: u32,
}

struct VertexSource {
    buffer: wgpu::Buffer,
    /// Tells buffers apart. Zero if nobody knows.
    id: u64,
    offset: u64,
}

/// What to draw, in wgpu's terms.
struct Call {
    first: u32,
    count: u32,
    instances: u32,
    /// The buffer, its number and the format.
    indices: Option<(wgpu::Buffer, u64, wgpu::IndexFormat)>,
}

/// The sampled target, dimension, and kind of a shader's sampler.
pub fn sampler_kind(ty: u32) -> (u32, TextureViewDimension, TextureSampleType) {
    use TextureViewDimension::{Cube, D2, D2Array, D3};
    const FLOAT: TextureSampleType = TextureSampleType::Float { filterable: true };
    const INT: TextureSampleType = TextureSampleType::Sint;
    const UINT: TextureSampleType = TextureSampleType::Uint;
    const DEPTH: TextureSampleType = TextureSampleType::Depth;
    match ty {
        SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Cube, FLOAT),
        SAMPLER_3D => (TEXTURE_3D, D3, FLOAT),
        SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, D2Array, FLOAT),
        SAMPLER_2D_SHADOW => (TEXTURE_2D, D2, DEPTH),
        SAMPLER_CUBE_SHADOW => (TEXTURE_CUBE_MAP, Cube, DEPTH),
        SAMPLER_2D_ARRAY_SHADOW => (TEXTURE_2D_ARRAY, D2Array, DEPTH),
        INT_SAMPLER_2D => (TEXTURE_2D, D2, INT),
        INT_SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Cube, INT),
        INT_SAMPLER_3D => (TEXTURE_3D, D3, INT),
        INT_SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, D2Array, INT),
        UNSIGNED_INT_SAMPLER_2D => (TEXTURE_2D, D2, UINT),
        UNSIGNED_INT_SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Cube, UINT),
        UNSIGNED_INT_SAMPLER_3D => (TEXTURE_3D, D3, UINT),
        UNSIGNED_INT_SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, D2Array, UINT),
        _ => (TEXTURE_2D, D2, FLOAT),
    }
}

fn topology(mode: u32) -> Result<wgpu::PrimitiveTopology, u32> {
    Ok(match mode {
        POINTS => wgpu::PrimitiveTopology::PointList,
        LINES => wgpu::PrimitiveTopology::LineList,
        LINE_STRIP | LINE_LOOP => wgpu::PrimitiveTopology::LineStrip,
        TRIANGLES | TRIANGLE_FAN => wgpu::PrimitiveTopology::TriangleList,
        TRIANGLE_STRIP => wgpu::PrimitiveTopology::TriangleStrip,
        _ => return Err(INVALID_ENUM),
    })
}

impl State {
    /// Carries out clears that wait.
    pub fn settle(&mut self) {
        if let Some(pending) = &self.pending {
            let targets = pending.targets.clone();
            self.open_pass(&targets);
        }
    }

    /// Makes sure that a render pass with these attachments is open.
    pub fn open_pass(&mut self, targets: &Rc<Targets>) {
        let waits = self.pending.as_ref().map(|pending| pending.targets.id);
        if waits.is_none() && self.recorder.pass.is_some() && self.pass.targets == targets.id {
            return;
        }
        if waits.is_some_and(|id| id != targets.id) {
            self.settle();
        }
        let pending = self.pending.take();
        let ops = |at: usize| wgpu::Operations {
            load: pending
                .as_ref()
                .and_then(|pending| pending.colors[at])
                .map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
            store: wgpu::StoreOp::Store,
        };
        for target in targets
            .colors
            .iter()
            .flatten()
            .chain(&targets.depth_stencil)
        {
            self.recorder.uses(&target.in_use);
        }
        let colors: Vec<_> = targets
            .colors
            .iter()
            .enumerate()
            .map(|(at, target)| {
                target
                    .as_ref()
                    .map(|target| wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: target.depth_slice,
                        resolve_target: None,
                        ops: ops(at),
                    })
            })
            .collect();
        let depth_stencil = targets.depth_stencil.as_ref().map(|target| {
            let kind = target.format.kind;
            wgpu::RenderPassDepthStencilAttachment {
                view: &target.view,
                depth_ops: (kind != Kind::Stencil).then(|| wgpu::Operations {
                    load: pending
                        .as_ref()
                        .and_then(|pending| pending.depth)
                        .map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: (kind != Kind::Depth).then(|| wgpu::Operations {
                    load: pending
                        .as_ref()
                        .and_then(|pending| pending.stencil)
                        .map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                    store: wgpu::StoreOp::Store,
                }),
            }
        });
        let query = self
            .active_queries
            .get(&ANY_SAMPLES_PASSED)
            .and_then(|name| self.queries.get_mut(name));
        let set = query
            .as_ref()
            .filter(|query| query.parts < QUERY_PARTS)
            .and_then(|query| query.set.clone());
        let mut pass = self
            .recorder
            .main()
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &colors,
                depth_stencil_attachment: depth_stencil,
                timestamp_writes: None,
                occlusion_query_set: set.as_ref(),
                multiview_mask: None,
            })
            .forget_lifetime();
        if let Some(query) = query {
            if set.is_some() {
                pass.begin_occlusion_query(query.parts);
                self.recorder.counting = true;
            }
            query.parts += 1;
        }
        self.recorder.pass = Some(pass);
        self.pass = PassState::new(targets.id);
    }

    /// Finds the textures and samplers for a program and puts them into `bound_textures`.
    fn find_textures(&mut self, linked: &Linked, targets: &Targets) -> Result<(), u32> {
        let known = &self.bound_textures;
        if known.epoch == self.texture_epoch
            && known.batch == self.recorder.batch()
            && known.program == linked.serial
            && known.targets == targets.id
        {
            return Ok(());
        }
        let mut found = std::mem::take(&mut self.bound_textures);
        found.key.clear();
        found.slots.clear();
        found.views.clear();
        found.key.extend([1, linked.serial]);
        let units = linked.units.borrow();
        for (sampler, unit) in linked.program.samplers.iter().zip(units.iter()) {
            let (target, dimension, wanted) = sampler_kind(sampler.ty);
            let unit = self
                .units
                .get_mut(*unit as usize)
                .ok_or(INVALID_OPERATION)?;
            let own_sampler = unit.sampler.as_ref().map(|sampler| *sampler.borrow());
            let texture = unit
                .slot(target)
                .and_then(|slot| slot.as_ref())
                .map(|(_, texture)| texture.clone());
            let mut state = own_sampler.unwrap_or_default();
            let mut view = None;
            if let Some(texture) = texture {
                let mut texture = texture.borrow_mut();
                if own_sampler.is_none() {
                    state = texture.sampler;
                }
                view = texture.sample_view(&mut self.recorder, &state).cloned();
                self.recorder.uses(&texture.in_use);
            }
            // What the shader gets if the texture is of another kind than its sampler.
            let sample_type = view
                .as_ref()
                .and_then(|view| match (wanted, view.sample_type) {
                    (TextureSampleType::Float { .. }, kind @ TextureSampleType::Float { .. }) => {
                        Some(kind)
                    }
                    (TextureSampleType::Float { .. }, TextureSampleType::Depth) => {
                        Some(TextureSampleType::Float { filterable: false })
                    }
                    (wanted, kind) => (wanted == kind).then_some(kind),
                });
            let sample_type = match sample_type {
                Some(sample_type) => sample_type,
                None => {
                    view = None;
                    wanted
                }
            };
            let view = match view {
                Some(view) => {
                    let attached = targets
                        .colors
                        .iter()
                        .flatten()
                        .chain(&targets.depth_stencil);
                    let (first, count) = view.levels;
                    // Reading what is being drawn to.
                    if attached.into_iter().any(|target| {
                        target.texture == view.texture
                            && (first..first.saturating_add(count)).contains(&target.mip)
                    }) {
                        return Err(INVALID_OPERATION);
                    }
                    view
                }
                None => self
                    .blanks
                    .get(&mut self.recorder, dimension, wanted)
                    .clone(),
            };
            let (sampler_object, sampler_id) =
                self.sampler_cache
                    .get(&self.gpu.device, &state, sample_type);
            let mut stages = wgpu::ShaderStages::NONE;
            stages.set(wgpu::ShaderStages::VERTEX, sampler.vertex);
            stages.set(wgpu::ShaderStages::FRAGMENT, sampler.fragment);
            found.key.extend([view.id, *sampler_id]);
            found.slots.push(Slot {
                sample_type,
                dimension,
                stages,
            });
            found.views.push((view, sampler_object.clone()));
        }
        found.epoch = self.texture_epoch;
        found.batch = self.recorder.batch();
        found.program = linked.serial;
        found.targets = targets.id;
        self.bound_textures = found;
        Ok(())
    }

    /// Finds the vertex data for a program.
    fn find_vertices(
        &mut self,
        linked: &Linked,
        first: u32,
        count: u32,
        instances: u32,
        indexed: bool,
        sources: &mut Vec<VertexSource>,
    ) -> Result<[Option<VertexSlot>; MAX_ATTRIBUTES], u32> {
        let mut slots = [None; MAX_ATTRIBUTES];
        let array = self
            .vertex_arrays
            .get(&self.vertex_array)
            .ok_or(INVALID_OPERATION)?;
        for attribute in &linked.program.attributes {
            if attribute.name.starts_with("gl_") {
                continue;
            }
            let (components, _) = crate::program::shape(attribute.ty);
            let columns = attribute.columns * attribute.size.max(1) as u32;
            for location in attribute.location..attribute.location + columns {
                let at = location as usize;
                let input = array.attributes.get(at).ok_or(INVALID_OPERATION)?;
                if !input.enabled {
                    let constant = self.constants[at];
                    let (chunk, offset) = self
                        .recorder
                        .push(bytemuck::cast_slice(&constant.words), 16);
                    slots[sources.len()] = Some(VertexSlot {
                        location,
                        format: match constant.kind {
                            InputKind::Float => wgpu::VertexFormat::Float32x4,
                            InputKind::Int => wgpu::VertexFormat::Sint32x4,
                            InputKind::Uint => wgpu::VertexFormat::Uint32x4,
                        },
                        kind: constant.kind,
                        stride: 0,
                        offset: 0,
                        instanced: true,
                    });
                    sources.push(VertexSource {
                        buffer: self.recorder.ring.buffer(chunk).clone(),
                        id: 0,
                        offset: offset.into(),
                    });
                    continue;
                }
                let layout = input.layout;
                let instanced = input.divisor > 0;
                let needed = if instanced {
                    instances.div_ceil(input.divisor)
                } else if indexed {
                    0
                } else {
                    first.saturating_add(count)
                };
                let shared = input.buffer.as_ref().ok_or(INVALID_OPERATION)?;
                let mut buffer = shared.borrow_mut();
                let end = |bytes: u32| {
                    u64::from(layout.offset)
                        + u64::from(needed.saturating_sub(1)) * u64::from(layout.step())
                        + u64::from(bytes)
                };
                if needed > 0 && end(layout.element_size()) > buffer.size || buffer.gpu.is_none() {
                    return Err(INVALID_OPERATION);
                }
                let native = layout.native(components).filter(|(format, _)| {
                    input.divisor <= 1
                        && buffer
                            .gpu
                            .as_ref()
                            .is_some_and(|gpu| end(format.size() as u32) <= gpu.size())
                });
                if let Some((format, kind)) = native {
                    slots[sources.len()] = Some(VertexSlot {
                        location,
                        format,
                        kind,
                        stride: layout.step(),
                        offset: layout.offset % 4,
                        instanced,
                    });
                    self.recorder.uses(&buffer.in_use);
                    sources.push(VertexSource {
                        buffer: buffer.gpu.clone().ok_or(INVALID_OPERATION)?,
                        id: buffer.id,
                        offset: (layout.offset & !3).into(),
                    });
                    continue;
                }
                let conversion = Conversion::Vertices {
                    layout,
                    repeat: input.divisor.max(1),
                    limit: if input.divisor > 1 {
                        instances.into()
                    } else {
                        u64::MAX
                    },
                };
                let converted =
                    converted(&mut buffer, conversion, &mut self.recorder, |gpu, bytes| {
                        let Conversion::Vertices {
                            layout,
                            repeat,
                            limit,
                        } = conversion
                        else {
                            return None;
                        };
                        layout.converted(gpu, bytes, repeat, limit)
                    })
                    .ok_or(OUT_OF_MEMORY)?;
                let kind = layout.converted_kind();
                slots[sources.len()] = Some(VertexSlot {
                    location,
                    format: match kind {
                        InputKind::Float => wgpu::VertexFormat::Float32x4,
                        InputKind::Int => wgpu::VertexFormat::Sint32x4,
                        InputKind::Uint => wgpu::VertexFormat::Uint32x4,
                    },
                    kind,
                    stride: 16,
                    offset: 0,
                    instanced,
                });
                sources.push(VertexSource {
                    buffer: converted.buffer,
                    id: 0,
                    offset: 0,
                });
            }
        }
        Ok(slots)
    }

    /// Finds the index data, and makes some where OpenGL has modes that wgpu lacks.
    fn find_indices(
        &mut self,
        mode: u32,
        first: u32,
        count: u32,
        instances: u32,
        indices: Option<Indices>,
    ) -> Result<Option<Call>, u32> {
        let Some(indices) = indices else {
            if !vertices::needs_indices(mode) {
                return Ok(Some(Call {
                    first,
                    count,
                    instances,
                    indices: None,
                }));
            }
            if self.counted.len() > MAX_CONVERSIONS {
                self.counted.clear();
            }
            let counted = match self.counted.get(&(mode, count)) {
                Some(counted) => counted.clone(),
                None => {
                    let Some(counted) = vertices::counted(&self.gpu, mode, count) else {
                        return Ok(None);
                    };
                    self.counted.insert((mode, count), counted.clone());
                    counted
                }
            };
            return Ok(Some(Call {
                first: 0,
                count: counted.count as u32,
                instances,
                indices: Some((counted.buffer, 0, wgpu::IndexFormat::Uint32)),
            }));
        };
        let size = vertices::type_size(indices.ty);
        let shared = self
            .vertex_array()
            .indices
            .clone()
            .ok_or(INVALID_OPERATION)?;
        let mut buffer = shared.borrow_mut();
        let end = u64::from(indices.offset) + u64::from(count) * u64::from(size);
        if !indices.offset.is_multiple_of(size) || end > buffer.size {
            return Err(INVALID_OPERATION);
        }
        let format = match indices.ty {
            UNSIGNED_SHORT => Some(wgpu::IndexFormat::Uint16),
            UNSIGNED_INT => Some(wgpu::IndexFormat::Uint32),
            UNSIGNED_BYTE => None,
            _ => return Err(INVALID_ENUM),
        };
        if let Some(format) = format
            && !vertices::needs_indices(mode)
        {
            self.recorder.uses(&buffer.in_use);
            return Ok(Some(Call {
                first: indices.offset / size,
                count,
                instances,
                indices: Some((
                    buffer.gpu.clone().ok_or(INVALID_OPERATION)?,
                    buffer.id,
                    format,
                )),
            }));
        }
        let conversion = Conversion::Indices {
            mode,
            ty: indices.ty,
            offset: indices.offset,
            count,
        };
        let part = indices.offset as usize..end as usize;
        let converted = converted(&mut buffer, conversion, &mut self.recorder, |gpu, bytes| {
            vertices::indices(gpu, mode, indices.ty, bytes.get(part)?)
        });
        Ok(converted.map(|converted| Call {
            first: 0,
            count: converted.count as u32,
            instances,
            indices: Some((converted.buffer, 0, wgpu::IndexFormat::Uint32)),
        }))
    }

    fn key(
        &self,
        linked: &Linked,
        targets: &Targets,
        mode: u32,
        call: &Call,
        slots: [Option<VertexSlot>; MAX_ATTRIBUTES],
    ) -> Result<Key, u32> {
        let raster = &self.raster;
        let topology = topology(mode)?;
        let triangles = matches!(mode, TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN);
        let written: u32 = linked
            .program
            .outputs
            .iter()
            .flat_map(|output| output.location..output.location + output.size.max(1) as u32)
            .filter(|location| *location < 32)
            .fold(0, |bits, location| bits | 1 << location);
        let blend = raster.blend.then(|| {
            let component = |equation: u32, source: u32, target: u32| {
                let operation = pipeline::blend_operation(equation);
                let limits = matches!(
                    operation,
                    wgpu::BlendOperation::Min | wgpu::BlendOperation::Max
                );
                wgpu::BlendComponent {
                    // Minimum and maximum take no factors, and wgpu wants to see ones.
                    src_factor: if limits {
                        wgpu::BlendFactor::One
                    } else {
                        pipeline::blend_factor(source)
                    },
                    dst_factor: if limits {
                        wgpu::BlendFactor::One
                    } else {
                        pipeline::blend_factor(target)
                    },
                    operation,
                }
            };
            let [equation, alpha_equation] = raster.blend_equation;
            let [source, target, alpha_source, alpha_target] = raster.blend_function;
            wgpu::BlendState {
                color: component(equation, source, target),
                alpha: component(alpha_equation, alpha_source, alpha_target),
            }
        });
        // Whether the program's output has the type that the target needs.
        let fits = |at: usize, format: &Format| {
            linked.program.outputs.iter().all(|output| {
                !(output.location..output.location + output.size.max(1) as u32)
                    .contains(&(at as u32))
                    || output_kind(output.ty) == format.kind
            })
        };
        let mut colors = [None; MAX_COLORS];
        for (at, (slot, target)) in colors.iter_mut().zip(&targets.colors).enumerate() {
            let Some(target) = target else { continue };
            let is_written = written & 1 << at != 0 && !raster.discard;
            *slot = Some(ColorSlot {
                format: target.format.wgpu,
                mask: if is_written && fits(at, &target.format) {
                    raster.color_writes() & target.format.color_mask
                } else {
                    wgpu::ColorWrites::empty()
                },
                blend: blend.filter(|_| is_written && self.gpu.can_blend(target.format.wgpu)),
            });
        }
        let depth = targets.depth_stencil.as_ref().map(|target| {
            let kind = target.format.kind;
            let has_depth = kind != Kind::Stencil && raster.depth_test && !raster.discard;
            let has_stencil = kind != Kind::Depth && raster.stencil_test && !raster.discard;
            let face = |face: &crate::state::StencilFace| wgpu::StencilFaceState {
                compare: pipeline::compare(face.function),
                fail_op: pipeline::stencil_operation(face.fail),
                depth_fail_op: pipeline::stencil_operation(face.depth_fail),
                pass_op: pipeline::stencil_operation(face.pass),
            };
            DepthSlot {
                format: target.format.wgpu,
                write: has_depth && raster.depth_mask,
                compare: if has_depth {
                    pipeline::compare(raster.depth_function)
                } else {
                    wgpu::CompareFunction::Always
                },
                stencil: if has_stencil {
                    // y is upside down for wgpu, but `front_face` makes up for that.
                    wgpu::StencilState {
                        front: face(&raster.stencil[0]),
                        back: face(&raster.stencil[1]),
                        read_mask: raster.stencil[0].read_mask & 0xff,
                        write_mask: raster.stencil[0].write_mask & 0xff,
                    }
                } else {
                    wgpu::StencilState::default()
                },
                bias: if raster.offset_fill && triangles && kind != Kind::Stencil {
                    let [factor, units] = raster.offset;
                    (units as i32, (factor + 0.).to_bits())
                } else {
                    (0, 0)
                },
            }
        });
        Ok(Key {
            program: linked.serial,
            vertices: slots,
            topology,
            strip: call
                .indices
                .as_ref()
                .filter(|_| topology.is_strip())
                .map(|(_, _, format)| *format),
            // Pictures are upside down for wgpu, so what turns left for the page turns right.
            front: if raster.front_face == CCW {
                wgpu::FrontFace::Cw
            } else {
                wgpu::FrontFace::Ccw
            },
            cull: (raster.cull && triangles).then(|| {
                if raster.cull_face == FRONT {
                    wgpu::Face::Front
                } else {
                    wgpu::Face::Back
                }
            }),
            colors,
            color_count: targets.colors.len().min(MAX_COLORS) as u8,
            depth,
            samples: targets.samples.max(1),
            alpha_to_coverage: raster.alpha_to_coverage
                && targets.samples > 1
                && targets
                    .colors
                    .first()
                    .and_then(Option::as_ref)
                    .is_some_and(|target| fits(0, &target.format))
                && written & 1 != 0,
            textures: self.bound_textures.slots.clone(),
            feedback: self.feedback_is_on(),
        })
    }

    fn feedback_is_on(&self) -> bool {
        self.feedbacks
            .get(&self.feedback)
            .is_some_and(|feedback| feedback.active && !feedback.paused)
    }

    pub fn draw(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        instances: i32,
        indices: Option<Indices>,
    ) -> Result<(), u32> {
        let (Ok(first), Ok(count), Ok(instances)) = (
            u32::try_from(first),
            u32::try_from(count),
            u32::try_from(instances),
        ) else {
            return Err(INVALID_VALUE);
        };
        topology(mode)?;
        let linked = self.linked.clone().ok_or(INVALID_OPERATION)?;
        if count == 0 || instances == 0 {
            return Ok(());
        }
        let feedback = self.feedback_is_on();
        let triangles = matches!(mode, TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN);
        if self.raster.cull && self.raster.cull_face == FRONT_AND_BACK && triangles && !feedback {
            return Ok(());
        }
        let targets = self.targets().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.targets.id != targets.id)
        {
            // It may be a texture that this draw reads.
            self.settle();
        }
        self.find_textures(&linked, &targets)?;
        let mut sources = Vec::with_capacity(8);
        let slots = self.find_vertices(
            &linked,
            first,
            count,
            instances,
            indices.is_some(),
            &mut sources,
        )?;
        let Some(call) = self.find_indices(mode, first, count, instances, indices)? else {
            return Ok(());
        };
        let key = self.key(&linked, &targets, mode, &call, slots)?;
        let Some(pipeline) = self.pipelines.get(&self.gpu, &linked, &key) else {
            return Err(INVALID_OPERATION);
        };

        // The part of the target that can change.
        let [width, height] = targets.size;
        let [x, y, w, h] =
            self.scissor(targets.size)
                .unwrap_or([0, 0, width as i32, height as i32]);
        let left = x.clamp(0, width as i32) as u32;
        let bottom = y.clamp(0, height as i32) as u32;
        let right = x.saturating_add(w).clamp(0, width as i32) as u32;
        let top = y.saturating_add(h).clamp(0, height as i32) as u32;
        let [_, _, view_width, view_height] = self.raster.viewport;
        let is_empty = left >= right || bottom >= top || view_width <= 0 || view_height <= 0;
        if is_empty && !feedback {
            return Ok(());
        }

        let (group_key, offsets, ranges) = self.find_uniforms(&linked)?;
        let feedback_group = if feedback {
            Some(self.find_feedback(&linked, first, count, instances, mode)?)
        } else {
            None
        };
        if feedback {
            // wgpu lets no buffer be written and read otherwise in one pass.
            self.settle();
            self.recorder.end_pass();
        }
        self.open_pass(&targets);

        let batch = self.recorder.batch();
        let Recorder { pass, ring, .. } = &mut self.recorder;
        let Some(pass) = pass else {
            return Err(INVALID_OPERATION);
        };
        let state = &mut self.pass;
        if !state
            .pipeline
            .as_ref()
            .is_some_and(|known| Arc::ptr_eq(known, &pipeline))
        {
            pass.set_pipeline(&pipeline);
            state.pipeline = Some(pipeline);
        }
        if state.groups[0].0 != group_key || state.groups[0].1 != offsets {
            let group = self.pipelines.group(&group_key, batch, || {
                let program = &linked.program;
                let own = (program.default_block_size > 0).then(|| wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: ring.buffer(group_key[2] as usize),
                        offset: 0,
                        size: std::num::NonZeroU64::new(program.default_block_size.into()),
                    }),
                });
                let blocks = program.blocks.iter().zip(&ranges).map(|(block, buffer)| {
                    wgpu::BindGroupEntry {
                        binding: block.binding,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer,
                            offset: 0,
                            size: std::num::NonZeroU64::new(block.size.into()),
                        }),
                    }
                });
                let entries: Vec<_> = own.into_iter().chain(blocks).collect();
                self.gpu
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &linked.parts.uniform_layout,
                        entries: &entries,
                    })
            });
            pass.set_bind_group(0, group, &offsets);
            state.groups[0] = (group_key, offsets);
        }
        if state.groups[1].0 != self.bound_textures.key {
            let textures = &self.bound_textures;
            let layout = self
                .pipelines
                .texture_layout(&self.gpu, &textures.slots)
                .clone();
            let group = self.pipelines.group(&textures.key, batch, || {
                let entries: Vec<_> = textures
                    .views
                    .iter()
                    .enumerate()
                    .flat_map(|(at, (view, sampler))| {
                        [
                            wgpu::BindGroupEntry {
                                binding: at as u32 * 2,
                                resource: wgpu::BindingResource::TextureView(&view.view),
                            },
                            wgpu::BindGroupEntry {
                                binding: at as u32 * 2 + 1,
                                resource: wgpu::BindingResource::Sampler(sampler),
                            },
                        ]
                    })
                    .collect();
                self.gpu
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &layout,
                        entries: &entries,
                    })
            });
            pass.set_bind_group(1, group, &[]);
            state.groups[1].0.clone_from(&textures.key);
        }
        if let Some((group, offset)) = &feedback_group {
            pass.set_bind_group(2, group, &[*offset]);
        }
        for (at, source) in sources.iter().enumerate() {
            let place = (source.id, source.offset);
            if source.id == 0 || state.vertices[at] != Some(place) {
                pass.set_vertex_buffer(at as u32, source.buffer.slice(source.offset..));
                state.vertices[at] = (source.id != 0).then_some(place);
            }
        }
        if !is_empty {
            let view = (self.raster.viewport, self.raster.depth_range);
            if state.viewport != Some(view) {
                let limit = (self.gpu.limits.max_texture_dimension_2d * 2) as i32;
                let [x, y, w, h] = self.raster.viewport;
                let (x, y) = (x.max(-limit), y.max(-limit));
                let [near, far] = self.raster.depth_range;
                pass.set_viewport(
                    x as f32,
                    y as f32,
                    w.min(limit - 1 - x.max(0)).max(1) as f32,
                    h.min(limit - 1 - y.max(0)).max(1) as f32,
                    near,
                    far.max(near),
                );
                state.viewport = Some(view);
            }
        }
        let scissor = if is_empty {
            [0, 0, 0, 0]
        } else {
            [left, bottom, right - left, top - bottom]
        };
        if state.scissor != Some(scissor) {
            let [x, y, w, h] = scissor;
            pass.set_scissor_rect(x, y, w, h);
            state.scissor = Some(scissor);
        }
        if self.raster.blend {
            let [r, g, b, a] = self.raster.blend_color;
            // See `blend_factor`.
            let alpha = self.raster.blend_function[..2]
                .iter()
                .any(|factor| matches!(*factor, CONSTANT_ALPHA | ONE_MINUS_CONSTANT_ALPHA));
            let color = if alpha { [a; 4] } else { [r, g, b, a] };
            if state.blend_color != Some(color) {
                let [r, g, b, a] = color.map(f64::from);
                pass.set_blend_constant(wgpu::Color { r, g, b, a });
                state.blend_color = Some(color);
            }
        }
        if self.raster.stencil_test {
            let reference = self.raster.stencil[0].reference.clamp(0, 0xff) as u32;
            if state.stencil != Some(reference) {
                pass.set_stencil_reference(reference);
                state.stencil = Some(reference);
            }
        }
        match call.indices {
            None => pass.draw(
                call.first..call.first.saturating_add(call.count),
                0..call.instances,
            ),
            Some((buffer, id, format)) => {
                if id == 0 || state.indices != Some((id, format)) {
                    pass.set_index_buffer(buffer.slice(..), format);
                    state.indices = (id != 0).then_some((id, format));
                }
                let base = if indices.is_none() { first as i32 } else { 0 };
                pass.draw_indexed(
                    call.first..call.first.saturating_add(call.count),
                    base,
                    0..call.instances,
                );
            }
        }
        if feedback {
            self.recorder.end_pass();
        }
        Ok(())
    }

    /// The bind group of the uniforms: its key, the offsets and the buffers of the blocks.
    #[allow(clippy::type_complexity)]
    fn find_uniforms(
        &mut self,
        linked: &Linked,
    ) -> Result<(Vec<u64>, Vec<u32>, Vec<wgpu::Buffer>), u32> {
        let program = &linked.program;
        let mut key = vec![0, linked.serial];
        let mut offsets = Vec::with_capacity(program.blocks.len() + 1);
        let mut buffers = Vec::with_capacity(program.blocks.len());
        if program.default_block_size > 0 {
            let placed = linked.place(&mut self.recorder, self.raster.depth_range);
            key.push(placed.chunk as u64);
            offsets.push(placed.offset);
        }
        let bindings = linked.block_bindings.borrow();
        for (block, binding) in program.blocks.iter().zip(bindings.iter()) {
            let range = self
                .uniform_buffers
                .get(*binding as usize)
                .and_then(Option::as_ref)
                .ok_or(INVALID_OPERATION)?;
            let buffer = range.buffer.borrow();
            let size = range
                .size
                .unwrap_or(buffer.size.saturating_sub(range.offset));
            let gpu = buffer.gpu.as_ref().ok_or(INVALID_OPERATION)?;
            let needed = u64::from(block.size);
            if size.next_multiple_of(16) < needed || range.offset + needed > gpu.size() {
                return Err(INVALID_OPERATION);
            }
            self.recorder.uses(&buffer.in_use);
            key.push(buffer.id);
            offsets.push(range.offset as u32);
            buffers.push(gpu.clone());
        }
        Ok((key, offsets, buffers))
    }

    /// The bind group for transform feedback, and the offset of its numbers.
    fn find_feedback(
        &mut self,
        linked: &Linked,
        first: u32,
        count: u32,
        instances: u32,
        mode: u32,
    ) -> Result<(wgpu::BindGroup, u32), u32> {
        let strides = &linked.program.feedback_strides;
        let feedback = self
            .feedbacks
            .get_mut(&self.feedback)
            .ok_or(INVALID_OPERATION)?;
        if feedback.mode != mode || strides.is_empty() {
            return Err(INVALID_OPERATION);
        }
        let vertices = u64::from(count) * u64::from(instances);
        // The shader counts from `first`. Later draws go on where the last one ended.
        let numbers = [first.wrapping_sub(feedback.written as u32), count, 0, 0];
        let alignment = self.gpu.limits.min_uniform_buffer_offset_alignment;
        let (chunk, offset) = self
            .recorder
            .push(bytemuck::cast_slice(&numbers), alignment as usize);
        let mut buffers = Vec::new();
        for (range, stride) in feedback.buffers.iter().zip(strides) {
            let range = range.as_ref().ok_or(INVALID_OPERATION)?;
            let mut buffer = range.buffer.borrow_mut();
            let size = range
                .size
                .unwrap_or(buffer.size.saturating_sub(range.offset))
                & !3;
            let needed = feedback
                .written
                .saturating_add(vertices)
                .saturating_mul(u64::from(*stride) * 4);
            let storage = u64::from(self.gpu.limits.min_storage_buffer_offset_alignment);
            if needed > size || !range.offset.is_multiple_of(storage) {
                return Err(INVALID_OPERATION);
            }
            self.recorder.uses(&buffer.in_use);
            let gpu = buffer.gpu.clone().ok_or(INVALID_OPERATION)?;
            buffer.changed_there();
            buffers.push((gpu, range.offset, size));
        }
        if buffers.len() != strides.len() {
            return Err(INVALID_OPERATION);
        }
        feedback.written += vertices;
        let primitives = match mode {
            TRIANGLES => count / 3,
            LINES => count / 2,
            _ => count,
        };
        if let Some(query) = self
            .active_queries
            .get(&TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN)
            .and_then(|name| self.queries.get_mut(name))
        {
            query.count = query.count.wrapping_add(primitives.wrapping_mul(instances));
        }
        let layout = self.pipelines.feedback_layout(&self.gpu, buffers.len());
        let entries: Vec<_> = buffers
            .iter()
            .enumerate()
            .map(|(at, (buffer, offset, size))| wgpu::BindGroupEntry {
                binding: at as u32,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer,
                    offset: *offset,
                    size: std::num::NonZeroU64::new(*size),
                }),
            })
            .chain([wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: self.recorder.ring.buffer(chunk),
                    offset: 0,
                    size: std::num::NonZeroU64::new(16),
                }),
            }])
            .collect();
        let group = self
            .gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout,
                entries: &entries,
            });
        Ok((group, offset))
    }
}

/// The kind of numbers that a shader's output has.
fn output_kind(ty: u32) -> Kind {
    match ty {
        INT | INT_VEC2 | INT_VEC3 | INT_VEC4 => Kind::Int,
        UNSIGNED_INT | UNSIGNED_INT_VEC2 | UNSIGNED_INT_VEC3 | UNSIGNED_INT_VEC4 => Kind::Uint,
        _ => Kind::Float,
    }
}

/// A converted form of a buffer, made again if the buffer has changed.
fn converted(
    buffer: &mut crate::buffer::Buffer,
    conversion: Conversion,
    recorder: &mut Recorder,
    make: impl FnOnce(&crate::gpu::Gpu, &[u8]) -> Option<Converted>,
) -> Option<Converted> {
    let version = buffer.version;
    if let Some((_, _, known)) = buffer
        .converted
        .iter()
        .find(|(what, of, _)| *what == conversion && *of == version)
    {
        return Some(known.clone());
    }
    let gpu = recorder.gpu().clone();
    let new = make(&gpu, buffer.bytes(recorder))?;
    buffer.converted.retain(|(_, of, _)| *of == version);
    if buffer.converted.len() >= MAX_CONVERSIONS {
        buffer.converted.remove(0);
    }
    buffer.converted.push((conversion, version, new.clone()));
    Some(new)
}
