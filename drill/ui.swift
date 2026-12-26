// Real pointer and keyboard input for the installed app, only on a disposable hosted runner.
// ui PID STEP...  tree FILE | shot FILE | tour DIR | tab TEXT | click TEXT | key cmd+s | windows
import AppKit
import ApplicationServices
setvbuf(stdout, nil, _IONBF, 0)
func fail(_ m: String) -> Never { print("FAIL " + m); exit(1) }
guard ProcessInfo.processInfo.environment["RUNNER_ENVIRONMENT"] == "github-hosted" else { fail("only on a hosted runner") }
let args = CommandLine.arguments
guard args.count > 2, let pid = Int32(args[1]) else { fail("usage") }
guard AXIsProcessTrusted() else { fail("no accessibility permission") }
let app = AXUIElementCreateApplication(pid)
AXUIElementSetMessagingTimeout(app, 5)
func attr(_ e: AXUIElement, _ n: String) -> CFTypeRef? { var v: CFTypeRef?; return AXUIElementCopyAttributeValue(e, n as CFString, &v) == .success ? v : nil }
struct Node { let depth: Int; let role: String; let name: String; let value: String; let selected: Bool; let box: CGRect }
func text(_ v: CFTypeRef?) -> String { guard let v else { return "" }; if let s = v as? String { return String(s.prefix(600)) }; if let n = v as? NSNumber { return n.stringValue }; return "" }
func walk(_ e: AXUIElement, _ depth: Int, _ out: inout [Node]) {
  if depth > 30 || out.count > 5000 { return }
  var p = CGPoint.zero, s = CGSize.zero
  if let v = attr(e, "AXPosition") { AXValueGetValue(v as! AXValue, .cgPoint, &p) }
  if let v = attr(e, "AXSize") { AXValueGetValue(v as! AXValue, .cgSize, &s) }
  let names = ["AXTitle", "AXDescription", "AXHelp"].map { text(attr(e, $0)) }.filter { !$0.isEmpty }
  let role = text(attr(e, "AXRole")), sub = text(attr(e, "AXSubrole"))
  let value = text(attr(e, "AXValue"))
  out.append(Node(depth: depth, role: sub.isEmpty ? role : role + "/" + sub, name: names.joined(separator: " | "), value: value,
    selected: (attr(e, "AXSelected") as? NSNumber)?.boolValue ?? (role == "AXRadioButton" && value == "1"), box: CGRect(origin: p, size: s)))
  for c in (attr(e, "AXChildren") as? [AXUIElement]) ?? [] { walk(c, depth + 1, &out) }
}
func tree() -> [Node] { var out: [Node] = []; for w in (attr(app, "AXWindows") as? [AXUIElement]) ?? [] { walk(w, 0, &out) }; return out }
func dump(_ t: [Node]) -> String { t.map { String(repeating: "  ", count: $0.depth) + "\($0.role) '\($0.name)' '\($0.value)' \($0.selected ? "S" : "") (\(Int($0.box.minX)), \(Int($0.box.minY)), \(Int($0.box.width)), \(Int($0.box.height)))" }.joined(separator: "\n") }
func front() { NSRunningApplication(processIdentifier: pid)?.activate(options: [.activateAllWindows]); AXUIElementSetAttributeValue(app, kAXFrontmostAttribute as CFString, kCFBooleanTrue); Thread.sleep(forTimeInterval: 0.2) }
func click(_ n: Node) {
  front()
  let tab = n.role.contains("Tab")
  let at = CGPoint(x: n.box.minX + (tab ? min(n.box.width / 2, 30) : n.box.width / 2), y: n.box.midY)
  for k in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
    let e = CGEvent(mouseEventSource: nil, mouseType: k, mouseCursorPosition: at, mouseButton: .left)!
    if k != .mouseMoved { e.setIntegerValueField(.mouseEventClickState, value: 1) }
    e.post(tap: .cghidEventTap); Thread.sleep(forTimeInterval: 0.08)
  }
  Thread.sleep(forTimeInterval: 0.8)
}
func shot(_ file: String) { let p = Process(); p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture"); p.arguments = ["-x", file]; try? p.run(); p.waitUntilExit() }
func tabs() -> [Node] { tree().filter { $0.role.contains("Tab") && !$0.role.contains("TabGroup") && !$0.name.isEmpty } }
let codes: [String: CGKeyCode] = ["s": 1, "w": 13, "q": 12, "o": 31, "return": 36, "escape": 53, "tab": 48, "space": 49, "g": 5, "v": 9]
var i = 2
func next() -> String { guard i < args.count else { fail("missing argument") }; i += 1; return args[i - 1] }
while i < args.count {
  let step = next()
  switch step {
  case "tree": let f = next(); for _ in 0..<20 where tabs().isEmpty { Thread.sleep(forTimeInterval: 0.5) }; let t = tree(); try? dump(t).write(toFile: f, atomically: true, encoding: .utf8); print("tree \(t.count) nodes")
  case "shot": shot(next())
  case "tabs": // the first question only wakes the app's accessibility tree
    for _ in 0..<20 where tabs().isEmpty { Thread.sleep(forTimeInterval: 0.5) }
    print("tabs " + tabs().map { $0.name + ($0.selected ? " *" : "") }.joined(separator: "; "))
  case "tab": let w = next(); for _ in 0..<20 where tabs().isEmpty { Thread.sleep(forTimeInterval: 0.5) }; guard let n = tabs().first(where: { $0.name.contains(w) }) else { fail("no tab \(w)") }; click(n)
  case "click": let w = next(); guard let n = tree().first(where: { $0.name.contains(w) && $0.box.width > 0 }) else { fail("no element \(w)") }; click(n)
  case "press": let w = next(); guard let n = tree().last(where: { $0.role.hasPrefix("AXButton") && $0.name.contains(w) && $0.box.width > 0 }) else { print(dump(tree())); fail("no button \(w)") }; click(n)
  case "until": // REGEX SECONDS: what the app says
    let w = next(), end = Date().addingTimeInterval(Double(next()) ?? 60); var seen: [String] = []
    while seen.isEmpty && Date() < end { seen = tree().flatMap { [$0.name, $0.value] }.filter { $0.range(of: w, options: .regularExpression) != nil }; if seen.isEmpty { Thread.sleep(forTimeInterval: 0.5) } }
    guard !seen.isEmpty else { print(dump(tree())); fail("not seen: \(w)") }; print("seen: " + Array(Set(seen)).sorted().joined(separator: " | ").replacingOccurrences(of: "\n", with: " / "))
  case "menu": // an item of the menu bar, as a person chooses it
    let w = next(); front(); func item(_ e: AXUIElement, _ depth: Int) -> AXUIElement? { if text(attr(e, "AXRole")) == "AXMenuItem" && text(attr(e, "AXTitle")).contains(w) { return e }; if depth > 6 { return nil }; for c in (attr(e, "AXChildren") as? [AXUIElement]) ?? [] { if let f = item(c, depth + 1) { return f } }; return nil }
    guard let bar = attr(app, "AXMenuBar"), let found = item(bar as! AXUIElement, 0) else { fail("no menu item \(w)") }
    guard AXUIElementPerformAction(found, kAXPressAction as CFString) == .success else { fail("the menu item \(w) does not react") }; Thread.sleep(forTimeInterval: 0.8)
  case "wait": Thread.sleep(forTimeInterval: Double(next()) ?? 1)
  case "key":
    let parts = next().split(separator: "+").map(String.init); front()
    guard let code = codes[parts.last!] else { fail("unknown key") }
    for down in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!; e.flags = (parts.contains("cmd") ? CGEventFlags.maskCommand : []).union(parts.contains("shift") ? .maskShift : []); e.post(tap: .cghidEventTap); Thread.sleep(forTimeInterval: 0.08) }
    Thread.sleep(forTimeInterval: 0.8)
  case "tour":
    let dir = next(); try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
    for (k, n) in tabs().enumerated() {
      guard let now = tabs().first(where: { $0.name == n.name }) else { continue }
      click(now); Thread.sleep(forTimeInterval: 0.6)
      let base = "\(dir)/\(String(format: "%02d", k + 1))-\(n.name.prefix(24).map { $0.isLetter || $0.isNumber || $0 == "." ? String($0) : "-" }.joined())"
      let t = tree(); try? dump(t).write(toFile: base + ".txt", atomically: true, encoding: .utf8); shot(base + ".png")
      print("tab '\(n.name)': " + t.filter { $0.value.contains("Drill") || $0.value.contains("page ") || $0.value.contains("ext box") || $0.name.contains("note") }.map { "\($0.name)=\($0.value.replacingOccurrences(of: "\n", with: " / "))" }.joined(separator: " ;; "))
    }
  default: fail("unknown step " + step)
  }
}
