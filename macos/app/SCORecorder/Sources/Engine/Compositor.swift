import CoreImage
import CoreVideo
import AppKit

/// Frame compositor — CIContext (GPU-backed on Metal-capable devices,
/// CPU path on weak iGPU). Draws: source scale+crop, camera overlay
/// (shape/pos/size/radius/mirror/border), branding banners
/// (ReserveSpace | Overlay), compositor-drawn mouse FX (later).
final class Compositor {

    struct OverlaySpec {
        enum Shape { case rect, circle, rounded }
        /// Nine-slot placement grid — used when `rect` is nil.
        enum Position: Int, CaseIterable {
            case topLeft, top, topRight
            case left, center, right
            case bottomLeft, bottom, bottomRight
        }
        var shape: Shape = .rect
        /// Normalized rect in output space; nil = preset placement grid.
        var rect: CGRect?
        var position: Position = .bottomRight
        var sizeFrac: CGFloat = 0.25
        var margin: CGFloat = 16
        var cornerRadius: CGFloat = 0
        var mirror = false
    }

    struct Banner {
        var image: CIImage
        var opacity: CGFloat
        var heightPx: CGFloat?   // nil = aspect-fit to width
        var keepAspect = true
        var align: Int           // -1 left, 0 center, 1 right
    }

    private let context: CIContext
    private let pool: CVPixelBufferPool
    let outW: Int
    let outH: Int
    var overlay: OverlaySpec?
    var header: Banner?
    var footer: Banner?
    /// ReserveSpace splits bands; Overlay pins over content edges.
    var bannerLayoutReserveSpace = true

    init(width: Int, height: Int) {
        outW = width
        outH = height
        context = CIContext()
        let attrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String:
                kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:] as CFDictionary,
        ]
        var p: CVPixelBufferPool?
        CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attrs as CFDictionary, &p)
        pool = p!
    }

    /// Load a banner image once (PREPARING) — V3: missing/corrupt file
    /// is a hard error, never silently disabled.
    static func loadBanner(path: String, opacityPct: Int, heightPx: Int?,
                           keepAspect: Bool, align: Int) throws -> Banner {
        guard let img = CIImage(contentsOf: URL(fileURLWithPath: path)) else {
            throw NSError(domain: "sco", code: 1,
                          userInfo: [NSLocalizedDescriptionKey:
                                     "banner not decodable: \(path)"])
        }
        return Banner(image: img, opacity: CGFloat(opacityPct) / 100.0,
                      heightPx: heightPx.map { CGFloat($0) },
                      keepAspect: keepAspect, align: align)
    }

    /// Produce one output frame — source at outW×outH, then banners,
    /// then camera overlay.
    func composite(source pb: CVPixelBuffer,
                   camera: CIImage?) -> CVPixelBuffer? {
        var dst: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(
            kCFAllocatorDefault, pool, &dst) == kCVReturnSuccess,
            let out = dst else { return nil }

        var frame = CIImage(cvPixelBuffer: pb)

        // Scale source to output dims (letterbox inside banner bands
        // when ReserveSpace + banners present).
        var contentRect = CGRect(x: 0, y: 0,
                                 width: outW, height: outH)
        if bannerLayoutReserveSpace {
            if let h = header {
                contentRect.origin.y += bannerHeight(h)
                contentRect.size.height -= bannerHeight(h)
            }
            if let f = footer {
                contentRect.size.height -= bannerHeight(f)
            }
        }
        let srcExtent = frame.extent
        let sx = contentRect.width / srcExtent.width
        let sy = contentRect.height / srcExtent.height
        let s = min(sx, sy)  // aspect-fit
        let dw = srcExtent.width * s
        let dh = srcExtent.height * s
        frame = frame
            .transformed(by: CGAffineTransform(scaleX: s, y: s))
            .transformed(by: CGAffineTransform(
                translationX: contentRect.origin.x + (contentRect.width - dw) / 2
                    - srcExtent.origin.x * s,
                y: contentRect.origin.y + (contentRect.height - dh) / 2
                    - srcExtent.origin.y * s))

        var canvas = frame.cropped(to: CGRect(x: 0, y: 0,
                                              width: outW, height: outH))

        if let h = header { canvas = drawBanner(h, top: true, over: canvas) }
        if let f = footer { canvas = drawBanner(f, top: false, over: canvas) }

        if let cam = camera, let ov = overlay {
            canvas = drawOverlay(cam, spec: ov, over: canvas)
        }

        context.render(canvas, to: out,
                       bounds: CGRect(x: 0, y: 0, width: outW, height: outH),
                       colorSpace: CGColorSpaceCreateDeviceRGB())
        return out
    }

    private func bannerHeight(_ b: Banner) -> CGFloat {
        if let h = b.heightPx { return h }
        let s = CGFloat(outW) / b.image.extent.width
        return b.image.extent.height * s
    }

    private func drawBanner(_ b: Banner, top: Bool,
                            over base: CIImage) -> CIImage {
        let h = bannerHeight(b)
        let s = b.keepAspect ? min(h / b.image.extent.height,
                                   CGFloat(outW) / b.image.extent.width)
                           : h / b.image.extent.height
        var img = b.image.transformed(by: CGAffineTransform(scaleX: s, y: s))
        let w = img.extent.width
        let x: CGFloat
        switch b.align {
        case -1: x = 0
        case 1: x = CGFloat(outW) - w
        default: x = (CGFloat(outW) - w) / 2
        }
        let y = top ? CGFloat(outH) - h : 0
        img = img.transformed(by: CGAffineTransform(translationX: x, y: y))
            .cropped(to: CGRect(x: 0, y: 0, width: outW, height: outH))
        if b.opacity < 1 {
            img = img.applyingFilter("CIColorMatrix", parameters: [
                "inputAVector": CIVector(x: 0, y: 0, z: 0, w: b.opacity),
            ])
        }
        return img.composited(over: base)
    }

    private func drawOverlay(_ cam: CIImage, spec: OverlaySpec,
                             over base: CIImage) -> CIImage {
        let ow = CGFloat(outW) * spec.sizeFrac
        let camExtent = cam.extent
        let sy = spec.rect == nil ? ow / camExtent.width
                                  : spec.rect!.width / camExtent.width
        let oh = camExtent.height * sy
        let rect = spec.rect ?? {
            let W = CGFloat(outW), H = CGFloat(outH), m = spec.margin
            let x: CGFloat = switch spec.position {
            case .topLeft, .left, .bottomLeft: m
            case .top, .center, .bottom: (W - ow) / 2
            case .topRight, .right, .bottomRight: W - ow - m
            }
            // Output space is bottom-left origin (CoreImage).
            let y: CGFloat = switch spec.position {
            case .topLeft, .top, .topRight: H - oh - m
            case .left, .center, .right: (H - oh) / 2
            case .bottomLeft, .bottom, .bottomRight: m
            }
            return CGRect(x: x, y: y, width: ow, height: oh)
        }()
        let ox = spec.rect == nil ? rect.minX : rect.minX * CGFloat(outW)
        let oy = spec.rect == nil ? rect.minY : (1 - rect.minY) * CGFloat(outH) - oh
        let rw = spec.rect == nil ? ow : rect.width * CGFloat(outW)
        let rh = spec.rect == nil ? oh : rect.height * CGFloat(outH)

        var img = cam.transformed(by: CGAffineTransform(
            scaleX: rw / camExtent.width, y: rh / camExtent.height))
        if spec.mirror {
            img = img.transformed(by: CGAffineTransform(
                translationX: rw, y: 0).scaledBy(x: -1, y: 1))
        }
        img = img.transformed(by: CGAffineTransform(
            translationX: ox - img.extent.minX, y: oy - img.extent.minY))
        img = img.cropped(to: CGRect(x: ox, y: oy, width: rw, height: rh))

        if let mask = shapeMask(spec: spec, w: rw, h: rh,
                                at: CGPoint(x: ox, y: oy)) {
            img = img.applyingFilter("CIBlendWithMask", parameters: [
                kCIInputBackgroundImageKey: CIImage.empty(),
                kCIInputMaskImageKey: mask,
            ])
        }
        return img.composited(over: base)
    }

    private func shapeMask(spec: OverlaySpec, w: CGFloat, h: CGFloat,
                           at origin: CGPoint) -> CIImage? {
        guard spec.shape != .rect || spec.cornerRadius > 0 else { return nil }
        let path: CGPath
        switch spec.shape {
        case .rect, .rounded:
            let r = spec.shape == .rounded ? max(spec.cornerRadius, 12)
                                         : spec.cornerRadius
            path = CGPath(roundedRect: CGRect(x: 0, y: 0, width: w, height: h),
                          cornerWidth: r, cornerHeight: r, transform: nil)
        case .circle:
            let d = min(w, h)
            path = CGPath(ellipseIn: CGRect(x: 0, y: 0, width: d, height: d),
                          transform: nil)
        }
        let cs = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil, width: Int(w), height: Int(h),
            bitsPerComponent: 8, bytesPerRow: 0, space: cs,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        ctx.setFillColor(NSColor.white.cgColor)
        ctx.addPath(path)
        ctx.fillPath()
        guard let cg = ctx.makeImage() else { return nil }
        return CIImage(cgImage: cg)
            .transformed(by: CGAffineTransform(
                translationX: origin.x, y: origin.y))
    }
}
