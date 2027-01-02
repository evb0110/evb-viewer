// Input to the installed application only, on the disposable hosted runner.
// In particular, do not send shortcuts to whatever window happens to be frontmost.
import AppKit
import ApplicationServices
import PDFKit

func fail(_ reason: String) -> Never {
  FileHandle.standardError.write(Data(("Installed reader: " + reason + "\n").utf8))
  exit(1)
}

if CommandLine.arguments.count == 3 && CommandLine.arguments[1] == "pdf-notes" {
  let url = URL(fileURLWithPath: CommandLine.arguments[2])
  guard let doc = PDFDocument(url: url), doc.pageCount > 0 else { fail("unreadable pdf") }
  var notes = [[String: String]]()
  for index in 0..<doc.pageCount {
    guard let page = doc.page(at: index) else { continue }
    for annotation in page.annotations {
      let subtype = (annotation.value(forAnnotationKey: .subtype) as? String ?? annotation.type ?? "")
        .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
      let kind: String
      if subtype == "FreeText" {
        kind = "text-box"
      } else if subtype == "Text" {
        kind = "note"
      } else {
        continue
      }
      guard let name = annotation.value(forAnnotationKey: .name) as? String,
        let contents = (annotation.value(forAnnotationKey: .contents) as? String) ?? annotation.contents
      else { fail("annotation missing NM or Contents") }
      notes.append(["annotation": name, "kind": kind, "text": contents])
    }
  }
  guard let data = try? JSONSerialization.data(withJSONObject: notes, options: [.sortedKeys]),
    let text = String(data: data, encoding: .utf8)
  else { fail("json encoding") }
  print(text)
  exit(0)
}

let env = ProcessInfo.processInfo.environment
let installedCheck = env["EVB_INSTALLED_UPDATE_CHECK"] == "true"
guard env["RUNNER_ENVIRONMENT"] == "github-hosted", env["RUNNER_OS"] == "macOS",
  (env["EVB_RELEASE_DESKTOP"] == "rehearsal" && env["EVB_RELEASE_DRY_RUN"] == "true")
    || env["EVB_NIGHTLY_CHECK"] == "true" || installedCheck,
  NSUserName() == "runner", CommandLine.arguments.count >= 2
else { fail("expected a disposable macOS rehearsal runner") }
let bundle = installedCheck || env["EVB_NIGHTLY_CHECK"] == "true" ? "com.evb.viewer" : "com.evb.viewer.next"
let executable = URL(fileURLWithPath: CommandLine.arguments[1]).resolvingSymlinksInPath()
if CommandLine.arguments.count == 4 && CommandLine.arguments[2] == "stage-idle" {
  let fd = open(CommandLine.arguments[3], O_RDONLY | O_NOFOLLOW)
  guard fd >= 0 else { fail("stage lock") }
  print(flock(fd, LOCK_SH | LOCK_NB) == 0 ? "idle" : "busy")
  close(fd)
  exit(0)
}
let running = NSRunningApplication.runningApplications(withBundleIdentifier: bundle)
  .filter { $0.executableURL?.resolvingSymlinksInPath() == executable && !$0.isTerminated }
guard running.count <= 1 else { fail("multiple installed readers") }
guard let reader = running.first else {
  print(0)
  exit(0)
}
let pid = reader.processIdentifier
let keys = CommandLine.arguments.dropFirst(2)
if !keys.isEmpty {
  guard AXIsProcessTrusted(), CGPreflightPostEventAccess() else { fail("input permission") }
  let app = AXUIElementCreateApplication(pid)
  // A reader that has just started does not answer yet. No input was sent, so asking again is safe.
  var waits = 40
  while AXUIElementSetAttributeValue(app, kAXFrontmostAttribute as CFString, kCFBooleanTrue) != .success {
    waits -= 1
    guard waits > 0, !reader.isTerminated else { fail("focus") }
    Thread.sleep(forTimeInterval: 0.25)
  }
  Thread.sleep(forTimeInterval: 0.25)
  var targetPoint: CGPoint?
  // The installed Stable check uses actual Accessibility labels, including the
  // offered version. Settings can repeat a button underneath the active dialog.
  if installedCheck, let action = keys.first, let colon = action.firstIndex(of: ":") {
    let verb = String(action[..<colon]), label = String(action[action.index(after: colon)...])
    func value(_ e: AXUIElement, _ key: String) -> CFTypeRef? {
      var result: CFTypeRef?
      return AXUIElementCopyAttributeValue(e, key as CFString, &result) == .success ? result : nil
    }
    var matches = [AXUIElement]()
    func visit(_ e: AXUIElement, _ depth: Int) {
      guard depth < 30 else { return }
      let role = value(e, "AXRole") as? String
      let tab = value(e, "AXSubrole") as? String == "AXTabButton"
      let names = ["AXTitle", "AXDescription", "AXHelp", "AXValue"].compactMap { value(e, $0) as? String }
      let ok: Bool
      switch verb {
      case "see": ok = names.contains { $0.contains(label) }
      case "tab": ok = tab && names.contains { $0 == label || $0.hasPrefix(label + ",") }
      case "press": ok = (role == "AXButton" || role == "AXCheckBox") && names.contains(label)
      case "choice": ok = names.contains("Get Nightly versions") && (value(e, "AXValue") as? NSNumber)?.stringValue == label
      default: fail("unknown update action")
      }
      if ok { matches.append(e) }
      for child in (value(e, "AXChildren") as? [AXUIElement]) ?? [] { visit(child, depth + 1) }
    }
    for window in (value(app, "AXWindows") as? [AXUIElement]) ?? [] { visit(window, 0) }
    guard let target = matches.last else { print(0); exit(0) }
    if verb == "see" || verb == "choice" { print(pid); exit(0) }
    guard let pos = value(target, "AXPosition"), let size = value(target, "AXSize") else { fail("no bounds") }
    var origin = CGPoint.zero, bounds = CGSize.zero
    guard AXValueGetValue(pos as! AXValue, .cgPoint, &origin),
      AXValueGetValue(size as! AXValue, .cgSize, &bounds), bounds.width > 0, bounds.height > 0 else { fail("empty bounds") }
    targetPoint = CGPoint(x: origin.x + (verb == "tab" ? min(30, bounds.width / 2) : bounds.width / 2),
                          y: origin.y + bounds.height / 2)
  }
  let codes: [String: CGKeyCode] = [
    "settings": 43, "select-all": 0, "save": 1, "close": 13, "quit": 12, "commit": 36,
    "down": 125, "up": 126, "tab": 48, "enter": 36, "escape": 53, "end": 124,
    "space": 49, "2": 19, "3": 20, "4": 21, "note": 45,
    "u": 32, "p": 35, "d": 2, "a": 0, "t": 17, "e": 14, "s": 1,
  ]
  for name in keys {
    if name == "place" || targetPoint != nil {
      let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]]
      guard let bounds = windows?.first(where: {
        ($0[kCGWindowOwnerPID as String] as? Int32) == pid && ($0[kCGWindowLayer as String] as? Int) == 0
      })?[kCGWindowBounds as String] as? [String: Any],
        let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary), frame.width > 400, frame.height > 300
      else { fail("reader bounds") }
      let point = targetPoint ?? CGPoint(x: frame.midX, y: frame.minY + frame.height * 0.6)
      for kind in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
        // GPUI needs WindowServer hit testing. Refuse a click over another
        // application, including a dialog that appeared after focus changed.
        var hit: AXUIElement?
        var owner: pid_t = 0
        guard !reader.isTerminated,
          AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success,
          let hit, AXUIElementGetPid(hit, &owner) == .success, owner == pid,
          let click = CGEvent(mouseEventSource: nil, mouseType: kind, mouseCursorPosition: point, mouseButton: .left)
        else { fail("pointer left the reader window") }
        click.setIntegerValueField(.mouseEventClickState, value: 1)
        click.post(tap: .cghidEventTap)
        Thread.sleep(forTimeInterval: 0.075)
      }
      Thread.sleep(forTimeInterval: 0.3)
      continue
    }
    guard let code = codes[name], !reader.isTerminated,
      let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true),
      let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)
    else { fail("unknown key or reader exited") }
    let flags: CGEventFlags =
      ["settings", "select-all", "save", "close", "quit", "commit", "end"].contains(name) ? .maskCommand : []
    down.flags = name == "note" ? [.maskCommand, .maskShift] : flags
    up.flags = down.flags
    down.postToPid(pid)
    up.postToPid(pid)
    Thread.sleep(forTimeInterval: 0.15)
  }
}
print(pid)
