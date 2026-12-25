//! Framebuffer objects.

use std::cell::RefCell;
use std::rc::Rc;

use glow::{
    BACK, COLOR_ATTACHMENT0, DEPTH_ATTACHMENT, DEPTH_STENCIL_ATTACHMENT, NONE, STENCIL_ATTACHMENT,
    TEXTURE_CUBE_MAP_NEGATIVE_Z, TEXTURE_CUBE_MAP_POSITIVE_X,
};

use crate::gpu::Recorder;
use crate::texture::{Attachment, Texture};

pub const MAX_COLORS: usize = 8;

pub type SharedTexture = Rc<RefCell<Texture>>;

/// A renderbuffer object. Empty until it gets storage.
#[derive(Default)]
pub struct Renderbuffer {
    pub attachment: Option<Attachment>,
    pub format: u32,
    pub size: [i32; 2],
    pub samples: i32,
    /// Counts changes of the attachment.
    pub version: u64,
}

#[derive(Clone)]
pub enum Source {
    Texture {
        id: u32,
        texture: SharedTexture,
        /// The target of glFramebufferTexture2D, which names the side of a cube.
        target: u32,
        level: u32,
        layer: u32,
    },
    Renderbuffer {
        id: u32,
        renderbuffer: Rc<RefCell<Renderbuffer>>,
    },
}

impl Source {
    pub fn id(&self) -> u32 {
        match self {
            Self::Texture { id, .. } | Self::Renderbuffer { id, .. } => *id,
        }
    }

    fn version(&self) -> u64 {
        match self {
            Self::Texture { texture, .. } => texture.borrow().version(),
            Self::Renderbuffer { renderbuffer, .. } => renderbuffer.borrow().version,
        }
    }

    fn attachment(&self, recorder: &mut Recorder) -> Option<Attachment> {
        match self {
            Self::Texture {
                texture,
                target,
                level,
                layer,
                ..
            } => {
                let layer = match *target {
                    TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                        target - TEXTURE_CUBE_MAP_POSITIVE_X
                    }
                    _ => *layer,
                };
                texture.borrow_mut().attachment(recorder, *level, layer)
            }
            Self::Renderbuffer { renderbuffer, .. } => renderbuffer.borrow().attachment.clone(),
        }
    }
}

/// What a framebuffer draws to.
#[derive(Clone, Default)]
pub struct Targets {
    /// By number of the shader's output.
    pub colors: Vec<Option<Attachment>>,
    pub depth_stencil: Option<Attachment>,
    pub size: [u32; 2],
    pub samples: u32,
    /// Different for each set of attachments.
    pub id: u64,
}

impl Targets {
    pub fn new(
        mut colors: Vec<Option<Attachment>>,
        depth_stencil: Option<Attachment>,
        id: u64,
    ) -> Option<Self> {
        while colors.last().is_some_and(Option::is_none) {
            colors.pop();
        }
        let mut all = colors.iter().flatten().chain(&depth_stencil);
        let first = all.next()?;
        let (size, samples) = (first.size, first.samples);
        // wgpu wants all of them to be alike. Pages hardly ever do anything else.
        if all.any(|other| other.size != size || other.samples != samples) {
            return None;
        }
        Some(Self {
            size,
            samples,
            colors,
            depth_stencil,
            id,
        })
    }
}

pub struct Framebuffer {
    pub colors: [Option<Source>; MAX_COLORS],
    pub depth: Option<Source>,
    pub stencil: Option<Source>,
    pub draw_buffers: Vec<u32>,
    pub read_buffer: u32,
    /// Changes when something else is attached.
    changed: bool,
    versions: u64,
    targets: Option<Rc<Targets>>,
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self {
            colors: Default::default(),
            depth: None,
            stencil: None,
            draw_buffers: vec![COLOR_ATTACHMENT0],
            read_buffer: COLOR_ATTACHMENT0,
            changed: true,
            versions: 0,
            targets: None,
        }
    }
}

impl Framebuffer {
    pub fn attach(&mut self, attachment: u32, source: Option<Source>) {
        self.changed = true;
        match attachment {
            DEPTH_ATTACHMENT => self.depth = source,
            STENCIL_ATTACHMENT => self.stencil = source,
            DEPTH_STENCIL_ATTACHMENT => {
                self.depth.clone_from(&source);
                self.stencil = source;
            }
            _ => {
                let at = attachment.wrapping_sub(COLOR_ATTACHMENT0) as usize;
                if let Some(color) = self.colors.get_mut(at) {
                    *color = source;
                }
            }
        }
    }

    pub fn set_draw_buffers(&mut self, buffers: &[u32]) {
        self.changed = true;
        self.draw_buffers = buffers.iter().copied().take(MAX_COLORS).collect();
    }

    pub fn source(&self, attachment: u32) -> Option<&Source> {
        match attachment {
            DEPTH_ATTACHMENT | DEPTH_STENCIL_ATTACHMENT => self.depth.as_ref(),
            STENCIL_ATTACHMENT => self.stencil.as_ref(),
            _ => self
                .colors
                .get(attachment.wrapping_sub(COLOR_ATTACHMENT0) as usize)?
                .as_ref(),
        }
    }

    /// `None` if nothing can be drawn to it.
    pub fn targets(&mut self, recorder: &mut Recorder, next_id: &mut u64) -> Option<Rc<Targets>> {
        let sources = self.colors.iter().chain([&self.depth, &self.stencil]);
        // Versions only grow, so the sum changes with each of them.
        let versions: u64 = sources.flatten().map(Source::version).sum();
        if self.changed || versions != self.versions {
            let colors = self
                .draw_buffers
                .iter()
                .map(|buffer| match *buffer {
                    NONE | BACK => None,
                    buffer => self
                        .colors
                        .get(buffer.wrapping_sub(COLOR_ATTACHMENT0) as usize)?
                        .as_ref()?
                        .attachment(recorder),
                })
                .collect();
            let depth_stencil = self
                .depth
                .as_ref()
                .or(self.stencil.as_ref())
                .and_then(|source| source.attachment(recorder));
            *next_id += 1;
            self.targets = Targets::new(colors, depth_stencil, *next_id).map(Rc::new);
            self.changed = false;
            // Making the attachments can change the versions.
            let sources = self.colors.iter().chain([&self.depth, &self.stencil]);
            self.versions = sources.flatten().map(Source::version).sum();
        }
        self.targets.clone()
    }

    /// What glReadPixels and copies read.
    pub fn read_color(&self, recorder: &mut Recorder) -> Option<Attachment> {
        self.source(self.read_buffer)?.attachment(recorder)
    }

    pub fn depth_stencil(&self, recorder: &mut Recorder) -> Option<Attachment> {
        self.depth
            .as_ref()
            .or(self.stencil.as_ref())?
            .attachment(recorder)
    }
}
