import CoreGraphics
import Foundation

// Sample the two page-specific rectangles and the printed (red) annotation
// with an independent PDF renderer. PDF coordinates increase upwards.
private func colour(_ page: CGPDFPage, at point: CGPoint, matches: (Int, Int, Int) -> Bool) throws {
  guard
    let context = CGContext(
      data: nil, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
      space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
    let data = context.data?.assumingMemoryBound(to: UInt8.self)
  else { throw Failure("print raster") }
  context.translateBy(x: -point.x, y: -point.y)
  context.drawPDFPage(page)
  try require(matches(Int(data[0]), Int(data[1]), Int(data[2])), "missing printed mark at \(point)")
}

extension Milestone {
  func printCheck() throws {
    let file = fixture("printed.pdf")
    try require(!FileManager.default.fileExists(atPath: file.path), "print file exists")
    let task = Process()
    task.executableURL = executable
    task.arguments = ["--print", fixture("marked-two-page.pdf").path, "--save-to", file.path]
    try task.run()
    task.waitUntilExit()
    guard task.terminationStatus == 0, let pdf = CGPDFDocument(file as CFURL),
      pdf.numberOfPages == 2,
      let first = pdf.page(at: 1), let second = pdf.page(at: 2)
    else { throw Failure("printed document") }
    let red: (Int, Int, Int) -> Bool = { $0 > 180 && $1 < 100 && $2 < 100 }
    try colour(first, at: CGPoint(x: 150, y: 692)) { $0 < 100 && $1 > 110 && $2 < 100 }
    try colour(first, at: CGPoint(x: 445, y: 717), matches: red)
    try colour(second, at: CGPoint(x: 445, y: 150)) { $0 < 100 && $1 < 100 && $2 > 150 }
    try colour(second, at: CGPoint(x: 150, y: 125), matches: red)
    print("PASS print-to-file, two pages in order with both annotation marks")
  }
}
