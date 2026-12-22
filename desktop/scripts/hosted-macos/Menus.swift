import AppKit
import ApplicationServices
import Carbon.HIToolbox

private struct Titles: Decodable {
  let code, language, languageLabel, languageName, file, view, window, recent, close, settings: String
  let edit, selectAll, pages, annotate, scanAndOcr, numberPages, prefix, moreTools: String
}

// A language or history change replaces the entire menu bar, including its
// accessibility objects. Resolve a fresh path for every observation and press.
private struct MenuBar {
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

  func recent(_ titles: Titles, _ entry: String) -> AXUIElement? {
    guard let file = menu(titles.file), let recent = item(titles.recent, under: file) else {
      return nil
    }
    return item(entry, under: recent)
  }

  func matches(_ titles: Titles, _ entry: String) -> Bool {
    guard let file = menu(titles.file), let edit = menu(titles.edit) else { return false }
    return menu(titles.view) != nil && menu(titles.window) != nil
      && item(titles.selectAll, under: edit) != nil
      && item(titles.settings) != nil && item(titles.close, under: file) != nil
      && recent(titles, entry) != nil
  }

  func hasDocumentMenus(_ titles: Titles) -> Bool {
    menu(titles.pages) != nil && menu(titles.annotate) != nil && menu(titles.scanAndOcr) != nil
  }
}

extension Viewer {
  private func pressMenu(_ label: String, item: (MenuBar) -> AXUIElement?) async throws {
    let target = try await ready("menu action \(label)") { MenuBar(self.app).flatMap(item) }
    var owner: pid_t = 0
    try require(
      child.isRunning && AXUIElementGetPid(target, &owner) == .success && owner == pid
        && attribute(app, "AXFrontmost") as? Bool == true, "wrong menu owner")
    let result = AXUIElementPerformAction(target, kAXPressAction as CFString)
    try require(result == .success, "press \(label): \(result.rawValue)")
  }

  private func sendKey(_ key: Int, flags: CGEventFlags = []) throws {
    try require(child.isRunning && attribute(app, "AXFrontmost") as? Bool == true, "key target")
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(key), keyDown: down)
      else { throw Failure("key creation") }
      event.flags = flags
      event.postToPid(pid)
    }
  }

  private func checkCaret(_ value: String, at location: Int) async throws {
    _ = try await ready("collapsed caret at \(location) in \(value)") {
      guard let input = focusedTextInput(self.app), attribute(input, "AXValue") as? String == value,
        let raw = attribute(input, "AXSelectedTextRange"), CFGetTypeID(raw) == AXValueGetTypeID()
      else { return nil as Bool? }
      var range = CFRange()
      guard AXValueGetValue(raw as! AXValue, .cfRange, &range),
        range.location == location && range.length == 0
      else { return nil }
      return true
    }
    print("AX caret \(location), length 0 in \(value)")
  }

  func pressButton(_ title: String, role: String = "AXButton") async throws {
    let button = try await ready("reader \(role) \(title)") { () -> AXUIElement? in
      // Number Pages also appears in AppKit's menu bar.
      guard let window = attribute(self.app, "AXFocusedWindow"),
        CFGetTypeID(window) == AXUIElementGetTypeID()
      else { return nil }
      return descendant(window as! AXUIElement) { node in
        attribute(node, "AXRole") as? String == role
          && ["AXTitle", "AXDescription"].contains {
            (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces) == title
          }
      }
    }
    var owner: pid_t = 0
    try require(
      child.isRunning && AXUIElementGetPid(button, &owner) == .success && owner == pid
        && attribute(app, "AXFrontmost") as? Bool == true, "wrong button owner")
    try require(AXUIElementPerformAction(button, kAXPressAction as CFString) == .success,
                "press \(title)")
  }

  // E168. Send the first new character immediately after AppKit's Select All.
  // No focus probe or wait is allowed to serialize the two actions.
  private func checkPrefix(_ titles: Titles) async throws {
    // More tools > Pages > Number Pages expands the inline sidebar editor.
    try await pressButton(titles.moreTools)
    try await pressButton(titles.pages, role: "AXMenuItem")
    try await pressButton(titles.numberPages, role: "AXMenuItem")
    let prefixField = try await ready("numbering prefix field \(titles.prefix)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXTextField"
          && ["AXTitle", "AXDescription"].contains {
            (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces)
              == titles.prefix
          }
      }
    }
    guard let center = controlCenter(prefixField) else {
      throw Failure("missing bounds for numbering prefix field \(titles.prefix)")
    }
    try await pointer(.leftMouseDown, center)
    try await pointer(.leftMouseUp, center)
    _ = try await ready("focused prefix") {
      guard let input = focusedTextInput(self.app),
        ["AXTitle", "AXDescription"].contains(where: {
          (attribute(input, $0) as? String)?.trimmingCharacters(in: .whitespaces)
            == titles.prefix
        }),
        attribute(input, "AXValue") as? String == ""
      else { return nil as Bool? }
      return true
    }
    try sendKey(kVK_ANSI_A, flags: .maskShift)
    for key in [kVK_ANSI_C, kVK_ANSI_C, kVK_ANSI_E, kVK_ANSI_P, kVK_ANSI_T, kVK_ANSI_E,
                kVK_ANSI_D, kVK_ANSI_Minus] {
      try sendKey(key)
    }
    try await checkCaret("Accepted-", at: 9)
    try sendKey(kVK_ANSI_A, flags: .maskControl)
    try await checkCaret("Accepted-", at: 0)
    try sendKey(kVK_ANSI_E, flags: .maskControl)
    try await checkCaret("Accepted-", at: 9)
    try await pressMenu(titles.selectAll) { bar in
      bar.menu(titles.edit).flatMap { bar.item(titles.selectAll, under: $0) }
    }
    try sendKey(kVK_ANSI_L, flags: .maskShift)
    for key in [kVK_ANSI_A, kVK_ANSI_T, kVK_ANSI_E, kVK_ANSI_Minus] {
      try await pause(5)
      try sendKey(key)
    }
    try await checkCaret("Late-", at: 5)
    _ = try await capture("menu-prefix")
    let start = try records().count
    try sendKey(kVK_Return)
    _ = try await ready("applied prefix") {
      try self.records().dropFirst(start).first {
        $0["event"] as? String == "rest" && $0["label"] as? String == "Late-1"
      }
    }
    _ = try await capture("menu-applied")
    print("PASS E168 Control+A/E, AppKit Select All, Accepted- replaced by Late-, page Late-1")
  }

  private func controlCenter(_ element: AXUIElement) -> CGPoint? {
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

  private func languageSelect(_ titles: Titles) -> AXUIElement? {
    guard let windows = attribute(app, "AXWindows") as? [AXUIElement] else { return nil }
    let roles: Set<String> = ["AXPopUpButton", "AXComboBox"]
    for window in windows {
      if let found = descendant(window, matches: { node in
        guard let role = attribute(node, "AXRole") as? String, roles.contains(role) else {
          return false
        }
        return ["AXTitle", "AXDescription"].contains {
          (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces)
            == titles.languageLabel
        }
      }) {
        return found
      }
    }
    return nil
  }

  private func hasLanguage(_ titles: Titles) -> Bool {
    languageSelect(titles) != nil
  }

  // Opens Settings' Language ui::Select combobox with a real click at its AX center
  // (works on on_mouse_down directly, independent of AXPress wiring) and steps to
  // the next catalog locale via Down + Return so even scrolled options like Dutch
  // stay reachable.
  private func selectNextLanguage(from current: Titles) async throws {
    let trigger = try await ready("language select \(current.languageLabel)") {
      self.languageSelect(current)
    }
    guard let center = controlCenter(trigger) else {
      throw Failure("missing bounds for language select \(current.languageLabel)")
    }
    try await pointer(.leftMouseDown, center)
    try await pointer(.leftMouseUp, center)
    _ = try await ready("language listbox \(current.languageLabel)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXList"
          && ["AXTitle", "AXDescription"].contains {
            (attribute(node, $0) as? String)?.trimmingCharacters(in: .whitespaces)
              == current.languageLabel
          }
      }
    }
    try sendKey(kVK_DownArrow)
    try await pause(80)
    try sendKey(kVK_Return)
  }

  fileprivate func checkMenus(_ titles: [Titles], file: URL) async throws {
    let first = titles[0]
    let name = file.lastPathComponent
    let entry = "\(name)  ·  \(file.deletingLastPathComponent().lastPathComponent)"
    let opened = try await event("opened")
    try require(opened.item["name"] as? String == name, "initial document")
    try await event("rest", after: opened.end)
    try prepareInput(app)
    // Right after opening a PDF (with zero toolbar clicks or other interaction),
    // the live macOS menu bar must already expose Pages, Annotate, and Scan & OCR.
    _ = try await ready("active reader with document menus and recent file") {
      guard attribute(self.app, "AXFrontmost") as? Bool == true,
        let bar = MenuBar(self.app),
        bar.matches(first, entry),
        bar.hasDocumentMenus(first)
      else { return nil as Bool? }
      return true
    }
    try await pressMenu(first.settings) { $0.item(first.settings) }
    let sequence = titles + [first]
    for (index, labels) in sequence.enumerated() {
      if index > 0 { try await selectNextLanguage(from: sequence[index - 1]) }
      _ = try await ready("Settings and menus \(labels.code)") {
        self.hasLanguage(labels) && MenuBar(self.app)?.matches(labels, entry) == true ? true : nil
      }
      print("Verified \(labels.language), \(labels.file), \(labels.view), \(labels.window), \(labels.recent)")
    }
    _ = try await capture("menu-settings")
    // Settings opens in its own tab (C7); close that tab to return to the PDF.
    try await pressMenu(first.close) { bar in
      bar.menu(first.file).flatMap { bar.item(first.close, under: $0) }
    }
    _ = try await ready("dismissed Settings") { self.hasLanguage(first) ? nil : true }
    let start = try records().count
    try await pressMenu(first.close) { bar in
      bar.menu(first.file).flatMap { bar.item(first.close, under: $0) }
    }
    let closed = try await event("closed", after: start)
    try require(closed.item["name"] as? String == name, "closed wrong document")
    try await pressMenu(entry) { $0.recent(first, entry) }
    let reopened = try await event("opened", after: closed.end)
    try require(
      reopened.item["name"] as? String == name && reopened.item["pages"] as? Int == 2,
      "reopened wrong document")
    try await event("rest", after: reopened.end)
    _ = try await ready("reopened PDF document menus") {
      MenuBar(self.app)?.hasDocumentMenus(first) == true ? true : nil
    }
    _ = try await capture("menu-reopened")
    try await checkPrefix(first)
    print("PASS AppKit Settings, \(titles.count) languages, Close Tab and Open Recent")
  }
}

extension Milestone {
  func menus() async throws {
    let titles = try JSONDecoder().decode([Titles].self, from: Data(contentsOf: fixture("menus.json")))
    try require(titles.count == 9 && titles.first?.code == "en", "menu fixture")
    let file = fixture("marked-two-page.pdf")
    let viewer = try Viewer(self, file, log: "menus", workspace: true)
    defer { viewer.finish() }
    try await viewer.checkMenus(titles, file: file)
  }
}
