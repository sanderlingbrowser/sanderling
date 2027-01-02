//! OpenGL for a process that has no windows.

#[cfg_attr(target_os = "linux", path = "egl.rs")]
#[cfg_attr(target_os = "macos", path = "cgl.rs")]
#[cfg_attr(windows, path = "wgl.rs")]
mod platform;

pub use platform::Context;

/// Compiled shaders, by what they were made from.
pub type Known = std::collections::HashMap<Box<[u8]>, Box<[u8]>>;

/// Hears about compiled shaders that are worth keeping.
pub type Tell = Box<dyn Fn(&[u8], &[u8]) + Send>;

/// A canvas for this context, with pictures on the graphics card that it uses.
pub fn canvas(context: &Context, exporters: Vec<crate::Exporter>) -> Result<crate::Canvas, String> {
    let load = |name: &str| context.load(name);
    // SAFETY: the context is current.
    let gl = unsafe { glow::Context::from_loader_function(load) };
    crate::Canvas::new(std::sync::Arc::new(gl), &load, exporters)
}

/// Opens pictures for this context.
pub fn importer(context: &Context) -> crate::Importer {
    let load = |name: &str| context.load(name);
    // SAFETY: the context is current.
    let gl = unsafe { glow::Context::from_loader_function(load) };
    crate::Importer::new(std::sync::Arc::new(gl), &load)
}

/// All graphics cards that there are for Vulkan. This takes a while, and can be done on any thread.
pub fn exporters() -> Vec<crate::Exporter> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = crate::BACKEND;
    let instance = wgpu::Instance::new(descriptor);
    let adapters = pollster::block_on(instance.enumerate_adapters(crate::BACKEND));
    let opened = adapters.into_iter().filter_map(|adapter| {
        // It only has to make pictures.
        let opened = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pages"),
            required_limits: adapter.limits(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }));
        let (device, queue) = opened.inspect_err(|error| log::warn!("{error}")).ok()?;
        device.on_uncaptured_error(std::sync::Arc::new(|error| log::error!("Pictures: {error}")));
        Some(crate::Exporter::new(&device, &queue))
    });
    opened.collect()
}
