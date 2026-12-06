// Renders packaging/macos/icon.svg into Tandem.icns (macOS 14+ can rasterize SVG).
import AppKit
let args = CommandLine.arguments
let svg = URL(fileURLWithPath: args[1]), outDir = URL(fileURLWithPath: args[2])
guard let image = NSImage(contentsOf: svg) else { fatalError("cannot load \(svg.path)") }
try? FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
for (name, px) in [("16x16",16),("16x16@2x",32),("32x32",32),("32x32@2x",64),("128x128",128),("128x128@2x",256),("256x256",256),("256x256@2x",512),("512x512",512),("512x512@2x",1024)] {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    image.draw(in: NSRect(x: 0, y: 0, width: px, height: px))
    NSGraphicsContext.restoreGraphicsState()
    try! rep.representation(using: .png, properties: [:])!.write(to: outDir.appendingPathComponent("icon_\(name).png"))
}
