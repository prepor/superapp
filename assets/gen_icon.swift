import Foundation
import AppKit

func color(_ hex: UInt32, alpha: CGFloat = 1.0) -> CGColor {
    let r = CGFloat((hex >> 16) & 0xFF) / 255.0
    let g = CGFloat((hex >> 8) & 0xFF) / 255.0
    let b = CGFloat(hex & 0xFF) / 255.0
    return CGColor(srgbRed: r, green: g, blue: b, alpha: alpha)
}

func fillRounded(_ cg: CGContext, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ r: CGFloat, _ hex: UInt32, alpha: CGFloat = 1.0) {
    let path = CGPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerWidth: r, cornerHeight: r, transform: nil)
    cg.addPath(path)
    cg.setFillColor(color(hex, alpha: alpha))
    cg.fillPath()
}

func strokeRounded(_ cg: CGContext, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ r: CGFloat, _ hex: UInt32, lineWidth: CGFloat) {
    let path = CGPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerWidth: r, cornerHeight: r, transform: nil)
    cg.addPath(path)
    cg.setStrokeColor(color(hex))
    cg.setLineWidth(lineWidth)
    cg.strokePath()
}

func renderIcon(pixelSize: Int) -> Data {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: pixelSize,
        pixelsHigh: pixelSize,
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

    let scale = CGFloat(pixelSize) / 1024.0
    cg.translateBy(x: 0, y: CGFloat(pixelSize))
    cg.scaleBy(x: scale, y: -scale)
    cg.setShouldAntialias(true)

    // Crisp alabaster squircle matching Superapp v2 monochrome light identity
    let outer = CGPath(roundedRect: CGRect(x: 64, y: 64, width: 896, height: 896), cornerWidth: 208, cornerHeight: 208, transform: nil)
    cg.saveGState()
    cg.addPath(outer)
    cg.clip()
    let bgGrad = CGGradient(
        colorsSpace: CGColorSpaceCreateDeviceRGB(),
        colors: [color(0xFAFAFA), color(0xECECEC)] as CFArray,
        locations: [0, 1]
    )!
    cg.drawLinearGradient(bgGrad, start: CGPoint(x: 512, y: 64), end: CGPoint(x: 512, y: 960), options: [])
    cg.restoreGState()
    strokeRounded(cg, 67, 67, 890, 890, 205, 0xD4D4D4, lineWidth: 6)

    // Spatial Cascade: 3 stepped overlapping architectural hierarchy planes
    fillRounded(cg, 576, 316, 244, 448, 48, 0xCFCFCF)
    fillRounded(cg, 376, 250, 276, 548, 58, 0xF3F3F3)
    fillRounded(cg, 390, 264, 248, 520, 50, 0x7E7E7E)
    fillRounded(cg, 190, 202, 288, 620, 60, 0xF5F5F5)
    fillRounded(cg, 204, 216, 260, 592, 52, 0x111111)

    // Surgical Vermilion focal beacon
    cg.setFillColor(color(0xD9381E))
    cg.fillEllipse(in: CGRect(x: 264, y: 276, width: 58, height: 58))

    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

func writeIcns(to url: URL) throws {
    let entries: [(String, Int)] = [
        ("ic11", 32),
        ("ic12", 64),
        ("ic07", 128),
        ("ic13", 256),
        ("ic08", 256),
        ("ic14", 512),
        ("ic09", 512),
        ("ic10", 1024),
    ]
    var body = Data()
    for (fourCC, px) in entries {
        let png = renderIcon(pixelSize: px)
        body.append(contentsOf: fourCC.utf8)
        var chunkLen = UInt32(png.count + 8).bigEndian
        body.append(Data(bytes: &chunkLen, count: 4))
        body.append(png)
    }
    var out = Data()
    out.append(contentsOf: "icns".utf8)
    var totalLen = UInt32(body.count + 8).bigEndian
    out.append(Data(bytes: &totalLen, count: 4))
    out.append(body)
    try out.write(to: url)
}

try! renderIcon(pixelSize: 1024).write(to: URL(fileURLWithPath: "assets/icon_1024.png"))
try! renderIcon(pixelSize: 512).write(to: URL(fileURLWithPath: "assets/icon_512.png"))
try! writeIcns(to: URL(fileURLWithPath: "assets/icon.icns"))
print("Generated assets/icon_1024.png, assets/icon_512.png, and assets/icon.icns")
