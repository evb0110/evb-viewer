import AppKit
import ApplicationServices
import Darwin
import PDFKit

enum ScalingOption: String {
    case shrinkToFit = "shrink-to-fit"
    case fit = "fit"
    case actualSize = "actual-size"

    var pdfKitMode: PDFPrintScalingMode {
        switch self {
        case .shrinkToFit:
            return .pageScaleDownToFit
        case .fit:
            return .pageScaleToFit
        case .actualSize:
            return .pageScaleNone
        }
    }
}

enum OrientationOption: String {
    case auto = "auto"
    case portrait = "portrait"
    case landscape = "landscape"
}

let usageMessage = "usage: pdf-print-dialog [--save-to <output>] [--title <title>] [--scaling shrink-to-fit|fit|actual-size] [--orientation auto|portrait|landscape] [--] <path>\n"

func failUsage() -> Never {
    FileHandle.standardError.write(Data(usageMessage.utf8))
    exit(64)
}

let arguments = Array(CommandLine.arguments.dropFirst())
if arguments.count == 1 && arguments[0] == "--version" {
    print("evb-pdf-print-dialog 1")
    exit(0)
}

var saveURL: URL? = nil
var jobTitle: String? = nil
var scaling: ScalingOption = .shrinkToFit
var orientation: OrientationOption = .auto
var sourcePath: String? = nil

var index = 0
var optionsEnded = false
while index < arguments.count {
    let arg = arguments[index]
    if !optionsEnded && arg == "--" {
        optionsEnded = true
        index += 1
        continue
    }
    if !optionsEnded && arg.hasPrefix("--") {
        guard index + 1 < arguments.count else {
            failUsage()
        }
        let value = arguments[index + 1]
        switch arg {
        case "--save-to":
            if saveURL != nil {
                failUsage()
            }
            saveURL = URL(fileURLWithPath: value)
        case "--title":
            if jobTitle != nil {
                failUsage()
            }
            jobTitle = value
        case "--scaling":
            guard let parsed = ScalingOption(rawValue: value) else {
                failUsage()
            }
            scaling = parsed
        case "--orientation":
            guard let parsed = OrientationOption(rawValue: value) else {
                failUsage()
            }
            orientation = parsed
        default:
            failUsage()
        }
        index += 2
        continue
    }
    if sourcePath != nil {
        failUsage()
    }
    sourcePath = arg
    index += 1
}

guard let sourcePath else {
    failUsage()
}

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
}

let application = NSApplication.shared
application.setActivationPolicy(.accessory)
let printInfo = NSPrintInfo.shared.copy() as! NSPrintInfo
if let saveURL {
    printInfo.jobDisposition = .save
    printInfo.dictionary()[NSPrintInfo.AttributeKey.jobSavingURL] = saveURL
}
let autoRotate: Bool
switch orientation {
case .auto:
    autoRotate = true
case .portrait:
    printInfo.orientation = .portrait
    autoRotate = false
case .landscape:
    printInfo.orientation = .landscape
    autoRotate = false
}

guard let operation = document.printOperation(
    for: printInfo,
    scalingMode: scaling.pdfKitMode,
    autoRotate: autoRotate
) else {
    FileHandle.standardError.write(Data("unable to create print operation\n".utf8))
    exit(66)
}

if let jobTitle, !jobTitle.isEmpty {
    operation.jobTitle = jobTitle
} else {
    operation.jobTitle = sourceURL.lastPathComponent
}

var panelOptions = operation.printPanel.options
panelOptions.insert(.showsPaperSize)
if !autoRotate {
    panelOptions.insert(.showsOrientation)
}
operation.printPanel.options = panelOptions

operation.showsPrintPanel = saveURL == nil
operation.showsProgressPanel = saveURL == nil
if saveURL == nil {
    application.activate(ignoringOtherApps: true)
}

let completed = operation.run()
if completed {
    if let saveURL, !FileManager.default.fileExists(atPath: saveURL.path) {
        FileHandle.standardError.write(Data("print failed: output file was not written\n".utf8))
        exit(1)
    }
    exit(0)
}

let sessionError = PMSessionError(PMPrintSession(operation.printInfo.pmPrintSession()))
let disposition = operation.printInfo.jobDisposition
let userCancelled: Bool
if saveURL != nil {
    // `--save-to` runs without any panel, so an incomplete run is always a failure.
    userCancelled = false
} else if sessionError == OSStatus(kPMCancel) || sessionError == OSStatus(userCanceledErr) {
    userCancelled = true
} else if sessionError != noErr {
    userCancelled = false
} else {
    // Without a PrintCore error, AppKit cancels the panel either by updating
    // `jobDisposition` to `.cancel` or leaving `.spool` untouched before spooling.
    userCancelled = disposition == .cancel || disposition == .spool
}

if userCancelled {
    exit(2)
}

if sessionError != noErr {
    FileHandle.standardError.write(Data("print failed (OSStatus \(sessionError))\n".utf8))
} else {
    FileHandle.standardError.write(Data("print failed\n".utf8))
}
exit(1)
