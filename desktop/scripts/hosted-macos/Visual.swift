import AppKit
import ApplicationServices
import Carbon.HIToolbox
import ScreenCaptureKit

private struct VisualMenuBar {
  let items: [AXUIElement]

  init?(_ app: AXUIElement) {
    guard let value = attribute(app, "AXMenuBar"),
      CFGetTypeID(value) == AXUIElementGetTypeID(),
      let children = attribute(value as! AXUIElement, "AXChildren") as? [AXUIElement]
    else { return nil }
    items = children
  }

  func menu(_ title: String) -> AXUIElement? {
    items.first { attribute($0, "AXTitle") as? String == title }
  }

  func item(_ title: String, under parent: AXUIElement? = nil) -> AXUIElement? {
    for root in parent.map({ [$0] }) ?? items {
      if let found = descendant(root, matches: {
        attribute($0, "AXRole") as? String == "AXMenuItem"
          && attribute($0, "AXTitle") as? String == title
      }) { return found }
    }
    return nil
  }

  func summary() -> [[String: Any]] {
    items.compactMap { top in
      guard let title = attribute(top, "AXTitle") as? String, !title.isEmpty else { return nil }
      var sub: [String] = []
      if let children = attribute(top, "AXChildren") as? [AXUIElement] {
        for child in children {
          if let menuItems = attribute(child, "AXChildren") as? [AXUIElement] {
            for mi in menuItems {
              if let t = attribute(mi, "AXTitle") as? String, !t.isEmpty {
                sub.append(t)
              }
            }
          }
        }
      }
      return ["title": title, "items": sub]
    }
  }
}

private func axCenter(_ element: AXUIElement) -> CGPoint? {
  guard let rawPos = attribute(element, "AXPosition"), CFGetTypeID(rawPos) == AXValueGetTypeID(),
    let rawSize = attribute(element, "AXSize"), CFGetTypeID(rawSize) == AXValueGetTypeID()
  else { return nil }
  var pos = CGPoint.zero
  var size = CGSize.zero
  guard AXValueGetValue(rawPos as! AXValue, .cgPoint, &pos),
    AXValueGetValue(rawSize as! AXValue, .cgSize, &size),
    size.width > 1, size.height > 1
  else { return nil }
  return CGPoint(x: pos.x + size.width / 2, y: pos.y + size.height / 2)
}

extension Viewer {
  private func sendVisualKey(_ key: Int, flags: CGEventFlags = []) async throws {
    try require(child.isRunning && attribute(app, "AXFrontmost") as? Bool == true, "visual key target")
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(key), keyDown: down)
      else { throw Failure("visual key creation") }
      event.flags = flags
      event.postToPid(pid)
    }
    try await pause(120)
  }

  private func pressVisualButton(_ title: String, role: String = "AXButton") async throws {
    let button = try await ready("visual \(role) \(title)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == role
          && ["AXTitle", "AXDescription"].contains {
            (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces) == title
          }
      }
    }
    var owner: pid_t = 0
    try require(
      child.isRunning && AXUIElementGetPid(button, &owner) == .success && owner == pid
        && attribute(app, "AXFrontmost") as? Bool == true, "wrong visual button owner")
    try require(
      AXUIElementPerformAction(button, kAXPressAction as CFString) == .success,
      "press visual \(title)")
  }

  private func pressVisualMenu(_ label: String, item: (VisualMenuBar) -> AXUIElement?) async throws {
    let target = try await ready("visual menu \(label)") { VisualMenuBar(self.app).flatMap(item) }
    var owner: pid_t = 0
    try require(
      child.isRunning && AXUIElementGetPid(target, &owner) == .success && owner == pid
        && attribute(app, "AXFrontmost") as? Bool == true, "wrong visual menu owner")
    let result = AXUIElementPerformAction(target, kAXPressAction as CFString)
    try require(result == .success, "press visual menu \(label): \(result.rawValue)")
  }

  // Captures the macOS top menu bar strip plus this process's own open AppKit menu popup.
  // Never includes unrelated applications' windows.
  private func captureNativeMenuBar(_ name: String) async throws -> [String: Any] {
    guard let bar = VisualMenuBar(app), let fileMenu = bar.menu("File"),
      let clickPoint = axCenter(fileMenu)
    else {
      throw Failure("missing File menu bar item for \(name)")
    }
    for type in [CGEventType.leftMouseDown, CGEventType.leftMouseUp] {
      guard let e = CGEvent(
        mouseEventSource: nil, mouseType: type, mouseCursorPosition: clickPoint, mouseButton: .left)
      else { throw Failure("menubar click creation") }
      e.setIntegerValueField(.mouseEventClickState, value: 1)
      e.post(tap: .cghidEventTap)
      try await pause(50)
    }
    defer {
      // Dismiss open native menu with Escape regardless of capture outcome.
      for down in [true, false] {
        if let esc = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_Escape), keyDown: down) {
          esc.post(tap: .cghidEventTap)
        }
      }
    }
    // Require the AppKit popup menu window owned by this process to actually open.
    let popupFound = try await ready("native menu popup for \(name)", seconds: 3) {
      let content = try await SCShareableContent.excludingDesktopWindows(
        true, onScreenWindowsOnly: true)
      return content.windows.contains {
        $0.owningApplication?.processID == self.pid && $0.windowLayer > 0
      } ? true : nil
    }
    try require(popupFound, "native menu popup did not open for \(name)")
    try await pause(150)

    let content = try await SCShareableContent.excludingDesktopWindows(
      true, onScreenWindowsOnly: true)
    guard let display = content.displays.first else { throw Failure("no display for menubar") }
    let owned = content.windows.filter { $0.owningApplication?.processID == self.pid }
    let chromeLayers: Set<Int> = [24, 25, 101]
    let menuChrome = content.windows.filter {
      chromeLayers.contains($0.windowLayer)
        && ($0.owningApplication?.processID == self.pid
          || $0.windowLayer == 101
          || ($0.frame.minY <= 2 && $0.frame.height <= 48))
    }
    var seen = Set<CGWindowID>()
    let included = (owned + menuChrome).filter { seen.insert($0.windowID).inserted }
    let filter = SCContentFilter(display: display, including: included)
    let cropWidth = min(CGFloat(display.width), 1024)
    let cropHeight = min(CGFloat(display.height), 560)
    let config = SCStreamConfiguration()
    let scale = CGFloat(filter.pointPixelScale)
    config.sourceRect = CGRect(x: 0, y: 0, width: cropWidth, height: cropHeight)
    config.width = Int((cropWidth * scale).rounded())
    config.height = Int((cropHeight * scale).rounded())
    config.colorSpaceName = CGColorSpace.sRGB
    config.showsCursor = false
    let image = try await SCScreenshotManager.captureImage(
      contentFilter: filter, configuration: config)
    guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
    else { throw Failure("encode \(name)") }
    try png.write(to: output.appendingPathComponent(name + ".png"), options: .withoutOverwriting)
    return [
      "popupWindowDetected": popupFound,
      "width": image.width,
      "height": image.height,
      "ownedWindowCount": owned.count,
      "menuStripCount": menuChrome.count,
      "includedLayers": included.map { $0.windowLayer },
      "menus": bar.summary(),
    ]
  }

  fileprivate func captureVisualTheme(_ theme: String) async throws -> [String: Any] {
    let opened = try await event("opened")
    try await event("rest", after: opened.end)
    try prepareInput(app)
    _ = try await ready("active visual window \(theme)") {
      attribute(self.app, "AXFrontmost") as? Bool == true ? true : nil
    }
    try await pause(350)

    let win = try await window()
    var info: [String: Any] = [
      "theme": theme,
      "windowFrame": [win.frame.origin.x, win.frame.origin.y, win.frame.width, win.frame.height],
      "shots": [String: Any](),
    ]
    var shots: [String: Any] = [:]

    // 1. Reader with sidebar closed (title row, toolbar, status bar, page)
    let baseImg = try await capture("next-\(theme)-reader-no-sidebar")
    shots["reader-no-sidebar"] = ["width": baseImg.width, "height": baseImg.height]

    // 2. Reader with sidebar open (Cmd+B -> title row with active toggle, toolbar, sidebar, status bar)
    try await sendVisualKey(kVK_ANSI_B, flags: .maskCommand)
    try await pause(550)
    let sidebarImg = try await capture("next-\(theme)-reader")
    shots["reader"] = ["width": sidebarImg.width, "height": sidebarImg.height]

    // 3. Anchored menu (Split view popover in the title row)
    try await pressVisualButton("Split view")
    _ = try await ready("split view menu \(theme)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXMenuItem"
          && ["AXTitle", "AXDescription"].contains {
            let v = (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
            return v == "Open File" || v == "New Whiteboard" || v.contains("Split")
          }
      }
    }
    try await pause(250)
    let menuImg = try await capture("next-\(theme)-menu")
    shots["menu"] = ["width": menuImg.width, "height": menuImg.height]
    try await sendVisualKey(kVK_Escape)
    try await pause(250)

    // 4. Native macOS menu bar + opened File dropdown
    let barInfo = try await captureNativeMenuBar("next-\(theme)-menubar")
    shots["menubar"] = barInfo
    try await pause(300)

    // 5. Dialog (Print dialog via toolbar Print button, matching Stable's PrintDialog)
    try await pressVisualButton("Print")
    _ = try await ready("print dialog \(theme)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXButton"
          && ["AXTitle", "AXDescription"].contains {
            (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces) == "Cancel"
          }
      }
    }
    try await pause(300)
    let dialogImg = try await capture("next-\(theme)-dialog")
    shots["dialog"] = ["width": dialogImg.width, "height": dialogImg.height]
    try await sendVisualKey(kVK_Escape)
    try await pause(250)

    // 6. Settings (via native Settings menu item)
    try await pressVisualMenu("Settings") { $0.item("Settings") }
    _ = try await ready("settings view \(theme)") {
      descendant(self.app) { node in
        ["AXTitle", "AXDescription", "AXValue"].contains {
          let v = (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
          return v == "English" || v.contains("Language") || v.contains("Appearance")
        }
      }
    }
    try await pause(350)
    let settingsImg = try await capture("next-\(theme)-settings")
    shots["settings"] = ["width": settingsImg.width, "height": settingsImg.height]

    info["shots"] = shots
    print("PASS Next macOS C10 visual captures (\(theme)): \(shots.keys.sorted().joined(separator: ", "))")
    return info
  }
}

extension Milestone {
  func visual() async throws {
    let file = fixture("marked-two-page.pdf")
    var manifest: [String: Any] = [
      "fixture": file.lastPathComponent,
      "requestedSize": [1024, 684],
      "themes": [String: Any](),
    ]
    var themes: [String: Any] = [:]
    for theme in ["light", "dark"] {
      let home = inputs.appendingPathComponent("c10-home-\(theme)-\(UUID().uuidString)", isDirectory: true)
      let appSupport = home.appendingPathComponent("Library/Application Support/EVB Viewer Next", isDirectory: true)
      try FileManager.default.createDirectory(at: appSupport, withIntermediateDirectories: true)
      let settingsData = try JSONSerialization.data(
        withJSONObject: [
          "version": 2,
          "theme": theme,
          "locale": "en",
          "systemTitleBar": false,
        ],
        options: [.prettyPrinted])
      try settingsData.write(to: appSupport.appendingPathComponent("settings.json"))
      let viewer = try Viewer(
        self, file, log: "visual-\(theme)",
        options: ["--size", "1024x684"],
        workspace: true,
        home: home)
      defer { viewer.finish() }
      themes[theme] = try await viewer.captureVisualTheme(theme)
    }
    manifest["themes"] = themes
    let data = try JSONSerialization.data(withJSONObject: manifest, options: [.prettyPrinted, .sortedKeys])
    try data.write(to: output.appendingPathComponent("next-visual-manifest.json"))
  }
}
