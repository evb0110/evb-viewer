import Foundation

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
