import AppKit
import ApplicationServices
import Carbon.HIToolbox
import PDFKit

private let note = "ܫܠܳܡܳܐ · שלום · café"
private let unsupported = "ܫܠܳܡܳܐ 日本語"

private func annotations(_ document: URL, expected: Set<String>) throws -> [String: String] {
  guard let pdf = PDFDocument(url: document), pdf.pageCount == 1,
    let page = pdf.page(at: 0)
  else { throw Failure("missing edited page") }
  var names: [String: String] = [:]
  for item in page.annotations {
    guard let type = item.type, let key = item.value(forAnnotationKey: .name) as? String,
      !key.isEmpty, names[type] == nil, item.hasAppearanceStream
    else {
      throw Failure("missing or repeated annotation, identity or appearance")
    }
    if type == "FreeText" { try require(item.contents == note, "note readback") }
    if type == "Highlight" { try require(item.quadrilateralPoints?.count == 4, "highlight quad") }
    names[type] = key
  }
  try require(Set(names.keys) == expected, "wrong annotation types")
  return names
}

extension Viewer {
  private func key(_ key: Int, shift: Bool = false) async throws {
    try require(child.isRunning, "key target exited")
    for down in [true, false] {
      guard let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(key), keyDown: down)
      else {
        throw Failure("keyboard event")
      }
      e.flags = shift ? [.maskCommand, .maskShift] : .maskCommand
      e.postToPid(pid)
    }
    try await pause(100)
  }

  private func pointer(_ type: CGEventType, _ point: CGPoint) async throws {
    // postToPid does not route a mouse event through the window under the
    // pointer. Use WindowServer hit testing on this disposable runner only.
    let target = try await window()
    var hit: AXUIElement?
    var owner: pid_t = 0
    guard child.isRunning,
      target.owningApplication?.processID == pid, target.frame.contains(point),
      attribute(app, "AXFrontmost") as? Bool == true,
      AXUIElementCopyElementAtPosition(
        AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success,
      let hit, AXUIElementGetPid(hit, &owner) == .success, owner == pid,
      let e = CGEvent(
        mouseEventSource: nil, mouseType: type, mouseCursorPosition: point,
        mouseButton: .left)
    else { throw Failure("pointer outside active viewer at \(point)") }
    e.setIntegerValueField(.mouseEventClickState, value: 1)
    e.post(tap: .cghidEventTap)
    try await pause(80)
  }

  private func paste(_ value: String) async throws {
    NSPasteboard.general.clearContents()
    try require(NSPasteboard.general.setString(value, forType: .string), "pasteboard")
    try await key(kVK_ANSI_V)
    _ = try await ready("pasted field") { field(self.app) == value ? true : nil }
  }

  private func copy(_ expected: String) async throws {
    NSPasteboard.general.clearContents()
    try await key(kVK_ANSI_C)
    _ = try await ready("exact clipboard text") {
      NSPasteboard.general.string(forType: .string) == expected ? true : nil
    }
  }

  func accessibleNote() async throws {
    _ = try await ready("accessible saved note") {
      descendant(self.app) { element in
        ["AXValue", "AXDescription", "AXHelp"].contains {
          attribute(element, $0) as? String == note
        }
      }
    }
  }

  private func buttonPoint(_ id: String, in rest: Record) async throws -> CGPoint {
    guard let buttons = rest["buttons"] as? [String: [Double]],
      let rect = buttons[id], rect.count == 4,
      let client = rest["clientSize"] as? [Double], client.count == 2
    else {
      throw Failure("missing button \(id)")
    }
    let frame = try await window().frame
    let point = CGPoint(
      x: frame.minX + rect[0] + rect[2] / 2,
      y: frame.maxY - client[1] + rect[1] + rect[3] / 2)
    try require(
      frame.width == client[0] && frame.height >= client[1] && frame.contains(point),
      "button \(id) outside window")
    return point
  }

  private func pagePoint(_ x: Double, _ y: Double, in rest: Record) async throws -> CGPoint {
    guard let pages = rest["pages"] as? [Record], let first = pages.first,
      let device = first["device"] as? [Double], device.count == 4,
      let m = first["matrix"] as? [Double], m.count == 6,
      let client = rest["clientSize"] as? [Double], client.count == 2,
      let origin = rest["viewportOrigin"] as? [Double], origin.count == 2,
      let viewport = rest["viewport"] as? [Double], viewport.count == 2,
      let scale = rest["scaleFactor"] as? Double, scale > 0
    else {
      throw Failure("selection transform")
    }
    let frame = try await window().frame
    let u = (device[0] + m[0] * x + m[2] * y + m[4]) / scale
    let v = (device[1] + m[1] * x + m[3] * y + m[5]) / scale
    let pane = CGRect(x: origin[0], y: origin[1], width: viewport[0], height: viewport[1])
    let point = CGPoint(x: frame.minX + u, y: frame.maxY - client[1] + v)
    try require(
      frame.width == client[0] && frame.height >= client[1] && frame.contains(point)
        && pane.contains(CGPoint(x: u, y: v)), "point outside painted page area")
    print("page point \(x),\(y) -> \(point), client \(client), pane \(pane)")
    return point
  }

  func input() async throws {
    try await event("rest")
    try await event("page-text")
    try prepareInput(app)
    _ = try await ready("frontmost viewer") {
      attribute(self.app, "AXFrontmost") as? Bool == true ? true : nil
    }
    _ = try await capture("before")
    guard let rest = try records().last(where: { $0["event"] as? String == "rest" })
    else { throw Failure("missing active page") }
    let start = try await pagePoint(129, 650, in: rest)
    let end = try await pagePoint(121, 650, in: rest)
    try await pointer(.mouseMoved, start)
    try await pointer(.leftMouseDown, start)
    try await pointer(.leftMouseDragged, end)
    try await pointer(.leftMouseUp, end)
    _ = try await capture("selection")
    try await copy("ܠܵ")
    try await key(kVK_ANSI_H, shift: true)
    let highlight = try await event("highlight")
    let painted = try await event("rest", after: highlight.end)

    // Sticky note (Cmd+Shift+N, PDF /Text): no appearance stream, accepts arbitrary Unicode.
    try await key(kVK_ANSI_N, shift: true)
    let stickyTool = try await event("tool", after: painted.end)
    try require(stickyTool.item["tool"] as? String == "Some(Note)", "sticky note tool not armed")
    let placingSticky = try await event("rest", after: stickyTool.end)
    let stickyLocation = try await pagePoint(140, 550, in: placingSticky.item)
    try await pointer(.mouseMoved, stickyLocation)
    try await pointer(.leftMouseDown, stickyLocation)
    try await pointer(.leftMouseUp, stickyLocation)
    let stickyDraft = try await event("note-draft", after: placingSticky.end)
    try await paste(unsupported)
    try await key(kVK_Return)
    let stickyAdded = try await event("note-added", after: stickyDraft.end)
    try require(stickyAdded.item["kind"] as? String == "note", "sticky note kind")
    let afterSticky = try await event("rest", after: stickyAdded.end)
    try await key(kVK_ANSI_Z)
    let stickyUndone = try await event("undo", after: afterSticky.end)
    let readyForTextBox = try await event("rest", after: stickyUndone.end)

    // FreeText (toolbar text-box): shapes embedded glyphs and refuses unsupported ones.
    let textBox = try await buttonPoint("text-box", in: readyForTextBox.item)
    try await pointer(.mouseMoved, textBox)
    try await pointer(.leftMouseDown, textBox)
    try await pointer(.leftMouseUp, textBox)
    let textTool = try await event("tool", after: readyForTextBox.end)
    try require(textTool.item["tool"] as? String == "Some(Text)", "text-box tool not armed")
    let placing = try await event("rest", after: textTool.end)
    let location = try await pagePoint(140, 550, in: placing.item)
    try await pointer(.mouseMoved, location)
    try await pointer(.leftMouseDown, location)
    try await pointer(.leftMouseUp, location)
    let textDraft = try await event("note-draft", after: placing.end)
    try await paste(unsupported)
    try await key(kVK_Return)
    let refused = try await event("note-refused", after: textDraft.end)
    try await key(kVK_ANSI_A)
    try await copy(unsupported)
    _ = try await capture("refused")
    try await paste(note)
    try await key(kVK_Return)
    let added = try await event("note-added", after: refused.end)
    try await event("rest", after: added.end)
    try await accessibleNote()
    _ = try await capture("live")
  }

  func save(_ url: URL, from source: URL, history: [Bool]) async throws {
    for redo in history {
      let start = try records().count
      try await key(kVK_ANSI_Z, shift: redo)
      let change = try await event(redo ? "redo" : "undo", after: start)
      try await event("rest", after: change.end)
    }
    let start = try records().count
    try require(!FileManager.default.fileExists(atPath: url.path), "save destination exists")
    // Cmd+S publishes in place from M13 on. Only Save As may write this fixture.
    try await key(kVK_ANSI_S, shift: true)
    let (input, shown, name) = try await ready("Save As filename") { () -> (AXUIElement, String, String)? in
      guard let input = focusedTextInput(self.app),
        attribute(input, "AXRole") as? String == "AXTextField",
        let shown = attribute(input, "AXValue") as? String,
        let name = copyName(shown: shown, source: source, target: url)
      else { return nil }
      return (input, shown, name)
    }
    // NSSavePanel can host the filename in a remote view. Sending Cmd+V
    // to the reader's PID does not necessarily deliver it to that view.
    if shown != name {
      let result = AXUIElementSetAttributeValue(input, kAXValueAttribute as CFString, name as CFString)
      try require(result == .success, "set Save As filename: \(result.rawValue)")
    }
    let save = try await ready("native Save As button") { () -> AXUIElement? in
      guard let current = focusedTextInput(self.app), CFEqual(input, current),
        attribute(current, "AXValue") as? String == name,
        let window = attribute(self.app, "AXFocusedWindow"),
        CFGetTypeID(window) == AXUIElementGetTypeID(),
        let button = attribute(window as! AXUIElement, "AXDefaultButton")
          ?? descendant(window as! AXUIElement, matches: {
            attribute($0, "AXRole") as? String == "AXButton" && attribute($0, "AXTitle") as? String == "Save"
          }),
        CFGetTypeID(button) == AXUIElementGetTypeID()
      else { return nil }
      let buttonElement = button as! AXUIElement
      guard attribute(buttonElement, "AXTitle") as? String == "Save",
        attribute(buttonElement, "AXEnabled") as? Bool == true
      else { return nil }
      return buttonElement
    }
    try require(
      AXUIElementPerformAction(save, kAXPressAction as CFString) == .success, "save panel action")
    let end = try await ready("Save As result") {
      try copyResult(self.records(), after: start)
    }
    let reopened = try await event("reopened", after: end)
    try await event("rest", after: reopened.end)
    let opened = try records().dropFirst(start).last { $0["event"] as? String == "opened" }
    try require(opened?["name"] as? String == url.lastPathComponent, "wrong copy reopened")
  }
}

extension Milestone {
  func edit() async throws {
    let source = fixture("text.pdf")
    let bytes = try Data(contentsOf: source)
    let both: Set<String> = ["Highlight", "FreeText"]
    let cases: [(String, [Bool], Set<String>)] = [
      ("save", [], both), ("undo", [false], ["Highlight"]), ("redo", [true], both),
      ("clear", [false, false], []), ("restore", [true, true], both),
    ]
    var names: [String: String] = [:]
    var current = source
    do {
      let viewer = try Viewer(self, source, log: "edit")
      defer { viewer.finish() }
      try await viewer.input()
      for (index, step) in cases.enumerated() {
        let (label, history, expected) = step
        let url = fixture(index == 0 ? "text - edited.pdf" : "text - edited \(index+1).pdf")
        let previous = try Data(contentsOf: current)
        try await viewer.save(url, from: current, history: history)
        try require(
          try Data(contentsOf: current) == previous && Data(contentsOf: source) == bytes,
          "source changed")
        let result = try annotations(url, expected: expected)
        if index == 0 { names = result }
        try require(result == names.filter { expected.contains($0.key) }, "identity changed")
        if expected.contains("FreeText") { try await viewer.accessibleNote() }
        _ = try await viewer.capture("edit-" + label)
        print("PASS \(label) PDFKit annotations=\(result.count), original preserved")
        current = url
      }
    }
    let fresh = try Viewer(self, current, log: "fresh")
    defer { fresh.finish() }
    try await fresh.event("rest")
    try await fresh.accessibleNote()
    print("PASS fresh process AX note")
  }
}
