import Foundation
import Metal

let device=MTLCreateSystemDefaultDevice()!
let queue=device.makeCommandQueue()!
let w=3024,h=1964
let rounds=Int(CommandLine.arguments[1])!
func tex(_ usage: MTLTextureUsage) -> MTLTexture {
    let d=MTLTextureDescriptor.texture2DDescriptor(pixelFormat:.bgra8Unorm,width:w,height:h,mipmapped:false)
    d.storageMode = .private
    d.usage=usage
    return device.makeTexture(descriptor:d)!
}
let source=tex([.renderTarget,.shaderRead]),dest=tex(.renderTarget)
let initpass=MTLRenderPassDescriptor()
initpass.colorAttachments[0].texture=source
initpass.colorAttachments[0].loadAction = .clear
initpass.colorAttachments[0].storeAction = .store
initpass.colorAttachments[0].clearColor=MTLClearColor(red:0.2,green:0.3,blue:0.7,alpha:1)
let initial=queue.makeCommandBuffer()!
initial.makeRenderCommandEncoder(descriptor:initpass)!.endEncoding()
initial.commit();initial.waitUntilCompleted();precondition(initial.status == .completed)
if ProcessInfo.processInfo.environment["DOT_TEXTURE_ENTROPY"] == "random" {
    let d=MTLTextureDescriptor.texture2DDescriptor(pixelFormat:.bgra8Unorm,width:w,height:h,mipmapped:false)
    d.storageMode = .shared
    let staging=device.makeTexture(descriptor:d)!
    var seed:UInt32=1
    var pixels=[UInt32]();pixels.reserveCapacity(w*h)
    for _ in 0..<(w*h){seed ^= seed << 13;seed ^= seed >> 17;seed ^= seed << 5;pixels.append(seed | 0xff000000)}
    pixels.withUnsafeBytes{staging.replace(region:MTLRegionMake2D(0,0,w,h),mipmapLevel:0,withBytes:$0.baseAddress!,bytesPerRow:w*4)}
    let cb=queue.makeCommandBuffer()!;let enc=cb.makeBlitCommandEncoder()!
    enc.copy(from:staging,sourceSlice:0,sourceLevel:0,sourceOrigin:MTLOrigin(x:0,y:0,z:0),sourceSize:MTLSize(width:w,height:h,depth:1),to:source,destinationSlice:0,destinationLevel:0,destinationOrigin:MTLOrigin(x:0,y:0,z:0))
    enc.endEncoding();cb.commit();cb.waitUntilCompleted();precondition(cb.status == .completed)
}

let shaders="""
#include <metal_stdlib>
using namespace metal;
vertex float4 fullscreen(uint v [[vertex_id]]) {
    float2 pos = float2(v == 1 ? 3.0 : -1.0, v == 2 ? 3.0 : -1.0);
    return float4(pos, 0.0, 1.0);
}
fragment half4 copy_pixel(float4 pos [[position]], texture2d<half, access::read> src [[texture(0)]]) {
    return src.read(uint2(pos.xy));
}
"""
let lib=try device.makeLibrary(source:shaders,options:nil)
let p=MTLRenderPipelineDescriptor()
p.vertexFunction=lib.makeFunction(name:"fullscreen")
p.fragmentFunction=lib.makeFunction(name:"copy_pixel")
p.colorAttachments[0].pixelFormat = .bgra8Unorm
let pipeline=try device.makeRenderPipelineState(descriptor:p)
let pass=MTLRenderPassDescriptor()
pass.colorAttachments[0].texture=dest
pass.colorAttachments[0].loadAction = .dontCare
pass.colorAttachments[0].storeAction = .store
var cpu=[Double](),gpu=[Double]()
for i in 0..<(rounds+12) {
    autoreleasepool {
        let start=DispatchTime.now().uptimeNanoseconds
        let cb=queue.makeCommandBuffer()!
        let e=cb.makeRenderCommandEncoder(descriptor:pass)!
        e.setRenderPipelineState(pipeline)
        e.setFragmentTexture(source,index:0)
        e.drawPrimitives(type:.triangle,vertexStart:0,vertexCount:3)
        e.endEncoding()
        cb.commit()
        let time=Double(DispatchTime.now().uptimeNanoseconds-start)
        cb.waitUntilCompleted()
        precondition(cb.status == .completed && cb.gpuEndTime>cb.gpuStartTime)
        if i>=12 {cpu.append(time);gpu.append((cb.gpuEndTime-cb.gpuStartTime)*1e9)}
    }
}
func spread(_ v:[Double])->[Int]{let a=v.sorted();return [Int(a[a.count/2]),Int(a[a.count*95/100]),Int(a[a.count*99/100])]}
print("mode=sample-quad w=\(w) h=\(h) n=\(rounds) cpu_ns=\(spread(cpu)) gpu_ns=\(spread(gpu))")
