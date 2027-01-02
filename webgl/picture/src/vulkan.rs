//! Textures of wgpu whose memory other graphics libraries can open.

use ash::vk;
use wgpu::hal;
use wgpu::hal::api::Vulkan;

#[cfg(unix)]
pub type Handle = std::os::fd::OwnedFd;
#[cfg(windows)]
pub type Handle = std::os::windows::io::OwnedHandle;

#[cfg(unix)]
const HANDLE_TYPE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
#[cfg(windows)]
const HANDLE_TYPE: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::OPAQUE_WIN32;

const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// Must agree with [`crate::chain::USAGES`].
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::TRANSFER_SRC.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw()
        | vk::ImageUsageFlags::SAMPLED.as_raw()
        | vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw(),
);

/// The memory of a texture, for [`crate::Importer`].
pub struct Export {
    pub handle: Handle,
    pub bytes: u64,
    /// The memory belongs to this one image, which the importer has to say as well.
    pub dedicated: bool,
}

/// Opaque handles only work between the same driver on the same graphics card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub device: [u8; vk::UUID_SIZE],
    pub driver: [u8; vk::UUID_SIZE],
}

/// Memory on its way to another process, with all that is needed to open it there.
pub struct Passport {
    pub handle: Handle,
    pub bytes: u64,
    pub dedicated: bool,
    pub device: [u8; vk::UUID_SIZE],
    pub driver: [u8; vk::UUID_SIZE],
}

impl Passport {
    /// None if there is no more room for open files.
    pub fn new(export: &Export, identity: Identity) -> Option<Self> {
        Some(Self {
            handle: export.handle.try_clone().ok()?,
            bytes: export.bytes,
            dedicated: export.dedicated,
            device: identity.device,
            driver: identity.driver,
        })
    }

    pub fn open(self) -> Option<(Export, Identity)> {
        let Self {
            handle,
            bytes,
            dedicated,
            device,
            driver,
        } = self;
        let export = Export {
            handle,
            bytes,
            dedicated,
        };
        Some((export, Identity { device, driver }))
    }
}

/// Which graphics card this is, if its memory can be exported.
pub fn identity(device: &wgpu::Device) -> Option<Identity> {
    // SAFETY: the raw handles are only used while `device` is borrowed.
    let device = unsafe { device.as_hal::<Vulkan>() }?;
    #[cfg(unix)]
    let needed = ash::khr::external_memory_fd::NAME;
    #[cfg(windows)]
    let needed = ash::khr::external_memory_win32::NAME;
    let shared = device.shared_instance();
    if !device.enabled_device_extensions().contains(&needed)
        || shared.instance_api_version() < vk::API_VERSION_1_1
    {
        return None;
    }
    let instance = shared.raw_instance();
    let physical = device.raw_physical_device();
    // SAFETY: Vulkan 1.1 has these functions, and the chains of structures are well formed.
    unsafe {
        if instance
            .get_physical_device_properties(physical)
            .api_version
            < vk::API_VERSION_1_1
        {
            return None;
        }
        let mut ids = vk::PhysicalDeviceIDProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
        instance.get_physical_device_properties2(physical, &mut properties);

        let mut external =
            vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(HANDLE_TYPE);
        let query = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(FORMAT)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(USAGE)
            .push_next(&mut external);
        let mut external = vk::ExternalImageFormatProperties::default();
        let mut answer = vk::ImageFormatProperties2::default().push_next(&mut external);
        instance
            .get_physical_device_image_format_properties2(physical, &query, &mut answer)
            .ok()?;
        external
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            .then_some(Identity {
                device: ids.device_uuid,
                driver: ids.driver_uuid,
            })
    }
}

pub fn is_out_of_memory(error: &vk::Result) -> bool {
    matches!(
        *error,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
    )
}

/// Makes a texture that can be opened elsewhere. `descriptor` has to describe a plain picture in
/// [`FORMAT`] with [`crate::chain::USAGES`]. With `Bgra8Unorm` the image still has [`FORMAT`], and only
/// commands that copy bytes may use the texture: Vulkan lets them mix formats of the same size.
pub fn create(
    device: &wgpu::Device,
    descriptor: &wgpu::TextureDescriptor,
) -> Result<(wgpu::Texture, Export), vk::Result> {
    let (texture, export) = {
        // SAFETY: nothing here destroys or outlives the device.
        let hal_device =
            unsafe { device.as_hal::<Vulkan>() }.ok_or(vk::Result::ERROR_DEVICE_LOST)?;
        let (image, memory, export) = unsafe { create_image(&hal_device, descriptor.size)? };
        let hal_descriptor = hal::TextureDescriptor {
            label: descriptor.label,
            size: descriptor.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: descriptor.format,
            usage: wgpu::TextureUses::COPY_SRC
                | wgpu::TextureUses::COPY_DST
                | wgpu::TextureUses::RESOURCE
                | wgpu::TextureUses::COLOR_TARGET,
            memory_flags: hal::MemoryFlags::empty(),
            texture_binding_view_dimension: None,
            view_formats: Vec::new(),
        };
        // SAFETY: the image was made as described. wgpu destroys it and frees its memory once
        // nothing uses it any more.
        let texture = unsafe {
            hal_device.texture_from_raw(
                image,
                &hal_descriptor,
                None,
                hal::vulkan::TextureMemory::Dedicated(memory),
            )
        };
        (texture, export)
    };
    // SAFETY: the texture is from this device and nothing has used it yet.
    let texture = unsafe {
        device.create_texture_from_hal::<Vulkan>(
            texture,
            descriptor,
            wgpu::TextureUses::UNINITIALIZED,
            false,
        )
    };
    Ok((texture, export))
}

unsafe fn create_image(
    hal_device: &hal::vulkan::Device,
    size: wgpu::Extent3d,
) -> Result<(vk::Image, vk::DeviceMemory, Export), vk::Result> {
    let device = hal_device.raw_device();
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE_TYPE);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(FORMAT)
        .extent(vk::Extent3D {
            width: size.width,
            height: size.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(USAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external);
    let image = unsafe { device.create_image(&info, None)? };
    match unsafe { allocate(hal_device, image) } {
        Ok((memory, export)) => Ok((image, memory, export)),
        Err(error) => {
            unsafe { device.destroy_image(image, None) };
            Err(error)
        }
    }
}

unsafe fn allocate(
    hal_device: &hal::vulkan::Device,
    image: vk::Image,
) -> Result<(vk::DeviceMemory, Export), vk::Result> {
    let device = hal_device.raw_device();
    let instance = hal_device.shared_instance().raw_instance();
    let mut wishes = vk::MemoryDedicatedRequirements::default();
    let mut requirements = vk::MemoryRequirements2::default().push_next(&mut wishes);
    let memory_types = unsafe {
        device.get_image_memory_requirements2(
            &vk::ImageMemoryRequirementsInfo2::default().image(image),
            &mut requirements,
        );
        instance.get_physical_device_memory_properties(hal_device.raw_physical_device())
    };
    let needs = requirements.memory_requirements;
    let dedicated = wishes.requires_dedicated_allocation == vk::TRUE
        || wishes.prefers_dedicated_allocation == vk::TRUE;

    let suits = |flags: vk::MemoryPropertyFlags| {
        let types = memory_types.memory_types_as_slice();
        (0u32..).zip(types).find_map(|(index, memory_type)| {
            (needs.memory_type_bits & (1 << index) != 0
                && memory_type.property_flags.contains(flags))
            .then_some(index)
        })
    };
    let memory_type = suits(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| suits(vk::MemoryPropertyFlags::empty()))
        .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;

    let mut for_export = vk::ExportMemoryAllocateInfo::default().handle_types(HANDLE_TYPE);
    let mut for_image = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let mut info = vk::MemoryAllocateInfo::default()
        .allocation_size(needs.size)
        .memory_type_index(memory_type)
        .push_next(&mut for_export);
    if dedicated {
        info = info.push_next(&mut for_image);
    }
    let memory = unsafe { device.allocate_memory(&info, None)? };
    let handle = unsafe {
        device
            .bind_image_memory(image, memory, 0)
            .and_then(|()| export(instance, device, memory))
    };
    match handle {
        Ok(handle) => Ok((
            memory,
            Export {
                handle,
                bytes: needs.size,
                dedicated,
            },
        )),
        Err(error) => {
            unsafe { device.free_memory(memory, None) };
            Err(error)
        }
    }
}

#[cfg(unix)]
unsafe fn export(
    instance: &ash::Instance,
    device: &ash::Device,
    memory: vk::DeviceMemory,
) -> Result<Handle, vk::Result> {
    use std::os::fd::FromRawFd;
    let info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(HANDLE_TYPE);
    // SAFETY: `identity` has checked for the extension, and the descriptor is ours to close.
    unsafe {
        let descriptor =
            ash::khr::external_memory_fd::Device::new(instance, device).get_memory_fd(&info)?;
        Ok(Handle::from_raw_fd(descriptor))
    }
}

#[cfg(windows)]
unsafe fn export(
    instance: &ash::Instance,
    device: &ash::Device,
    memory: vk::DeviceMemory,
) -> Result<Handle, vk::Result> {
    use std::os::windows::io::FromRawHandle;
    let info = vk::MemoryGetWin32HandleInfoKHR::default()
        .memory(memory)
        .handle_type(HANDLE_TYPE);
    // SAFETY: `identity` has checked for the extension, and the handle is ours to close.
    unsafe {
        let handle = ash::khr::external_memory_win32::Device::new(instance, device)
            .get_memory_win32_handle(&info)?;
        Ok(Handle::from_raw_handle(handle as _))
    }
}

/// Commands that hand a finished picture to other libraries. OpenGL expects the layout GENERAL if
/// no semaphore tells it anything else, and passing the picture on makes drivers undo whatever
/// compression only they understand. Nobody has to take it back: before Vulkan draws into the
/// picture again its contents do not matter.
pub fn release(device: &wgpu::Device, texture: &wgpu::Texture) -> [wgpu::CommandBuffer; 2] {
    // wgpu has to know the layout that the picture is in, so it makes the change itself.
    // Storage is the use that it keeps in GENERAL.
    let mut layout = device.create_command_encoder(&Default::default());
    layout.transition_resources(
        std::iter::empty(),
        std::iter::once(wgpu::TextureTransition {
            texture,
            selector: None,
            state: wgpu::TextureUses::STORAGE_READ_WRITE,
        }),
    );

    let mut owner = device.create_command_encoder(&Default::default());
    // SAFETY: only a barrier is recorded, which leaves everything that wgpu knows as it is.
    unsafe {
        let raw = device.as_hal::<Vulkan>().map(|device| {
            let family = device.queue_family_index();
            (device.raw_device().clone(), family)
        });
        let image = texture
            .as_hal::<Vulkan>()
            .map(|texture| texture.raw_handle());
        if let (Some((device, family)), Some(image)) = (raw, image) {
            let barrier = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            owner.as_hal_mut::<Vulkan, _, _>(|encoder| {
                if let Some(encoder) = encoder {
                    device.cmd_pipeline_barrier(
                        encoder.raw_handle(),
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier],
                    );
                }
            });
        }
    }
    [layout.finish(), owner.finish()]
}
