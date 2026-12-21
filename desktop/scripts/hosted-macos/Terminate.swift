import AppKit
import ApplicationServices
import Carbon.HIToolbox
import Vision

// W42. AppKit's quit Apple event is what Dock-menu Quit, logout, restart and
// shutdown send. It must take the reader's quit with its unsaved-changes
// prompt, and SIGTERM must preserve the note for the next start.
private let note = "W42 Dock quit note"

private func shows(_ image: CGImage, _ words: String) throws -> Bool {
  let request = VNRecognizeTextRequest()
  request.recognitionLanguages = ["en-US"]
  request.recognitionLevel = .accurate
  try VNImageRequestHandler(cgImage: image).perform([request])
  let text = (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }.joined(
    separator: " ")
  return text.localizedCaseInsensitiveContains(words)
}

/// A drafts file of the profile's store holds the note.
private func stored(_ home: URL) -> Bool {
  let documents = home.appendingPathComponent("document-store/documents")
  guard let files = FileManager.default.enumerator(at: documents, includingPropertiesForKeys: nil)
  else { return false }
  return files.contains { item in
    guard let url = item as? URL, let data = try? Data(contentsOf: url) else { return false }
    return data.range(of: Data(note.utf8)) != nil
  }
}

extension Viewer {
  func plain(_ key: Int) async throws {
    try require(child.isRunning, "key target exited")
    for down in [true, false] {
      guard let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(key), keyDown: down)
      else { throw Failure("keyboard event") }
      e.flags = []
      e.postToPid(pid)
    }
    try await pause(100)
  }

  func frontmost() async throws {
    try prepareInput(app)
    _ = try await ready("frontmost viewer") {
      attribute(self.app, "AXFrontmost") as? Bool == true ? true : nil
    }
  }

  /// An unsaved sticky note, open in its editor.
  func draftNote() async throws {
    let rest = try await event("rest")
    try await frontmost()
    try await key(kVK_ANSI_N, shift: true)
    let tool = try await event("tool", after: rest.end)
    let placing = try await event("rest", after: tool.end)
    let at = try await pagePoint(140, 550, in: placing.item)
    try await pointer(.mouseMoved, at)
    try await pointer(.leftMouseDown, at)
    try await pointer(.leftMouseUp, at)
    _ = try await event("note-draft", after: placing.end)
    try await paste(note)
  }

  /// The quit Apple event, as the Dock menu sends it.
  func quitEvent() throws {
    guard let running = NSRunningApplication(processIdentifier: pid) else {
      throw Failure("no running application for the viewer")
    }
    try require(running.terminate(), "the quit Apple event was not sent")
  }

  func exited(within seconds: Double) async throws -> Int32 {
    let deadline = Date().addingTimeInterval(seconds)
    while child.isRunning && Date() < deadline { try await pause(50) }
    try require(!child.isRunning, "still running after \(seconds) s")
    try require(child.terminationReason == .exit, "ended by a signal")
    return child.terminationStatus
  }
}

extension Milestone {
  func terminate() async throws {
    let file = fixture("marked-two-page.pdf")
    do {
      let clean = try Viewer(self, file, log: "quit-clean", workspace: true)
      defer { clean.finish() }
      try await clean.event("rest")
      try clean.quitEvent()
      let status = try await clean.exited(within: 10)
      try require(status == 0, "clean quit status \(status)")
      print("PASS the quit Apple event ends a clean session")
    }

    let viewer = try Viewer(self, file, log: "quit-unsaved", workspace: true)
    defer { viewer.finish() }
    try await viewer.draftNote()
    try viewer.quitEvent()
    try await pause(2500)
    try require(viewer.child.isRunning, "the quit Apple event ended an unsaved session")
    let prompt = try await viewer.capture("quit-prompt")
    let asked = try shows(prompt, "unsaved changes")
    try require(asked, "no unsaved-changes prompt")
    try require(stored(viewer.home), "the note is not in the store while the prompt waits")
    print("PASS the quit Apple event waits at the unsaved-changes prompt; the note is stored")

    try await viewer.plain(kVK_Escape)
    try await pause(2000)
    try require(viewer.child.isRunning, "cancelling the prompt did not keep the app")
    try await viewer.frontmost()
    _ = try await viewer.ready("the note editor after Cancel") {
      field(viewer.app) == note ? true : nil
    }
    let kept = try await viewer.capture("quit-cancelled")
    let stillAsked = try shows(kept, "unsaved changes")
    try require(!stillAsked, "the prompt stayed after Cancel")
    print("PASS Cancel answers AppKit and the reader keeps working")

    try viewer.quitEvent()
    try await pause(1500)
    try require(viewer.child.isRunning, "the second quit Apple event ended an unsaved session")
    viewer.child.terminate()
    let status = try await viewer.exited(within: 6)
    try require(status == 0, "SIGTERM status \(status)")
    try require(stored(viewer.home), "SIGTERM lost the note")
    print("PASS SIGTERM during a waiting quit preserves the note and exits")

    let restored = try Viewer(self, nil, log: "quit-restored", workspace: true, home: viewer.home)
    defer { restored.finish() }
    try await restored.event("restored")
    try await restored.event("rest")
    try await restored.frontmost()
    _ = try await restored.ready("the restored note") { field(restored.app) == note ? true : nil }
    _ = try await restored.capture("quit-restored")
    print("PASS the next start restores the unsaved note")
  }
}
