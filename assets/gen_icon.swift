import Foundation
import AppKit

let size = 1024
let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: size,
    pixelsHigh: size,
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
)!

NSGraphicsContext.saveGraphicsState()
let ctx = NSGraphicsContext(bitmapImageRep: rep)!
NSGraphicsContext.current = ctx
let cg = ctx.cgContext

// Flip to top-left origin matching SVG coordinates (0..1024)
cg.translateBy(x: 0, y: CGFloat(size))
cg.scaleBy(x: 1, y: -1)
cg.setShouldAntialias(true)

func color(_ hex: UInt32, alpha: CGFloat = 1.0) -> CGColor {
    let r = CGFloat((hex >> 16) & 0xFF) / 255.0
    let g = CGFloat((hex >> 8) & 0xFF) / 255.0
    let b = CGFloat(hex & 0xFF) / 255.0
    return CGColor(srgbRed: r, green: g, blue: b, alpha: alpha)
}

func fillRounded(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ r: CGFloat, _ hex: UInt32, alpha: CGFloat = 1.0) {
    let path = CGPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerWidth: r, cornerHeight: r, transform: nil)
    cg.addPath(path)
    cg.setFillColor(color(hex, alpha: alpha))
    cg.fillPath()
}

func strokeRounded(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ r: CGFloat, _ hex: UInt32, lineWidth: CGFloat) {
    let path = CGPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerWidth: r, cornerHeight: r, transform: nil)
    cg.addPath(path)
    cg.setStrokeColor(color(hex))
    cg.setLineWidth(lineWidth)
    cg.strokePath()
}

// Outer macOS squircle background with subtle vertical monochrome gradient
let outerPath = CGPath(roundedRect: CGRect(x: 64, y: 64, width: 896, height: 896), cornerWidth: 204, cornerHeight: 204, transform: nil)
cg.saveGState()
cg.addPath(outerPath)
cg.clip()
let bgGrad = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: [color(0x1D1D1D), color(0x0B0B0B)] as CFArray, locations: [0, 1])!
cg.drawLinearGradient(bgGrad, start: CGPoint(x: 0, y: 64), end: CGPoint(x: 0, y: 960), options: [])
cg.restoreGState()
strokeRounded(67, 67, 890, 890, 201, 0x2E2E2E, lineWidth: 6)

// Top pivot typographic marks
fillRounded(164, 168, 144, 18, 9, 0xFFFFFF, alpha: 0.92)
fillRounded(336, 168, 96, 18, 9, 0xFFFFFF, alpha: 0.28)
fillRounded(460, 168, 84, 18, 9, 0xFFFFFF, alpha: 0.28)

// Main focused panel (left)
fillRounded(164, 236, 248, 516, 34, 0xFFFFFF)
fillRounded(202, 286, 88, 14, 7, 0x8A8A8A)
fillRounded(202, 320, 156, 32, 10, 0x111111)
// Monochrome left mark rail + rows
fillRounded(202, 400, 10, 56, 5, 0x111111)
fillRounded(226, 408, 140, 16, 8, 0x111111)
fillRounded(226, 436, 96, 12, 6, 0x777777)
fillRounded(202, 488, 148, 14, 7, 0x555555)
fillRounded(202, 514, 104, 12, 6, 0xA0A0A0)
fillRounded(202, 564, 132, 14, 7, 0x555555)
fillRounded(202, 590, 88, 12, 6, 0xA0A0A0)

// Surgical Vermilion signal dot
cg.setFillColor(color(0xD9381E))
cg.fillEllipse(in: CGRect(x: 350, y: 279, width: 28, height: 28))

// Preview child panel (middle)
fillRounded(436, 236, 212, 516, 34, 0xD2D2D2)
fillRounded(472, 286, 76, 14, 7, 0x555555)
fillRounded(472, 320, 136, 28, 9, 0x1F1F1F)
fillRounded(472, 394, 132, 14, 7, 0x444444)
fillRounded(472, 424, 116, 14, 7, 0x444444)
fillRounded(472, 454, 128, 14, 7, 0x444444)
fillRounded(472, 484, 86, 14, 7, 0x666666)

// Right 1/3 Sidebar slice
fillRounded(676, 236, 184, 516, 34, 0x262626)
strokeRounded(676, 236, 184, 516, 34, 0x3C3C3C, lineWidth: 4)
fillRounded(708, 274, 48, 12, 6, 0xFFFFFF)
fillRounded(768, 274, 32, 12, 6, 0x666666)
fillRounded(708, 322, 114, 24, 8, 0xE6E6E6)
fillRounded(708, 378, 118, 12, 6, 0x777777)
fillRounded(708, 406, 96, 12, 6, 0x777777)
fillRounded(708, 434, 110, 12, 6, 0x555555)
// Left/right sidebar chain indicators
cg.setFillColor(color(0x666666))
cg.fillEllipse(in: CGRect(x: 745, y: 699, width: 14, height: 14))
cg.setFillColor(color(0xFFFFFF))
cg.fillEllipse(in: CGRect(x: 767, y: 697, width: 18, height: 18))
cg.setFillColor(color(0x666666))
cg.fillEllipse(in: CGRect(x: 793, y: 699, width: 14, height: 14))

// Shared Footer Dock
fillRounded(164, 786, 696, 54, 20, 0x202020)
strokeRounded(164, 786, 696, 54, 20, 0x333333, lineWidth: 4)
fillRounded(194, 805, 94, 16, 8, 0xEAEAEA)
fillRounded(306, 805, 76, 16, 8, 0x7A7A7A)
fillRounded(400, 805, 76, 16, 8, 0x7A7A7A)
fillRounded(716, 805, 114, 16, 8, 0x555555)

NSGraphicsContext.restoreGraphicsState()

let png = rep.representation(using: .png, properties: [:])!
try! png.write(to: URL(fileURLWithPath: "assets/icon_1024.png"))
print("Generated assets/icon_1024.png")
