//! What several tests need.
#![allow(dead_code)]

pub mod gpu;

use std::sync::Arc;

use naga::valid::{Capabilities, ValidationFlags, Validator};
use sanderling_shader::*;

/// What wgpu lets shaders use on Vulkan without asking for anything special.
const CAPABILITIES: Capabilities = Capabilities::CUBE_ARRAY_TEXTURES;

pub fn program(vertex: &str, fragment: &str, options: &LinkOptions) -> Result<Program, String> {
    let vertex = parse(Stage::Vertex, vertex).map_err(|error| format!("vertex: {error}"))?;
    let fragment =
        parse(Stage::Fragment, fragment).map_err(|error| format!("fragment: {error}"))?;
    link(&Arc::new(vertex), &Arc::new(fragment), options)
}

/// Checks a module, also whether it can be written for Metal, and returns its SPIR-V.
pub fn check(module: &naga::Module) -> Result<Vec<u32>, String> {
    let info = Validator::new(ValidationFlags::all(), CAPABILITIES)
        .validate(module)
        .map_err(|error| error.emit_to_string(""))?;
    let metal = naga::back::msl::Options {
        lang_version: (2, 4),
        fake_missing_bindings: true,
        ..Default::default()
    };
    let points = naga::back::msl::PipelineOptions {
        allow_and_force_point_size: true,
        ..Default::default()
    };
    naga::back::msl::write_string(module, &info, &metal, &points)
        .map_err(|error| format!("Metal: {error}"))?;
    naga::back::spv::write_vec(module, &info, &naga::back::spv::Options::default(), None)
        .map_err(|error| error.to_string())
}

/// Builds and checks both stages in the ways that differ most.
pub fn check_program(program: &Program) -> Result<Vec<Vec<u32>>, String> {
    let outputs = program.outputs.iter().fold(0, |mask, output| {
        mask | ((1 << output.size) - 1) << output.location
    });
    let vertex = VertexVariant {
        inputs: [InputKind::Int; 16],
        feedback: true,
        point_size: true,
    };
    let modules = [
        program.vertex_module(&VertexVariant::default())?,
        program.vertex_module(&vertex)?,
        program.fragment_module(&FragmentVariant {
            point_coord: false,
            outputs,
        })?,
        program.fragment_module(&FragmentVariant {
            point_coord: true,
            outputs: 0,
        })?,
    ];
    modules.iter().map(check).collect()
}
