// Which applications the system would open this file with. Reads only.
import AppKit
let file = URL(fileURLWithPath: CommandLine.arguments[1])
print("default for \(file.lastPathComponent): \(NSWorkspace.shared.urlForApplication(toOpen: file)?.path ?? "none")")
for app in NSWorkspace.shared.urlsForApplications(toOpen: file) where app.path.contains("EVB") {
  print("offers: \(app.path) \(Bundle(url: app)?.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?")")
}
