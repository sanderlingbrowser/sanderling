//! Hands pictures drawn with wgpu to OpenGL.
//!
//! One thread draws with wgpu on Vulkan, another one puts the page together with OpenGL. A
//! [`Chain`] holds up to four pictures that both can reach: Vulkan allocates the memory and
//! exports it, OpenGL imports it (`GL_EXT_memory_object`). Where that does not work, the pictures
//! are copied through main memory instead.
//!
//! On macOS wgpu draws with Metal, and the memory is an `IOSurface`, which both can open.
//!
//! The device needs `VK_KHR_external_memory_win32` or `VK_KHR_external_memory_fd`, which wgpu
//! turns on by itself wherever the driver has them.

mod chain;
mod importer;
#[cfg(target_os = "macos")]
mod io_surface;
#[cfg(not(target_os = "macos"))]
mod memory_object;
#[cfg(not(target_os = "macos"))]
mod vulkan;

/// The two sides of sharing on this system.
mod system {
    #[cfg(target_os = "macos")]
    pub use crate::io_surface::*;
    #[cfg(not(target_os = "macos"))]
    pub use crate::{memory_object::*, vulkan::*};
}

pub use chain::{Chain, Exporter, Finishing, Front};
pub use importer::{Importer, RECTANGLES};

/// What wgpu has to draw with.
pub const BACKEND: wgpu::Backends = if cfg!(target_os = "macos") {
    wgpu::Backends::METAL
} else {
    wgpu::Backends::VULKAN
};
