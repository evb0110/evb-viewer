import AppKit
import ApplicationServices
import Carbon.HIToolbox

private struct Titles: Decodable {
  let code, language, file, view, window, recent, close, settings: String
  let edit, selectAll, numberPages, applicationMenu: String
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

  private func plainKey(_ key: Int, shift: Bool = false) throws {
    try require(child.isRunning && attribute(app, "AXFrontmost") as? Bool == true, "key target")
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(key), keyDown: down)
      else { throw Failure("key creation") }
      event.flags = shift ? [.maskShift] : []
      event.postToPid(pid)
    }
  }

  private func pressButton(_ title: String) async throws {
    let button = try await ready("reader button \(title)") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXButton"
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
    try await pressButton(titles.applicationMenu)
    try await pressButton(titles.numberPages)
    _ = try await ready("numbering panel") {
      descendant(self.app) { node in
        attribute(node, "AXRole") as? String == "AXTextField"
      }
    }
    for _ in 0..<3 { try plainKey(kVK_DownArrow) }
    _ = try await ready("focused prefix") { field(self.app) == "" ? true : nil }
    try plainKey(kVK_ANSI_A, shift: true)
    for key in [kVK_ANSI_C, kVK_ANSI_C, kVK_ANSI_E, kVK_ANSI_P, kVK_ANSI_T, kVK_ANSI_E,
                kVK_ANSI_D, kVK_ANSI_Minus] {
      try plainKey(key)
    }
    _ = try await ready("prefix with collapsed caret") { field(self.app) == "Accepted-" ? true : nil }
    try await pressMenu(titles.selectAll) { bar in
      bar.menu(titles.edit).flatMap { bar.item(titles.selectAll, under: $0) }
    }
    try plainKey(kVK_ANSI_L, shift: true)
    for key in [kVK_ANSI_A, kVK_ANSI_T, kVK_ANSI_E, kVK_ANSI_Minus] {
      try await pause(5)
      try plainKey(key)
    }
    _ = try await ready("replacement prefix") { field(self.app) == "Late-" ? true : nil }
    _ = try await capture("menu-prefix")
    try plainKey(kVK_Escape)
    _ = try await ready("retired prefix") { focusedTextInput(self.app) == nil ? true : nil }
    print("PASS E168 AppKit Select All, Accepted- replaced by Late- in the focused prefix")
  }

  private func hasLanguage(_ titles: Titles) -> Bool {
    guard let windows = attribute(app, "AXWindows") as? [AXUIElement] else { return false }
    return windows.contains { window in
      descendant(window) { node in
        attribute(node, "AXRole") as? String == "AXButton"
          && ["AXTitle", "AXDescription"].contains {
            attribute(node, $0) as? String == titles.language
          }
      } != nil
    }
  }

  fileprivate func checkMenus(_ titles: [Titles], file: URL) async throws {
    let first = titles[0]
    let name = file.lastPathComponent
    let entry = "\(name)  ·  \(file.deletingLastPathComponent().lastPathComponent)"
    let opened = try await event("opened")
    try require(opened.item["name"] as? String == name, "initial document")
    try await event("rest", after: opened.end)
    try prepareInput(app)
    _ = try await ready("active reader with recent file") {
      attribute(self.app, "AXFrontmost") as? Bool == true
        && MenuBar(self.app)?.matches(first, entry) == true ? true : nil
    }
    try await pressMenu(first.settings) { $0.item(first.settings) }
    for (index, labels) in (titles + [first]).enumerated() {
      if index > 0 { try plainKey(kVK_RightArrow) }
      _ = try await ready("Settings and menus \(labels.code)") {
        self.hasLanguage(labels) && MenuBar(self.app)?.matches(labels, entry) == true ? true : nil
      }
      print("Verified \(labels.language), \(labels.file), \(labels.view), \(labels.window), \(labels.recent)")
    }
    _ = try await capture("menu-settings")
    try plainKey(kVK_Escape)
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
