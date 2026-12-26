// Input to the installed application only, on the disposable hosted runner.
// In particular, do not send shortcuts to whatever window happens to be frontmost.
import AppKit
import ApplicationServices

func fail(_ reason: String) -> Never {
  FileHandle.standardError.write(Data(("Installed reader: " + reason + "\n").utf8))
  exit(1)
}

let env = ProcessInfo.processInfo.environment
guard env["RUNNER_ENVIRONMENT"] == "github-hosted", env["RUNNER_OS"] == "macOS",
  (env["EVB_RELEASE_DESKTOP"] == "rehearsal" && env["EVB_RELEASE_DRY_RUN"] == "true")
    || env["EVB_NIGHTLY_CHECK"] == "true",
  NSUserName() == "runner", CommandLine.arguments.count >= 2
else { fail("expected a disposable macOS rehearsal runner") }
let bundle = env["EVB_NIGHTLY_CHECK"] == "true" ? "com.evb.viewer" : "com.evb.viewer.next"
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
  guard AXUIElementSetAttributeValue(app, kAXFrontmostAttribute as CFString, kCFBooleanTrue) == .success
  else { fail("focus") }
  Thread.sleep(forTimeInterval: 0.25)
  let codes: [String: CGKeyCode] = [
    "settings": 43, "select-all": 0, "save": 1, "close": 13, "quit": 12, "commit": 36,
    "down": 125, "up": 126, "tab": 48, "enter": 36, "escape": 53, "end": 124,
    "space": 49, "2": 19, "3": 20, "4": 21, "note": 45,
    "u": 32, "p": 35, "d": 2, "a": 0, "t": 17, "e": 14, "s": 1,
  ]
  for name in keys {
    if name == "place" {
      let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]]
      guard let bounds = windows?.first(where: {
        ($0[kCGWindowOwnerPID as String] as? Int32) == pid && ($0[kCGWindowLayer as String] as? Int) == 0
      })?[kCGWindowBounds as String] as? [String: Any],
        let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary), frame.width > 400, frame.height > 300
      else { fail("reader bounds") }
      let point = CGPoint(x: frame.midX, y: frame.minY + frame.height * 0.6)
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
