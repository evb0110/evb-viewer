import AppKit
import ApplicationServices
import Metal
import ScreenCaptureKit

struct Failure: Error {
  let reason: String
  init(_ value: String) { reason = value }
}
func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else {
    return nil
  }
  return value
}
func descendant(_ element: AXUIElement, depth: Int = 0, matches: (AXUIElement) -> Bool)
  -> AXUIElement?
{
  if matches(element) { return element }
  guard depth < 12, let children = attribute(element, "AXChildren") as? [AXUIElement] else {
    return nil
  }
  for child in children {
    if let result = descendant(child, depth: depth + 1, matches: matches) { return result }
  }
  return nil
}

// A command-line launch on the runner can leave another app frontmost.
// AccessKit creates the view tree on the first query for window children.
func prepareInput(_ app: AXUIElement) throws {
  if attribute(app, "AXFrontmost") as? Bool != true {
    let result = AXUIElementSetAttributeValue(app, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    try require(result == .success, "activate viewer: \(result.rawValue)")
  }
  _ = descendant(app) { attribute($0, "AXRole") as? String == "AXTextArea" }
}

func focusedElement(_ app: AXUIElement) -> AXUIElement? {
  guard let value = attribute(app, "AXFocusedUIElement"),
    CFGetTypeID(value) == AXUIElementGetTypeID()
  else { return nil }
  return (value as! AXUIElement)
}

func focusedTextInput(_ app: AXUIElement) -> AXUIElement? {
  func isText(_ element: AXUIElement) -> Bool {
    guard let role = attribute(element, "AXRole") as? String else { return false }
    return role == "AXTextArea" || role == "AXTextField"
  }
  if let focused = focusedElement(app), isText(focused) {
    return focused
  }
  // AppKit can point at the containing view. Only accept a field that
  // AccessKit itself marks focused, never an arbitrary matching value.
  return descendant(app, matches: {
    isText($0) && attribute($0, "AXFocused") as? Bool == true
  })
}

func field(_ app: AXUIElement) -> String? {
  focusedTextInput(app).flatMap { attribute($0, "AXValue") as? String }
}
@MainActor
func pilot() async throws {
  let env = ProcessInfo.processInfo.environment
  guard env["GITHUB_ACTIONS"] == "true", env["RUNNER_ENVIRONMENT"] == "github-hosted",
    env["GITHUB_EVENT_NAME"] == "workflow_dispatch", env["RUNNER_OS"] == "macOS",
    env["RUNNER_ARCH"] == "ARM64", NSUserName() == "runner",
    ProcessInfo.processInfo.operatingSystemVersion.majorVersion == 15,
    let out = env["PILOT_OUT"], let bin = env["PILOT_BIN"]
  else { throw Failure("wrong-job") }
  let session = CGSessionCopyCurrentDictionary() as? [String: Any]
  guard session?["kCGSSessionOnConsoleKey"] as? Bool == true,
    session?["kCGSessionLoginDoneKey"] as? Bool == true,
    session?["CGSSessionScreenIsLocked"] as? Bool != true,
    CGDisplayIsActive(CGMainDisplayID()) != 0, !NSScreen.screens.isEmpty
  else {
    throw Failure("WindowServer-or-active-console")
  }
  let ax = AXIsProcessTrusted()
  let post = CGPreflightPostEventAccess()
  let screen = CGPreflightScreenCaptureAccess()
  print("runner-process Accessibility=\(ax) PostEvent=\(post) ScreenCapture=\(screen)")
  let gpu = MTLCreateSystemDefaultDevice()
  print("Metal device=\(gpu?.name ?? "none")")
  guard ax && post && screen else { throw Failure("terminal-or-child-TCC") }
  guard gpu?.makeCommandQueue() != nil else { throw Failure("no-Metal-queue") }
  let root = URL(fileURLWithPath: out)
  switch Array(CommandLine.arguments.dropFirst()) {
  case ["--preflight"]: return
  case ["--reader"], ["--edit"], ["--menus"], ["--print"], ["--terminate"], ["--visual"]:
    let driver = try Milestone(output: root, executable: URL(fileURLWithPath: bin))
    switch CommandLine.arguments[1] {
    case "--reader": try await driver.reader()
    case "--edit": try await driver.edit()
    case "--menus": try await driver.menus()
    case "--terminate":
      try await driver.terminate()
      try await driver.savePanel()
    case "--visual": try await driver.visual()
    default: try driver.printCheck()
    }
    return
  case []: break
  default: throw Failure("unexpected-arguments")
  }
  let log = root.appendingPathComponent("probe.log")
  let child = Process()
  child.executableURL = URL(fileURLWithPath: bin)
  child.arguments = ["--probe", log.path]
  child.standardOutput = FileHandle.nullDevice
  child.standardError = FileHandle.nullDevice
  try child.run()
  defer {
    if child.isRunning { child.terminate() }
    child.waitUntilExit()
  }
  let pid = child.processIdentifier
  let app = AXUIElementCreateApplication(pid)
  AXUIElementSetMessagingTimeout(app, 1.0)
  let limit = Date().addingTimeInterval(30)
  var inputPrepared = false
  var ownedCount = 0
  var window: SCWindow?
  while Date() < limit && child.isRunning {
    let content = try await SCShareableContent.excludingDesktopWindows(
      true, onScreenWindowsOnly: true)
    let owned = content.windows.filter {
      $0.owningApplication?.processID == pid && $0.windowLayer == 0
        && $0.title == "EVB Viewer Next probe"
    }
    ownedCount = owned.count
    if owned.count == 1, let text = try? String(contentsOf: log, encoding: .utf8),
      text.contains("window open"), text.contains("generated ")
    {
      if !inputPrepared {
        try prepareInput(app)
        inputPrepared = true
      }
      if attribute(app, "AXFrontmost") as? Bool == true, field(app) == "" {
        window = owned[0]
        break
      }
    }
    try await Task.sleep(nanoseconds: 200_000_000)
  }
  guard let window, child.isRunning else {
    let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
    print(
      "running=\(child.isRunning) open=\(text.contains("window open")) generated=\(text.contains("generated ")) focused=\(field(app) != nil)"
    )
    let role = focusedElement(app).flatMap { attribute($0, "AXRole") as? String }
    let area = descendant(app) { attribute($0, "AXRole") as? String == "AXTextArea" }
    let front = attribute(app, "AXFrontmost") as? Bool == true
    let focus = area.flatMap { attribute($0, "AXFocused") as? Bool } == true
    print("owned=\(ownedCount) frontmost=\(front) focusedRole=\(role ?? "none") textArea=\(area != nil) areaFocused=\(focus)")
    throw Failure("missing-probe-window-frame-or-focused-AX-field")
  }
  for down in [true, false] {
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down) else {
      throw Failure("key-creation")
    }
    var ascii: UniChar = 97
    event.keyboardSetUnicodeString(stringLength: 1, unicodeString: &ascii)
    event.postToPid(pid)
  }
  let deadline = Date().addingTimeInterval(5)
  while Date() < deadline && child.isRunning && field(app) != "a" {
    try await Task.sleep(nanoseconds: 100_000_000)
  }
  guard child.isRunning, field(app) == "a" else { throw Failure("real-key-did-not-reach-AX-value") }
  let filter = SCContentFilter(desktopIndependentWindow: window)
  let config = SCStreamConfiguration()
  config.width = Int(window.frame.width)
  config.height = Int(window.frame.height)
  config.showsCursor = false
  config.ignoreShadowsSingleWindow = true
  let image = try await SCScreenshotManager.captureImage(
    contentFilter: filter, configuration: config)
  let bitmap = NSBitmapImageRep(cgImage: image)
  // The probe paints a rising red gradient in the left pane, not a uniform or transparent surface.
  guard image.width > 650, image.height > 420,
    let left = bitmap.colorAt(x: image.width / 10, y: image.height / 2)?.usingColorSpace(.sRGB),
    let right = bitmap.colorAt(x: image.width * 4 / 10, y: image.height / 2)?.usingColorSpace(
      .sRGB),
    left.alphaComponent > 0.9, right.alphaComponent > 0.9,
    right.redComponent - left.redComponent > 0.25,
    let png = bitmap.representation(using: .png, properties: [:]), child.isRunning
  else {
    throw Failure("missing-or-unexpected-Metal-gradient")
  }
  try png.write(to: root.appendingPathComponent("probe.png"))
  print(
    "PASS hosted capability only: PID-owned window, key, AX readback, gradient \(image.width)x\(image.height)"
  )
}
@main
enum HostedAcceptance {
  @MainActor static func main() async {
    do { try await pilot() } catch let failure as Failure {
      print("FAIL \(failure.reason)")
      exit(1)
    } catch {
      let e = error as NSError
      print("FAIL \(e.domain) \(e.code)")
      exit(1)
    }
  }
}
