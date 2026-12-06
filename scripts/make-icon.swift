// Renders the app icon into an .iconset folder; then run iconutil to build Tandem.icns.
//
// The source is packaging/macos/icon.png, a 1024px render of icon.svg. The SVG
// uses filters (blurs, soft shadows) that AppKit's SVG rasterizer drops, so render
// it with a browser first, e.g. headless Chrome:
//   chrome --headless --screenshot=icon.png --window-size=1024,1024 \
//          --default-background-color=00000000 icon.svg
// then:
//   swift scripts/make-icon.swift packaging/macos/icon.png /tmp/Tandem.iconset
//   iconutil -c icns /tmp/Tandem.iconset -o packaging/macos/Tandem.icns
import AppKit
let args = CommandLine.arguments
let src = URL(fileURLWithPath: args[1]), outDir = URL(fileURLWithPath: args[2])
guard let image = NSImage(contentsOf: src) else { fatalError("cannot load \(src.path)") }
try? FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
for (name, px) in [("16x16",16),("16x16@2x",32),("32x32",32),("32x32@2x",64),("128x128",128),("128x128@2x",256),("256x256",256),("256x256@2x",512),("512x512",512),("512x512@2x",1024)] {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    let ctx = NSGraphicsContext(bitmapImageRep: rep)!
    ctx.imageInterpolation = .high
    NSGraphicsContext.current = ctx
    image.draw(in: NSRect(x: 0, y: 0, width: px, height: px))
    NSGraphicsContext.restoreGraphicsState()
    try! rep.representation(using: .png, properties: [:])!.write(to: outDir.appendingPathComponent("icon_\(name).png"))
}
