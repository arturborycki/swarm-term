// Draws the app's icon: Swarm's honeycomb, to the edges, since iOS cuts the corners itself.
// Usage: swift scripts/icon.swift Swarm/Assets.xcassets/AppIcon.appiconset/icon.png
import AppKit

let size = 1024.0
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let c = CGContext(data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0, space: space,
                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
func color(_ hex: Int) -> CGColor {
    CGColor(colorSpace: space, components: [CGFloat(hex >> 16 & 255) / 255, CGFloat(hex >> 8 & 255) / 255, CGFloat(hex & 255) / 255, 1])!
}
func gradient(_ top: Int, _ bottom: Int) -> CGGradient {
    CGGradient(colorsSpace: space, colors: [color(top), color(bottom)] as CFArray, locations: [0, 1])!
}
c.drawLinearGradient(gradient(0x1D2231, 0x12141C), start: CGPoint(x: 0, y: size), end: .zero, options: [])

let r = 142.0, gap = 1.1
func hexagon(_ x: Double, _ y: Double, _ r: Double) -> CGPath {
    let p = CGMutablePath()
    p.addLines(between: (0..<6).map { i in
        let a = Double.pi / 6 + Double(i) * .pi / 3
        return CGPoint(x: x + r * cos(a), y: y + r * sin(a))
    })
    p.closeSubpath()
    return p
}
let w = r * 3.0.squareRoot() * gap, h = r * 1.5 * gap, mid = size / 2
// Around the middle one: filled or only an outline, as on the Mac.
for (dx, dy, fill) in [(-0.5, 1.0, 0x2C3F66), (0.5, 1, 0), (-1, 0, 0), (1, 0, 0x2C3F66), (-0.5, -1, 0x4F76BB), (0.5, -1, 0)] {
    let at = (mid + dx * w, mid + dy * h)
    if fill != 0 {
        c.addPath(hexagon(at.0, at.1, r))
        c.setFillColor(color(fill))
        c.fillPath()
    } else {
        c.addPath(hexagon(at.0, at.1, r - 10))
        c.setStrokeColor(color(0x40547F))
        c.setLineWidth(20)
        c.setLineJoin(.round)
        c.strokePath()
    }
}
c.saveGState()
c.addPath(hexagon(mid, mid, r))
c.clip()
c.drawLinearGradient(gradient(0xA3C2FF, 0x6F9FF5), start: CGPoint(x: mid, y: mid + r), end: CGPoint(x: mid, y: mid - r), options: [])
c.restoreGState()
// The prompt.
c.addLines(between: [CGPoint(x: mid - 34, y: mid + 58), CGPoint(x: mid + 36, y: mid), CGPoint(x: mid - 34, y: mid - 58)])
c.setStrokeColor(color(0x12141C))
c.setLineWidth(38)
c.setLineCap(.round)
c.setLineJoin(.round)
c.strokePath()
let png = NSBitmapImageRep(cgImage: c.makeImage()!).representation(using: .png, properties: [:])!
try! png.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
