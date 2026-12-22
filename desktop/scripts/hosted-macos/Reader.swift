import AppKit
import Vision

private func errorVisible(_ image: CGImage, ext: String) throws -> Bool {
  let request = VNRecognizeTextRequest()
  request.recognitionLanguages = ["en-US"]
  request.recognitionLevel = .accurate
  // Vision uses a bottom-left origin. Open failures appear in the lower-right toast.
  request.regionOfInterest = CGRect(x: 0.5, y: 0, width: 0.5, height: 0.4)
  try VNImageRequestHandler(cgImage: image).perform([request])
  let text = (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }.joined(
    separator: " ")
  let message = ext == "pdf"
    ? "The file is damaged or is not a supported document"
    : "This DjVu document is incomplete or damaged"
  return text.localizedCaseInsensitiveContains(message)
    && text.localizedCaseInsensitiveContains("broken.\(ext)")
}

// Compare the complete content area, including the toolbar. Title-bar
// controls can change on focus or hover without a change in document state.
private func content(_ frame: CGImage, width: Int, height: Int) throws -> Data {
  guard frame.width == width, frame.height >= height,
    let crop = frame.cropping(
      to: CGRect(x: 0, y: frame.height - height, width: width, height: height)),
    let context = CGContext(
      data: nil, width: width, height: height,
      bitsPerComponent: 8, bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue), let data = context.data
  else {
    throw Failure("wrong content dimensions")
  }
  context.draw(crop, in: CGRect(x: 0, y: 0, width: width, height: height))
  return Data(bytes: data, count: width * height * 4)
}

extension Milestone {
  func reader() async throws {
    let zoom = try Viewer(
      self, fixture("zoom.pdf"), log: "zoom",
      options: [
        "--size", "1000x800", "--edits", fixture("slice.json").path,
        "--script", "zoom:1,zoom:2.1,zoom:1", "--pause", "4500",
      ])
    do {
      defer { zoom.finish() }
      var cursor = 0
      for step in 0...3 {
        let rest = try await zoom.event("rest", after: cursor)
        cursor = rest.end
        try await pause(250)
        _ = try await zoom.capture("zoom-\(step)")
        try require(
          !zoom.records().dropFirst(cursor).contains { $0["event"] as? String == "input" },
          "late capture")
      }
    }
    var failed = [String]()
    for ext in ["pdf", "djvu"] {
      let valid = fixture("valid." + ext)
      let name = "control-" + ext
      let width: Int
      let height: Int
      let reference: Data
      do {
        let control = try Viewer(self, valid, log: name)
        defer { control.finish() }
        let first = try await control.event("rest").item
        guard let client = first["clientSize"] as? [Double], client.count == 2,
          let scale = first["scaleFactor"] as? Double, first["page"] as? Int == 1
        else {
          throw Failure("no first page dimensions")
        }
        width = Int((client[0] * scale).rounded())
        height = Int((client[1] * scale).rounded())
        try await pause(250)
        reference = try content(await control.capture(name + "-0"), width: width, height: height)
      }
      let firstFrameBudgetMs = 1500
      for broken in [true, false] {
        for attempt in 1...4 {
          let label = (broken ? "broken" : "valid") + "-\(ext)-\(attempt)"
          let viewer = try Viewer(self, broken ? fixture("broken." + ext) : valid, log: nil)
          defer { viewer.finish() }
          _ = try await viewer.window()
          let windowShown = Date()
          let deadline = windowShown.addingTimeInterval(Double(firstFrameBudgetMs) / 1000.0)
          var matched = false
          var samples = 0
          var elapsedMs = firstFrameBudgetMs
          var captured: CGImage?
          while Date() <= deadline {
            let image = try await viewer.captureImage(label)
            samples += 1
            captured = image
            let ok =
              try broken
              ? errorVisible(image, ext: ext) : content(image, width: width, height: height) == reference
            if ok {
              elapsedMs = Int((Date().timeIntervalSince(windowShown) * 1000.0).rounded())
              matched = true
              break
            }
            try await pause(100)
          }
          // Verify the painted frame stays stable and does not regress to blank.
          var stable = matched
          if matched {
            try await pause(250)
            let settled = try await viewer.captureImage(label)
            captured = settled
            stable =
              try broken
              ? errorVisible(settled, ext: ext) : content(settled, width: width, height: height) == reference
          }
          if let captured {
            try viewer.saveImage(captured, as: label)
          }
          let ok = matched && stable
          print(
            "first-frame \(label) pass=\(ok) matched=\(matched) stable=\(stable) elapsedMs=\(elapsedMs) samples=\(samples)"
          )
          if !ok { failed.append(label) }
        }
      }
    }
    try require(failed.isEmpty, "first-frame failures \(failed)")
  }
}
