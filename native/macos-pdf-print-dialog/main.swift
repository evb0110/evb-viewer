import AppKit
import ApplicationServices
import Darwin
import PDFKit

func usage() -> Never {
    FileHandle.standardError.write(
        Data("usage: pdf-print-dialog [--layout] [--actual-size] [--title <title>] [--save-to <output>] <path>\n".utf8)
    )
    exit(64)
}

let arguments = Array(CommandLine.arguments.dropFirst())
if arguments == ["--version"] {
    print("evb-pdf-print-dialog 1")
    exit(0)
}

var layout = false
var actualSize = false
var saveURL: URL?
var jobTitle: String?
var sourcePath: String?
var index = 0
var optionsDone = false
while index < arguments.count {
    let arg = arguments[index]
    if !optionsDone {
        switch arg {
        case "--":
            optionsDone = true
            index += 1
            continue
        case "--layout":
            layout = true
            index += 1
            continue
        case "--actual-size":
            actualSize = true
            index += 1
            continue
        case "--save-to":
            guard saveURL == nil, index + 1 < arguments.count else { usage() }
            saveURL = URL(fileURLWithPath: arguments[index + 1])
            index += 2
            continue
        case "--title":
            guard jobTitle == nil, index + 1 < arguments.count else { usage() }
            jobTitle = arguments[index + 1]
            index += 2
            continue
        default:
            if arg.hasPrefix("-") {
                usage()
            }
        }
    }
    guard sourcePath == nil else { usage() }
    sourcePath = arg
    index += 1
}
guard let sourcePath else { usage() }

let sourceURL = URL(fileURLWithPath: sourcePath)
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
    let parentPath = saveURL.deletingLastPathComponent().path
    var parentIsDir = ObjCBool(false)
    guard FileManager.default.fileExists(atPath: parentPath, isDirectory: &parentIsDir),
        parentIsDir.boolValue,
        FileManager.default.isWritableFile(atPath: parentPath)
    else {
        FileHandle.standardError.write(Data("--save-to parent directory is not writable\n".utf8))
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
}
if let jobTitle, !jobTitle.isEmpty {
    operation.jobTitle = jobTitle
} else if layout {
    operation.jobTitle = "PDF (\(document.pageCount))"
}
operation.showsPrintPanel = saveURL == nil
operation.showsProgressPanel = saveURL == nil
if saveURL == nil {
    application.activate(ignoringOtherApps: true)
}
if operation.run() {
    exit(0)
}
let sessionError = PMSessionError(PMPrintSession(operation.printInfo.pmPrintSession()))
let cancelled = saveURL == nil && (
    sessionError == OSStatus(noErr)
        || sessionError == OSStatus(kPMCancel)
        || sessionError == OSStatus(userCanceledErr)
)
if cancelled {
    exit(2)
}
FileHandle.standardError.write(Data("print operation failed (\(sessionError))\n".utf8))
exit(67)
