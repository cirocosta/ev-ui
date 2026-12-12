//! The render pipeline: the shader compiles from source at run time (the
//! command-line Metal compiler is not part of every machine's toolchain),
//! and the pipeline state is built once.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSString, ns_string};
use objc2_metal::{
    MTLBlendFactor, MTLCompareFunction, MTLCompileOptions, MTLDepthStencilDescriptor,
    MTLDepthStencilState, MTLDevice, MTLLibrary, MTLPixelFormat, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState,
};

use super::{Device, MetalError, PIXEL_FORMAT};

const SOURCE: &str = include_str!("shader.metal");

pub(super) type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type DepthState = Retained<ProtocolObject<dyn MTLDepthStencilState>>;

pub(super) struct Pipelines {
    pub color: Blended,
    pub depth: Option<Depth>,
}

pub(super) struct Blended {
    pub quad: Pipeline,
    pub image: Pipeline,
    pub clear: Option<Pipeline>,
}

pub(super) struct Depth {
    pub opaque: Pipeline,
    pub blended: Blended,
    pub write: DepthState,
    pub read: DepthState,
}

/// Metal requires the pipeline's depth format to match the render pass,
/// including when a frame needs only color.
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
    let make = |vertex: &NSString, fragment: &NSString, depth, blend| {
        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(Some(&*function(vertex)?));
        descriptor.setFragmentFunction(Some(&*function(fragment)?));
        descriptor.setDepthAttachmentPixelFormat(depth);
        state(device, &descriptor, blend)
    };
    let blended = |depth| -> Result<Blended, MetalError> {
        Ok(Blended {
            clear: make(
                ns_string!("clear_vertex"),
                ns_string!("opaque_fragment"),
                depth,
                false,
            )
            .ok(),
            quad: make(
                ns_string!("quad_vertex"),
                ns_string!("quad_fragment"),
                depth,
                true,
            )?,
            image: make(
                ns_string!("image_vertex"),
                ns_string!("image_fragment"),
                depth,
                true,
            )?,
        })
    };
    let test = |compare, write| {
        let descriptor = MTLDepthStencilDescriptor::new();
        descriptor.setDepthCompareFunction(compare);
        descriptor.setDepthWriteEnabled(write);
        device.newDepthStencilStateWithDescriptor(&descriptor)
    };
    let depth = || {
        Some(Depth {
            write: test(MTLCompareFunction::Greater, true)?,
            read: test(MTLCompareFunction::GreaterEqual, false)?,
            opaque: make(
                ns_string!("opaque_vertex"),
                ns_string!("opaque_fragment"),
                MTLPixelFormat::Depth32Float,
                false,
            )
            .ok()?,
            blended: blended(MTLPixelFormat::Depth32Float).ok()?,
        })
    };
    Ok(Pipelines {
        color: blended(MTLPixelFormat::Invalid)?,
        depth: depth(),
    })
}

fn state(
    device: &Device,
    descriptor: &MTLRenderPipelineDescriptor,
    blend: bool,
) -> Result<Pipeline, MetalError> {
    let attachments = descriptor.colorAttachments();
    // SAFETY: attachment 0 always exists on a pipeline descriptor.
    let color = unsafe { attachments.objectAtIndexedSubscript(0) };
    color.setPixelFormat(PIXEL_FORMAT);
    color.setBlendingEnabled(blend);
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
