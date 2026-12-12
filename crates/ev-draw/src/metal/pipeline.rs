//! The render pipeline: the shader compiles from source at run time (the
//! command-line Metal compiler is not part of every machine's toolchain),
//! and the pipeline state is built once.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSString, ns_string};
use objc2_metal::{
    MTLBlendFactor, MTLCompileOptions, MTLDevice, MTLLibrary, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState,
};

use super::{Device, MetalError, PIXEL_FORMAT};

const SOURCE: &str = include_str!("shader.metal");

pub(super) type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// The quad pipeline (rectangles and glyphs) and the image pipeline.
pub(super) struct Pipelines {
    pub quad: Pipeline,
    pub image: Pipeline,
}

/// Compiles the shader once and builds both pipelines for BGRA8 targets
/// with premultiplied-alpha blending.
pub(super) fn build(device: &Device) -> Result<Pipelines, MetalError> {
    let options = MTLCompileOptions::new();
    let library = device
        .newLibraryWithSource_options_error(&NSString::from_str(SOURCE), Some(&options))
        .map_err(|e| {
            MetalError::new(format!(
                "compiling the shader: {}",
                e.localizedDescription()
            ))
        })?;
    let function = |name: &NSString| {
        library
            .newFunctionWithName(name)
            .ok_or_else(|| MetalError::new(format!("the shader has no function {name}")))
    };
    let make = |vertex: &NSString, fragment: &NSString| {
        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(Some(&*function(vertex)?));
        descriptor.setFragmentFunction(Some(&*function(fragment)?));
        state(device, &descriptor)
    };
    Ok(Pipelines {
        quad: make(ns_string!("quad_vertex"), ns_string!("quad_fragment"))?,
        image: make(ns_string!("image_vertex"), ns_string!("image_fragment"))?,
    })
}

fn state(
    device: &Device,
    descriptor: &MTLRenderPipelineDescriptor,
) -> Result<Pipeline, MetalError> {
    let attachments = descriptor.colorAttachments();
    // SAFETY: attachment 0 always exists on a pipeline descriptor.
    let color = unsafe { attachments.objectAtIndexedSubscript(0) };
    color.setPixelFormat(PIXEL_FORMAT);
    color.setBlendingEnabled(true);
    color.setSourceRGBBlendFactor(MTLBlendFactor::One);
    color.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    color.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    color.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);

    device
        .newRenderPipelineStateWithDescriptor_error(descriptor)
        .map_err(|e| {
            MetalError::new(format!(
                "building the pipeline: {}",
                e.localizedDescription()
            ))
        })
}
