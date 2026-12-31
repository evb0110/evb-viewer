import AppKit
import Darwin
import PDFKit

var arguments = CommandLine.arguments
if arguments.count == 2 && arguments[1] == "--version" {
    print("evb-pdf-print-dialog 1")
    exit(0)
}
let actualSize = arguments.count > 2 && arguments[1] == "--actual-size"
if actualSize {
    arguments.remove(at: 1)
}
// `--save-to <output>` prints to that PDF file without showing any panel.
let saveURL = arguments.count == 4 && arguments[1] == "--save-to"
    ? URL(fileURLWithPath: arguments[2])
    : nil
let layout = arguments.count == 3 && arguments[1] == "--layout"
guard arguments.count == 2 || saveURL != nil || layout else {
    FileHandle.standardError.write(Data("usage: pdf-print-dialog [--actual-size] [--save-to <output>] <path>\n".utf8))
    exit(64)
}

let sourceURL = URL(fileURLWithPath: arguments[arguments.count - 1])
guard let document = PDFDocument(url: sourceURL) else {
    FileHandle.standardError.write(Data("unable to open PDF\n".utf8))
    exit(65)
}
// This helper can also be invoked directly. A dangling symlink occupies
// the output name even when it has no target.
if let saveURL {
    var metadata = stat()
    guard lstat(saveURL.path, &metadata) == -1 && errno == ENOENT else {
        FileHandle.standardError.write(Data("--save-to needs a new file\n".utf8))
        exit(73)
    }
}
let application = NSApplication.shared
application.setActivationPolicy(.accessory)
let printInfo = NSPrintInfo.shared.copy() as! NSPrintInfo
if layout {
    let settings = printInfo.dictionary()
    settings[NSPrintInfo.AttributeKey.allPages] = true
    settings[NSPrintInfo.AttributeKey.firstPage] = 1
    settings[NSPrintInfo.AttributeKey.lastPage] = document.pageCount
    settings[NSPrintInfo.AttributeKey.pagesAcross] = 1
    settings[NSPrintInfo.AttributeKey.pagesDown] = 1
}
if let saveURL {
    printInfo.jobDisposition = .save
    printInfo.dictionary()[NSPrintInfo.AttributeKey.jobSavingURL] = saveURL
}
guard let operation = document.printOperation(
    for: printInfo,
    scalingMode: actualSize ? .pageScaleNone : .pageScaleToFit,
    autoRotate: true
) else {
    FileHandle.standardError.write(Data("unable to create print operation\n".utf8))
    exit(66)
}

if layout {
    operation.printPanel.options.remove([.showsPageRange, .showsPrintSelection])
    operation.jobTitle = "PDF (\(document.pageCount))"
}
operation.showsPrintPanel = saveURL == nil
operation.showsProgressPanel = saveURL == nil
if saveURL == nil {
    application.activate(ignoringOtherApps: true)
}
let completed = operation.run()
exit(completed ? 0 : 2)
