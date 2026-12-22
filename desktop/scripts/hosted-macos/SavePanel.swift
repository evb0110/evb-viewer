import AppKit
import ApplicationServices
import Carbon.HIToolbox

// NSSavePanel can hide the extension. The pilot proposes a new copy name,
// while the workspace editor proposes the open file's name.
func copyName(shown: String, source: URL, target: URL) -> String? {
  guard source != target, source.deletingLastPathComponent() == target.deletingLastPathComponent()
  else { return nil }
  for candidate in [source, target] {
    if shown == candidate.lastPathComponent { return target.lastPathComponent }
    if shown == candidate.deletingPathExtension().lastPathComponent {
      return target.deletingPathExtension().lastPathComponent
    }
  }
  return nil
}

func copyResult(_ events: [[String: Any]], after start: Int) throws -> Int? {
  for index in events.indices.dropFirst(start) {
    let event = events[index]
    switch event["event"] as? String {
    case "saved-copy":
      return index + 1
    case "saved":
      guard event["saveAs"] as? Bool == true, event["kept"] as? Bool == false else {
        throw Failure("expected a new copy without a displaced original")
      }
      return index + 1
    case "save-refused":
      throw Failure("Save As refused")
    default:
      continue
    }
  }
  return nil
}

extension Viewer {
  /// The whole screen: the save panel is its own window.
  func shot(_ name: String) throws {
    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    task.arguments = ["-x", output.appendingPathComponent(name + ".png").path]
    try task.run()
    task.waitUntilExit()
  }

  func button(_ title: String, under root: AXUIElement? = nil) async throws -> AXUIElement {
    try await ready("\(title) button") { () -> AXUIElement? in
      descendant(root ?? self.app) { node in
        attribute(node, "AXRole") as? String == "AXButton"
          && ["AXTitle", "AXDescription"].contains { key in
            (attribute(node, key) as? String)?.trimmingCharacters(in: .whitespaces) == title
          }
          && attribute(node, "AXEnabled") as? Bool == true
      }
    }
  }

  func press(_ element: AXUIElement) async throws {
    let result = AXUIElementPerformAction(element, kAXPressAction as CFString)
    try require(result == .success, "press: \(result.rawValue)")
    try await pause(1000)
  }

  /// The save panel's own window, so that no toolbar button named Save is taken for its button.
  func panel() -> AXUIElement? {
    descendant(app) { node in
      ["AXWindow", "AXSheet"].contains(attribute(node, "AXRole") as? String ?? "")
        && attribute(node, "AXTitle") as? String == "Save"
    }
  }

  func named(_ title: String, under root: AXUIElement) -> AXUIElement? {
    descendant(root) { node in
      attribute(node, "AXRole") as? String == "AXButton"
        && attribute(node, "AXTitle") as? String == title
    }
  }

  /// What the screen shows after a press: the replace question, the panel gone, or neither.
  private func appeared(seconds: Double) async throws -> String? {
    let deadline = Date().addingTimeInterval(seconds)
    var gone = 0
    while Date() < deadline {
      if named("Replace", under: app) != nil { return "question" }
      gone = panel() == nil ? gone + 1 : 0
      if gone >= 15 { return "closed" }
      try await pause(100)
    }
    return nil
  }

  /// Waits for an open save panel, replaces its name when `typed` is given, and presses Save.
  /// The press result is only logged: what appears decides.
  @discardableResult
  func confirmPanel(_ typed: String?, shot name: String) async throws -> String {
    let window = try await ready("save panel") { self.panel() }
    let save = try await button("Save", under: window)
    let input = try await ready("panel name field") { () -> AXUIElement? in
      guard let input = focusedTextInput(self.app),
        attribute(input, "AXRole") as? String == "AXTextField"
      else { return nil }
      return input
    }
    print("\(name): proposed name \(attribute(input, "AXValue") as? String ?? "?")")
    if let typed {
      let result = AXUIElementSetAttributeValue(input, kAXValueAttribute as CFString, typed as CFString)
      try require(result == .success, "set panel name: \(result.rawValue)")
      print("\(name): typed \(typed)")
    }
    try await pause(1000)
    try shot(name)
    let result = AXUIElementPerformAction(save, kAXPressAction as CFString)
    print("\(name): Save press returned \(result.rawValue)")
    var outcome = try await appeared(seconds: 6)
    if outcome == nil {
      print("\(name): the press did nothing, pressing Return")
      for down in [true, false] {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_Return), keyDown: down)
        else { throw Failure("keyboard event") }
        event.post(tap: .cghidEventTap)
      }
      outcome = try await appeared(seconds: 10)
    }
    try shot(name + "-after")
    print("\(name): appeared \(outcome ?? "nothing")")
    guard let outcome else { throw Failure("neither a replace question nor a closed panel") }
    return outcome
  }

  @discardableResult
  func saveAs(_ typed: String?, shot name: String) async throws -> String {
    try await frontmost()
    try await key(kVK_ANSI_S, shift: true)
    return try await confirmPanel(typed, shot: name)
  }

  /// Answers the replace question with its own button of that title.
  func answer(_ title: String) async throws {
    let replace = try await ready("replace question") { self.named("Replace", under: self.app) }
    var choice = replace
    if title != "Replace" {
      guard let parent = attribute(replace, "AXParent"), let other = named(title, under: parent as! AXUIElement)
      else { throw Failure("no \(title) button beside Replace") }
      choice = other
    }
    let result = AXUIElementPerformAction(choice, kAXPressAction as CFString)
    print("\(title) press returned \(result.rawValue)")
    _ = try await ready("replace question to close") {
      self.named("Replace", under: self.app) == nil ? true : nil
    }
    try await pause(1500)
  }

  func saved(after start: Int) async throws {
    _ = try await ready("saved event") { () -> Bool? in
      let events = try self.records().dropFirst(start).compactMap { $0["event"] as? String }
      try require(!events.contains("save-refused"), "Save As refused")
      return events.contains("saved") ? true : nil
    }
    try await pause(1000)
  }
}

extension Milestone {
  private func folder(_ name: String, _ file: String) throws -> URL {
    let folder = fixture(name)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
    let source = folder.appendingPathComponent(file)
    try FileManager.default.copyItem(at: fixture("marked-two-page.pdf"), to: source)
    return source
  }

  private func names(_ file: URL) throws -> [String] {
    try FileManager.default.contentsOfDirectory(atPath: file.deletingLastPathComponent().path)
      .filter { !$0.hasPrefix(".") }.sorted()
  }

  private func case1() async throws {
    let source = try folder("case1", "scan.pdf")
    let viewer = try Viewer(self, source, log: "case1")
    defer { viewer.finish() }
    try await viewer.event("rest")
    // The panel proposes the open file's name in its folder. Empty that folder.
    try FileManager.default.removeItem(at: source)
    let before = try names(source)
    try require(before.isEmpty, "folder not empty \(before)")
    let start = try viewer.records().count
    let outcome = try await viewer.saveAs(nil, shot: "case1-panel")
    try require(outcome == "closed", "unexpected replace question")
    try await viewer.saved(after: start)
    let found = try names(source)
    print("case1 files \(found)")
    try require(found == ["scan.pdf"], "unexpected files")
  }

  private func case2() async throws {
    let source = try folder("case2", "source.pdf")
    let existing = source.deletingLastPathComponent().appendingPathComponent("scan.pdf")
    let sentinel = Data("a file the reader never confirmed".utf8)
    try sentinel.write(to: existing)
    let viewer = try Viewer(self, source, log: "case2")
    defer { viewer.finish() }
    try await viewer.event("rest")
    let start = try viewer.records().count
    try await viewer.saveAs("scan.pdf.pdf", shot: "case2-panel")
    try await viewer.saved(after: start)
    let found = try names(source)
    let kept = try Data(contentsOf: existing)
    print("case2 files \(found), scan.pdf bytes kept \(kept == sentinel)")
    try require(found == ["scan.pdf", "scan.pdf.pdf", "source.pdf"] && kept == sentinel, "wrong files")
  }

  private func case3() async throws {
    let source = try folder("case3", "source.pdf")
    let target = source.deletingLastPathComponent().appendingPathComponent("scan.pdf")
    do {
      let viewer = try Viewer(self, source, log: "case3-new")
      defer { viewer.finish() }
      try await viewer.event("rest")
      let start = try viewer.records().count
      try await viewer.saveAs("scan", shot: "case3-new-panel")
      try await viewer.saved(after: start)
      let found = try names(source)
      print("case3 files after typing scan \(found)")
      try require(found == ["scan.pdf", "source.pdf"], "wrong files")
    }
    let sentinel = Data("an existing scan".utf8)
    for choice in ["Cancel", "Replace"] {
      try sentinel.write(to: target)
      let viewer = try Viewer(self, source, log: "case3-" + choice)
      defer { viewer.finish() }
      try await viewer.event("rest")
      let start = try viewer.records().count
      let outcome = try await viewer.saveAs("scan", shot: "case3-\(choice)-panel")
      try require(outcome == "question", "no replace question")
      let asked = try Data(contentsOf: target)
      try require(asked == sentinel, "replaced before the question")
      try await viewer.answer(choice)
      if choice == "Replace" { try await viewer.saved(after: start) }
      try viewer.shot("case3-\(choice)-done")
      let now = try Data(contentsOf: target)
      let found = try names(source)
      print("case3 \(choice): files \(found), old bytes \(now == sentinel), PDF \(now.starts(with: Data("%PDF".utf8)))")
      try require(!found.contains("scan.pdf.pdf"), "second extension")
      if choice == "Cancel" {
        try require(now == sentinel, "Cancel did not keep the bytes")
      } else {
        try require(now != sentinel && now.starts(with: Data("%PDF".utf8)), "Replace did not write")
      }
      print("PASS case3 \(choice)")
    }
  }

  private func case4() async throws {
    let source = try folder("case4", "scan.pdf")
    let viewer = try Viewer(self, source, log: "case4", workspace: true)
    defer { viewer.finish() }
    try await viewer.event("rest")
    try await viewer.frontmost()
    let item = try await viewer.ready("Export Images menu item") { () -> AXUIElement? in
      guard let bar = attribute(viewer.app, "AXMenuBar") else { return nil }
      return descendant(bar as! AXUIElement) {
        attribute($0, "AXRole") as? String == "AXMenuItem"
          && attribute($0, "AXTitle") as? String == "Export Images..."
      }
    }
    try await viewer.press(item)
    try viewer.shot("case4-dialog")
    try await viewer.press(try await viewer.button("Export Images"))
    try await viewer.confirmPanel("picture", shot: "case4-panel")
    let found = try await viewer.ready("exported images", seconds: 60) { () -> [String]? in
      let found = try self.names(source)
      return found.count >= 3 ? found : nil
    }
    try await viewer.shot("case4-done")
    print("case4 files \(found)")
    try require(
      found.allSatisfy { $0 == "scan.pdf" || ($0.hasPrefix("picture") && $0.hasSuffix(".png") && !$0.hasSuffix(".png.png")) },
      "wrong files")
  }

  /// Save As and one export through the real save panel: which file each confirmed name writes.
  /// Run by `--terminate`, after the termination check.
  func savePanel() async throws {
    var failed: [String] = []
    for (name, check) in [("case1", case1), ("case2", case2), ("case3", case3), ("case4", case4)] {
      do {
        try await check()
        print("PASS \(name)")
      } catch {
        print("FAIL \(name): \((error as? Failure)?.reason ?? "\(error)")")
        failed.append(name)
      }
    }
    try require(failed.isEmpty, "failed \(failed)")
  }
}
