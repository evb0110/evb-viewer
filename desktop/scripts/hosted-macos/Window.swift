import AppKit
import ApplicationServices
import ScreenCaptureKit

func require(_ value: Bool, _ reason: String) throws {
  if !value { throw Failure(reason) }
}

func pause(_ milliseconds: UInt64) async throws {
  try await Task.sleep(nanoseconds: milliseconds * 1_000_000)
}

// A single app process owns each capture, event and accessibility query.
// Do not enumerate other windows' AX trees or take a display screenshot.
@MainActor
final class Viewer {
  let child = Process()
  let app: AXUIElement
  let log: URL?
  let output: URL
  let home: URL
  var pid: pid_t { child.processIdentifier }

  init(
    _ driver: Milestone, _ file: URL?, log name: String?, options: [String] = [],
    workspace: Bool = false, home reused: URL? = nil
  ) throws {
    output = driver.output
    log = name.map { driver.output.appendingPathComponent($0 + ".jsonl") }
    child.executableURL = driver.executable
    child.currentDirectoryURL = driver.inputs
    // Termination between first-frame trials ends the process. A fresh home
    // keeps an unlogged launch from restoring the preceding trial's tabs.
    if let reused {
      home = reused
    } else {
      home = driver.inputs.appendingPathComponent(UUID().uuidString, isDirectory: true)
      try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false)
    }
    var environment = ProcessInfo.processInfo.environment
    environment["HOME"] = home.path
    environment["EVB_NEXT_STORE_DIR"] = home.appendingPathComponent("document-store").path
    environment["EVB_USAGE_PING_DISABLED"] = "1"
    // --log deliberately disables the normal workspace, including Recents.
    environment["EVB_NEXT_WORKSPACE_LOG"] = workspace ? log?.path : nil
    child.environment = environment
    let flags = workspace ? [] : log.map { ["--log", $0.path] } ?? []
    child.arguments = flags + options + (file.map { [$0.path] } ?? [])
    child.standardOutput = FileHandle.nullDevice
    child.standardError = FileHandle.standardError
    try child.run()
    app = AXUIElementCreateApplication(child.processIdentifier)
    AXUIElementSetMessagingTimeout(app, 1)
  }

  func finish() {
    if child.isRunning { child.terminate() }
    child.waitUntilExit()
  }

  func ready<T>(_ reason: String, seconds: Double = 15, _ check: () async throws -> T?) async throws
    -> T
  {
    let deadline = Date().addingTimeInterval(seconds)
    while child.isRunning && Date() < deadline {
      if let value = try await check() { return value }
      try await pause(80)
    }
    throw Failure("\(reason), running=\(child.isRunning)")
  }

  func window() async throws -> SCWindow {
    try await ready("viewer window") {
      let content = try await SCShareableContent.excludingDesktopWindows(
        true, onScreenWindowsOnly: true)
      // The title names the active document (W20), so the process and the
      // normal window layer identify the viewer window.
      let owned = content.windows.filter {
        $0.owningApplication?.processID == self.pid && $0.windowLayer == 0
      }
      return owned.count == 1 ? owned[0] : nil
    }
  }

  func captureImage(_ name: String) async throws -> CGImage {
    let window = try await window()
    let filter = SCContentFilter(desktopIndependentWindow: window)
    let config = SCStreamConfiguration()
    let scale = CGFloat(filter.pointPixelScale)
    config.width = Int((window.frame.width * scale).rounded())
    config.height = Int((window.frame.height * scale).rounded())
    config.colorSpaceName = CGColorSpace.sRGB
    config.showsCursor = false
    config.ignoreShadowsSingleWindow = true
    let image = try await SCScreenshotManager.captureImage(
      contentFilter: filter, configuration: config)
    guard child.isRunning, image.width == config.width, image.height == config.height else {
      throw Failure("capture \(name)")
    }
    return image
  }

  func saveImage(_ image: CGImage, as name: String) throws {
    guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
    else {
      throw Failure("encode \(name)")
    }
    try png.write(to: output.appendingPathComponent(name + ".png"), options: .withoutOverwriting)
  }

  func capture(_ name: String) async throws -> CGImage {
    let image = try await captureImage(name)
    try saveImage(image, as: name)
    return image
  }

  typealias Record = [String: Any]
  func records() throws -> [Record] {
    guard let log, FileManager.default.fileExists(atPath: log.path) else { return [] }
    let data = try Data(contentsOf: log)
    // The logger flushes one JSON object per line. Ignore a partial final write.
    return try data.split(separator: 10, omittingEmptySubsequences: false).dropLast().map { line in
      guard let item = try JSONSerialization.jsonObject(with: Data(line)) as? Record,
        let event = item["event"] as? String
      else { throw Failure("invalid event") }
      if ["save-refused", "engine-error", "restart", "stall"].contains(event) {
        throw Failure(event)
      }
      return item
    }
  }

  @discardableResult
  func event(_ name: String, after start: Int = 0) async throws -> (end: Int, item: Record) {
    try await ready("waiting for \(name)") {
      let events = try self.records()
      guard
        let index = events.indices.dropFirst(start).first(where: {
          events[$0]["event"] as? String == name
        })
      else { return nil }
      if name == "rest" { try require(events[index]["missing"] as? Int == 0, "incomplete paint") }
      return (index + 1, events[index])
    }
  }
}

@MainActor
struct Milestone {
  let output: URL
  let inputs: URL
  let executable: URL

  init(output: URL, executable: URL) throws {
    guard let directory = ProcessInfo.processInfo.environment["PILOT_INPUTS"] else {
      throw Failure("no fixtures")
    }
    self.output = output
    self.inputs = URL(fileURLWithPath: directory, isDirectory: true)
    self.executable = executable
  }

  func fixture(_ name: String) -> URL { inputs.appendingPathComponent(name) }
}
