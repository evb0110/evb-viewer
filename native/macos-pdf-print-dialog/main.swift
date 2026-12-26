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
// Electron passes no scale. Native callers explicitly request shrink-to-fit.
var scaling: ScalingOption = .fit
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

// At 1:1 the hardware margins determine both the centre and the limit.
// Check all selected sheets before starting a job, including the blank cover slot.
final class ActualSizeView: NSView {
    let pdf: PDFDocument
    let rotate: Bool

    init(_ pdf: PDFDocument, _ info: NSPrintInfo, rotate: Bool) {
        self.pdf = pdf
        self.rotate = rotate
        super.init(frame: NSRect(origin: .zero, size: info.paperSize))
    }

    required init?(coder: NSCoder) { return nil }

    override func knowsPageRange(_ range: NSRangePointer) -> Bool {
        range.pointee = NSRange(location: 1, length: pdf.pageCount)
        return true
    }

    override func rectForPage(_ page: Int) -> NSRect { bounds }
    override func locationOfPrintRect(_ rect: NSRect) -> NSPoint { .zero }

    func placement(_ page: PDFPage, in area: CGRect) -> (CGSize, Bool)? {
        let box = page.bounds(for: .cropBox)
        let size = box.applying(page.transform(for: .cropBox)).standardized.size
        if size.width <= area.width && size.height <= area.height {
            return (size, false)
        }
        if rotate && size.height <= area.width && size.width <= area.height {
            return (CGSize(width: size.height, height: size.width), true)
        }
        return nil
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let job = NSPrintOperation.current, let context = NSGraphicsContext.current?.cgContext,
              let page = pdf.page(at: job.currentPage - 1) else { return }
        let area = job.printInfo.imageablePageBounds
        guard let (size, turned) = placement(page, in: area) else { return }
        context.saveGState()
        context.translateBy(x: area.midX - size.width / 2, y: area.midY - size.height / 2)
        if turned {
            context.translateBy(x: size.width, y: 0)
            context.rotate(by: .pi / 2)
        }
        page.draw(with: .cropBox, to: context)
        context.restoreGState()
    }
}

let operation: NSPrintOperation
if scaling == .actualSize {
    let view = ActualSizeView(document, printInfo, rotate: autoRotate)
    operation = NSPrintOperation(view: view, printInfo: printInfo)
} else if let job = document.printOperation(
    for: printInfo, scalingMode: scaling.pdfKitMode, autoRotate: autoRotate
) {
    operation = job
} else {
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

operation.showsPrintPanel = false
operation.showsProgressPanel = saveURL == nil
if saveURL == nil {
    application.activate(ignoringOtherApps: true)
    let response = operation.printPanel.runModal(with: operation.printInfo)
    if response != NSApplication.ModalResponse.OK.rawValue { exit(2) }
}

if let view = operation.view as? ActualSizeView {
    let info = operation.printInfo
    view.setFrameSize(info.paperSize)
    info.scalingFactor = 1
    info.leftMargin = 0
    info.rightMargin = 0
    info.topMargin = 0
    info.bottomMargin = 0
    let settings = info.dictionary()
    let all = (settings[NSPrintInfo.AttributeKey.allPages] as? Bool) ?? true
    let first = all ? 1 : (settings[NSPrintInfo.AttributeKey.firstPage] as? Int ?? 1)
    let last = all ? document.pageCount : (settings[NSPrintInfo.AttributeKey.lastPage] as? Int ?? document.pageCount)
    for index in 0..<document.pageCount where index + 1 >= first && index + 1 <= last {
        guard let page = document.page(at: index), view.placement(page, in: info.imageablePageBounds) != nil else {
            FileHandle.standardError.write(Data("Actual size exceeds the printable area on sheet \(index + 1)\n".utf8))
            exit(3)
        }
    }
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
// The panel has already been accepted. An unexplained failure while
// spooling is not evidence of cancellation.
if saveURL == nil && (sessionError == OSStatus(kPMCancel) || sessionError == OSStatus(userCanceledErr)) {
    exit(2)
}

if sessionError != noErr {
    FileHandle.standardError.write(Data("print failed (OSStatus \(sessionError))\n".utf8))
} else {
    FileHandle.standardError.write(Data("print failed\n".utf8))
}
exit(1)
