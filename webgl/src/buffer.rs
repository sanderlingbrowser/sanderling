//! Buffer objects.

use std::cell::RefCell;
use std::rc::Rc;

use glow::{INVALID_VALUE, OUT_OF_MEMORY};

use crate::copies;
use crate::gpu::{Gpu, Recorder, Use};
use crate::vertices::{Conversion, Converted};

/// How many buffers of an object wait to be used again. Pages that send new data in every frame
/// take turns between two.
const SPARES: usize = 2;

pub type SharedBuffer = Rc<RefCell<Buffer>>;

#[derive(Default)]
pub struct Buffer {
    /// `None` as long as the buffer is empty.
    pub gpu: Option<wgpu::Buffer>,
    /// Changes with `gpu`.
    pub id: u64,
    /// The size that the page asked for.
    pub size: u64,
    pub usage: u32,
    pub in_use: Use,
    /// Counts changes of the contents.
    pub version: u64,
    /// The batch in which `gpu` was last given up for one of these.
    spares: Vec<(wgpu::Buffer, u64, u64)>,
    /// A copy in main memory, kept once the data had to be read back.
    copy: Option<Vec<u8>>,
    wants_copy: bool,
    /// The batch in which `copy` was last needed.
    copy_used: u64,
    /// The same data in forms that the graphics card can read.
    pub converted: Vec<(Conversion, u64, Converted)>,
}

impl Buffer {
    fn touch(&mut self) {
        self.version += 1;
    }

    /// glBufferData. `data` of `None` gives zeros.
    pub fn set(
        &mut self,
        recorder: &mut Recorder,
        data: &[u8],
        usage: u32,
        next_id: &mut u64,
    ) -> Result<(), u32> {
        let gpu = recorder.gpu().clone();
        let size = data.len() as u64;
        if size > gpu.limits.max_buffer_size {
            return Err(OUT_OF_MEMORY);
        }
        self.touch();
        self.usage = usage;
        self.size = size;
        self.copy = (self.wants_copy).then(|| data.to_vec());
        // Shaders may read whole words, and uniform blocks end at 16 bytes.
        let space = size.next_multiple_of(16);
        let fits = self.gpu.as_ref().is_some_and(|gpu| gpu.size() == space);
        if !fits || recorder.used_in_main(&self.in_use) {
            // What is used now stays as it is, and the page's new data goes elsewhere.
            if let Some(old) = self.gpu.take() {
                self.spares.push((old, self.id, recorder.batch()));
            }
            self.in_use = Use::default();
            if size == 0 {
                self.spares.clear();
                return Ok(());
            }
            let batch = recorder.batch();
            let spare = self
                .spares
                .iter()
                .position(|(spare, _, used)| spare.size() == space && *used < batch);
            if let Some(at) = spare {
                let (buffer, id, _) = self.spares.swap_remove(at);
                self.gpu = Some(buffer);
                self.id = id;
            } else {
                self.spares.retain(|(spare, _, _)| spare.size() == space);
                if self.spares.len() > SPARES {
                    self.spares.remove(0);
                }
                self.gpu = Some(create(&gpu, space));
                *next_id += 1;
                self.id = *next_id;
            }
        }
        self.write(recorder, 0, data);
        Ok(())
    }

    /// Any place, any length. The caller has checked that it is inside.
    fn write(&mut self, recorder: &mut Recorder, offset: u64, data: &[u8]) {
        let Some(gpu) = &self.gpu else { return };
        let end = offset + data.len() as u64;
        if offset.is_multiple_of(4) && data.len().is_multiple_of(4) {
            recorder.write_buffer(gpu, &self.in_use, offset, data);
            return;
        }
        let start = offset & !3;
        let words = (end.next_multiple_of(4) - start) as usize;
        let head = (offset - start) as usize;
        // The bytes around it that belong to the same words.
        let mut all = if head == 0 && end >= self.size {
            vec![0; words]
        } else {
            copies::read_buffer(recorder, gpu, start, words as u64)
                .unwrap_or_else(|| vec![0; words])
        };
        all[head..head + data.len()].copy_from_slice(data);
        recorder.write_buffer(gpu, &self.in_use, start, &all);
    }

    pub fn set_part(
        &mut self,
        recorder: &mut Recorder,
        offset: u64,
        data: &[u8],
    ) -> Result<(), u32> {
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|end| *end <= self.size)
            .ok_or(INVALID_VALUE)?;
        if data.is_empty() {
            return Ok(());
        }
        self.touch();
        if let Some(copy) = &mut self.copy {
            copy[offset as usize..end as usize].copy_from_slice(data);
        }
        self.write(recorder, offset, data);
        Ok(())
    }

    /// Notes that commands have changed the contents on the graphics card.
    pub fn changed_there(&mut self) {
        self.touch();
        self.copy = None;
    }

    /// The contents. Waits for the graphics card the first time.
    pub fn bytes(&mut self, recorder: &mut Recorder) -> &[u8] {
        self.copy_used = recorder.batch();
        if self.copy.is_none() {
            self.wants_copy = true;
            self.copy = self
                .gpu
                .as_ref()
                .and_then(|gpu| copies::read_buffer(recorder, gpu, 0, self.size));
        }
        self.copy.as_deref().unwrap_or_default()
    }

    /// Lets go of what was not needed since this batch.
    pub fn tidy(&mut self, before: u64) {
        self.spares.retain(|(_, _, used)| *used >= before);
        if self.copy_used < before {
            self.copy = None;
            self.wants_copy = false;
        }
    }
}

pub fn create(gpu: &Gpu, size: u64) -> wgpu::Buffer {
    let mut usage = wgpu::BufferUsages::COPY_SRC
        | wgpu::BufferUsages::COPY_DST
        | wgpu::BufferUsages::VERTEX
        | wgpu::BufferUsages::INDEX
        | wgpu::BufferUsages::UNIFORM;
    if gpu
        .features
        .contains(wgpu::Features::VERTEX_WRITABLE_STORAGE)
    {
        usage |= wgpu::BufferUsages::STORAGE;
    }
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage,
        mapped_at_creation: false,
    })
}
