import Foundation
import Metal

let device = MTLCreateSystemDefaultDevice()!
let queue = device.makeCommandQueue()!
let w = 3024, h = 1964, bytes = w*h*4
let mode = CommandLine.arguments[1]
let rounds = Int(CommandLine.arguments[2])!
func texture(_ storage: MTLStorageMode) -> MTLTexture {
    let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
    d.storageMode = storage; d.usage = [.renderTarget, .shaderRead]
    return device.makeTexture(descriptor: d)!
}
let source = texture(mode == "private" ? .private : .shared)
let dest = texture(.private)
let initCommand = queue.makeCommandBuffer()!
let pass = MTLRenderPassDescriptor()
pass.colorAttachments[0].texture = source
pass.colorAttachments[0].loadAction = .clear
pass.colorAttachments[0].storeAction = .store
pass.colorAttachments[0].clearColor = MTLClearColor(red: 0.2, green: 0.3, blue: 0.7, alpha: 1)
let render = initCommand.makeRenderCommandEncoder(descriptor: pass)!
render.endEncoding();initCommand.commit();initCommand.waitUntilCompleted()
precondition(initCommand.status == .completed)
if ProcessInfo.processInfo.environment["DOT_TEXTURE_ENTROPY"] == "random" {
    let staging = texture(.shared)
    var seed:UInt32 = 1
    var pixels = [UInt32](); pixels.reserveCapacity(w*h)
    for _ in 0..<(w*h) {seed ^= seed << 13;seed ^= seed >> 17;seed ^= seed << 5;pixels.append(seed | 0xff000000)}
    pixels.withUnsafeBytes {staging.replace(region:MTLRegionMake2D(0,0,w,h),mipmapLevel:0,withBytes:$0.baseAddress!,bytesPerRow:w*4)}
    let cb=queue.makeCommandBuffer()!;let enc=cb.makeBlitCommandEncoder()!
    enc.copy(from:staging,sourceSlice:0,sourceLevel:0,sourceOrigin:MTLOrigin(x:0,y:0,z:0),sourceSize:MTLSize(width:w,height:h,depth:1),to:source,destinationSlice:0,destinationLevel:0,destinationOrigin:MTLOrigin(x:0,y:0,z:0))
    enc.endEncoding();cb.commit();cb.waitUntilCompleted();precondition(cb.status == .completed)
}

var cpu = [Double](), gpu = [Double]()
for i in 0..<(rounds + 12) {
    autoreleasepool {
        let start = DispatchTime.now().uptimeNanoseconds
        let cb = queue.makeCommandBuffer()!
        let encoder = cb.makeBlitCommandEncoder()!
        encoder.copy(from: source, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(x:0,y:0,z:0), sourceSize: MTLSize(width:w,height:h,depth:1), to: dest, destinationSlice:0, destinationLevel:0,destinationOrigin: MTLOrigin(x:0,y:0,z:0))
        encoder.endEncoding(); cb.commit()
        let dt = Double(DispatchTime.now().uptimeNanoseconds-start)
        cb.waitUntilCompleted()
        precondition(cb.status == .completed && cb.gpuEndTime > cb.gpuStartTime)
        if i >= 12 {cpu.append(dt);gpu.append((cb.gpuEndTime-cb.gpuStartTime)*1e9)}
    }
}
func spread(_ v:[Double])->[Int] { let a=v.sorted(); return [Int(a[a.count/2]),Int(a[a.count*95/100]),Int(a[a.count*99/100])] }
print("mode=\(mode) w=\(w) h=\(h) bytes=\(bytes) n=\(rounds) cpu_ns=\(spread(cpu)) gpu_ns=\(spread(gpu))")
