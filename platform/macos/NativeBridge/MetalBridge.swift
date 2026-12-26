import Metal
import MetalKit

/// Compositor GPU path: source scale/crop, camera overlay (shape,
/// position, border, mirror), branding banners, mouse effects,
/// compositor cursor. CPU fallback = Core Image (tier-1).
final class MetalBridge {
    private let device: MTLDevice?
    private let commandQueue: MTLCommandQueue?

    init() {
        device = MTLCreateSystemDefaultDevice()
        commandQueue = device?.makeCommandQueue()
    }

    // TODO(P4): render pipeline states, texture cache from
    // CVPixelBuffer, overlay geometry engine.
}
