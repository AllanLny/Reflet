// Generates the Reflet app icon: a luminous surface line, the console's arc
// above it, and the dimmer mirrored arc below. Drawn in a 1024-point space and
// rendered at each iconset size, so the mark stays crisp at 16 px.
//
// usage: swift tools/make_icon.swift <output-dir>

import AppKit
import Foundation

let outputDir = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "build"
let fm = FileManager.default
let iconset = "\(outputDir)/AppIcon.iconset"
try? fm.removeItem(atPath: iconset)
try! fm.createDirectory(atPath: iconset, withIntermediateDirectories: true)

let canvas: CGFloat = 1024
let inkTop = CGColor(red: 0.24, green: 0.82, blue: 1.00, alpha: 1.0)
let inkBottom = CGColor(red: 0.18, green: 0.51, blue: 0.96, alpha: 1.0)

func icon(_ points: CGFloat, _ scale: CGFloat) -> Data {
  let pixels = Int(points * scale)
  let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
                             bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                             isPlanar: false, colorSpaceName: .deviceRGB,
                             bytesPerRow: 0, bitsPerPixel: 0)!
  rep.size = NSSize(width: points, height: points)
  NSGraphicsContext.saveGraphicsState()
  let graphics = NSGraphicsContext(bitmapImageRep: rep)!
  NSGraphicsContext.current = graphics
  let cg = graphics.cgContext
  cg.scaleBy(x: CGFloat(pixels) / canvas, y: CGFloat(pixels) / canvas)
  cg.setAllowsAntialiasing(true)

  // macOS squircle with the standard transparent margin.
  let inset: CGFloat = 64
  let rect = CGRect(x: inset, y: inset, width: canvas - inset * 2, height: canvas - inset * 2)
  let squircle = CGPath(roundedRect: rect, cornerWidth: 200, cornerHeight: 200, transform: nil)

  cg.saveGState()
  cg.addPath(squircle)
  cg.clip()
  let background = CGGradient(
      colorsSpace: CGColorSpaceCreateDeviceRGB(),
      colors: [CGColor(red: 0.043, green: 0.071, blue: 0.14, alpha: 1.0),
               CGColor(red: 0.11, green: 0.14, blue: 0.25, alpha: 1.0)] as CFArray,
      locations: [0.0, 1.0])!
  cg.drawLinearGradient(background, start: CGPoint(x: 512, y: 980),
                        end: CGPoint(x: 512, y: 44), options: [])

  // The mark: the artwork the user supplied, centred on the squircle.
  let markPath = "assets/mark.png"
  if let mark = NSImage(contentsOfFile: markPath) {
    let targetHeight: CGFloat = 560
    let scale = targetHeight / mark.size.height
    let size = NSSize(width: mark.size.width * scale, height: mark.size.height * scale)
    let rect = NSRect(x: (canvas - size.width) / 2, y: (canvas - size.height) / 2,
                      width: size.width, height: size.height)
    mark.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1.0)
  }

  // Hairline edge so the squircle reads on any wallpaper.
  cg.addPath(squircle)
  cg.setStrokeColor(CGColor(red: 1, green: 1, blue: 1, alpha: 0.08))
  cg.setLineWidth(4)
  cg.strokePath()
  cg.restoreGState()

  NSGraphicsContext.restoreGraphicsState()
  return rep.representation(using: .png, properties: [:])!
}

let variants: [(String, CGFloat, CGFloat)] = [
  ("icon_16x16", 16, 1), ("icon_16x16@2x", 16, 2),
  ("icon_32x32", 32, 1), ("icon_32x32@2x", 32, 2),
  ("icon_128x128", 128, 1), ("icon_128x128@2x", 128, 2),
  ("icon_256x256", 256, 1), ("icon_256x256@2x", 256, 2),
  ("icon_512x512", 512, 1), ("icon_512x512@2x", 512, 2),
]

for (name, points, scale) in variants {
  let data = icon(points, scale)
  try! data.write(to: URL(fileURLWithPath: "\(iconset)/\(name).png"))
}
print("iconset written to \(iconset)")
