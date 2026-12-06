import {renameSync, writeFileSync} from 'node:fs';
import type {
    IDesktopPageOpsReplyMap,
    IExtractMrcDecodedInstructions,
    IExtractMrcLayerInstructions,
    IScanCleanupRasterInstructions,
    TDesktopPageOpsKind,
    TDesktopPageOpsMutations,
    TDesktopPageOpsRequest,
    TScanCleanupInspectSelector,
} from '@contracts/desktopPdfPageOps';
import type {IPdfNativeTextBoxAppearanceRequest} from '@contracts/electronApiDocuments';
import {isRecord} from '@contracts/runtimeGuards';
import {
    createTempSiblingPath,
    executeDesktopPageOpsRequest,
    PdfPageOpsNativeError,
    readBoundedSidecarBytes,
    type IPageOpsProcessResult,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';

export type {IPageOpsProcessResult};

/**
 * PW-09b DELETES THIS MODULE. It translates the retired `evb-pdf-page-ops`
 * argv into typed Desktop PageOps requests for the callers that still speak
 * argv (Scan Cleanup through `runNativeToolCommand`, and diagnostic scripts),
 * runs the typed runner, and serializes the old stdout. New callers use
 * `runDesktopPageOpsWasm(wasmPath, request)` directly.
 */

const MAX_COLLECTION_ITEMS = 100_000;
const MAX_PATH_INPUT_PDF_PAGES = 1_000_000;
const MAX_U32 = 0xffff_ffff;
const textDecoder = new TextDecoder();

function readPagesFile(filePath: string, maxItems: number): number[] {
    const raw = readBoundedSidecarBytes(filePath, 'page selection file');
    const text = textDecoder.decode(raw);
    const pages: number[] = [];
    const lines = text.split(/\r?\n/u);
    for (let index = 0; index < lines.length; index += 1) {
        const trimmed = lines[index]!.trim();
        if (trimmed.length === 0) {
            continue;
        }
        const dashIndex = trimmed.indexOf('-');
        const firstText = dashIndex >= 0 ? trimmed.slice(0, dashIndex).trim() : trimmed;
        const lastText = dashIndex >= 0 ? trimmed.slice(dashIndex + 1).trim() : trimmed;
        if (!/^\d+$/u.test(firstText) || !/^\d+$/u.test(lastText)) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid page number on line ${index + 1}`);
        }
        const first = Number(firstText);
        const last = Number(lastText);
        if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first <= 0 || last < first || last > 0xffff_ffff) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid page number on line ${index + 1}`);
        }
        for (let page = first; page <= last; page += 1) {
            if (pages.length >= maxItems) {
                throw new PdfPageOpsNativeError('too-large', `Page selection exceeds the ${maxItems}-item admission ceiling`);
            }
            pages.push(page);
        }
    }
    if (pages.length === 0) {
        throw new PdfPageOpsNativeError('invalid-request', 'At least one page must be selected');
    }
    return pages;
}

interface IParsedCliArgs {
    command: string;
    inputPath: string;
    outputPath?: string;
    sources: string[];
    afterPage?: number;
    pagesFile?: string;
    pagesCsv?: string;
    pagesRange?: string;
    requestJson?: string;
    mutationsFile?: string;
    identityBindingsFile?: string;
    passwordFile?: string;
    metadataFile?: string;
    instructionsFile?: string;
    modifiedAt?: string;
    pageNumber?: number;
    top?: number;
    bottom?: number;
    left?: number;
    right?: number;
    physical: boolean;
    append: boolean;
    appendInPlace: boolean;
    metadataOnly: boolean;
    strict: boolean;
    withMarkers: boolean;
    markersOnly: boolean;
    withEvbOcrText: boolean;
    stripEvbOcrIncrement: boolean;
    sessionId?: number;
    closeSession?: number;
    viewMode?: string;
    orientation?: string;
    backgroundOutputPath?: string;
    foregroundOutputPath?: string;
    selectionMaskOutputPath?: string;
    backgroundFormat?: 'png' | 'ppm';
    keepPartials: boolean;
}

function parseNonNegativeFloatFlag(flag: string, raw: string): number {
    const value = Number(raw);
    if (!Number.isFinite(value) || value < 0) {
        throw new PdfPageOpsNativeError('invalid-request', `Invalid ${flag} value: ${raw}`);
    }
    return value;
}

function parseDesktopPageOpsCliArgs(args: readonly string[]): IParsedCliArgs {
    if (args.length === 0) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing command');
    }
    const command = args[0]!;
    let inputPath: string | undefined;
    let outputPath: string | undefined;
    const sources: string[] = [];
    let afterPage: number | undefined;
    let pagesFile: string | undefined;
    let pagesCsv: string | undefined;
    let pagesRange: string | undefined;
    let requestJson: string | undefined;
    let mutationsFile: string | undefined;
    let identityBindingsFile: string | undefined;
    let passwordFile: string | undefined;
    let metadataFile: string | undefined;
    let instructionsFile: string | undefined;
    let modifiedAt: string | undefined;
    let pageNumber: number | undefined;
    let top: number | undefined;
    let bottom: number | undefined;
    let left: number | undefined;
    let right: number | undefined;
    let physical = false;
    let append = false;
    let appendInPlace = false;
    let metadataOnly = false;
    let strict = false;
    let withMarkers = false;
    let markersOnly = false;
    let withEvbOcrText = false;
    let stripEvbOcrIncrement = false;
    let sessionId: number | undefined;
    let closeSession: number | undefined;
    let viewMode: string | undefined;
    let orientation: string | undefined;
    let backgroundOutputPath: string | undefined;
    let foregroundOutputPath: string | undefined;
    let selectionMaskOutputPath: string | undefined;
    let backgroundFormat: 'png' | 'ppm' | undefined;
    let keepPartials = false;

    const nextValue = (flag: string, index: number) => {
        if (index + 1 >= args.length) {
            throw new PdfPageOpsNativeError('invalid-request', `Missing ${flag} value`);
        }
        return args[index + 1]!;
    };

    for (let i = 1; i < args.length; i += 1) {
        const arg = args[i]!;
        switch (arg) {
            case '--input':
                inputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--output':
                outputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--source':
                sources.push(nextValue(arg, i));
                i += 1;
                break;
            case '--after-page': {
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue < 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --after-page value: ${raw}`);
                }
                afterPage = parsedValue;
                i += 1;
                break;
            }
            case '--pages-file':
                pagesFile = nextValue(arg, i);
                i += 1;
                break;
            case '--pages':
                if (command !== 'inspect-scan-cleanup-pdf') {
                    throw new PdfPageOpsNativeError('invalid-request', '--pages is only valid for inspect-scan-cleanup-pdf');
                }
                pagesCsv = nextValue(arg, i);
                i += 1;
                break;
            case '--pages-range':
                if (command !== 'inspect-scan-cleanup-pdf') {
                    throw new PdfPageOpsNativeError('invalid-request', '--pages-range is only valid for inspect-scan-cleanup-pdf');
                }
                pagesRange = nextValue(arg, i);
                i += 1;
                break;
            case '--request-json':
                if (command !== 'extract-mrc-layer' && command !== 'render-scan-cleanup-raster' && command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--request-json is only valid for extract-mrc-layer, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                requestJson = nextValue(arg, i);
                i += 1;
                break;
            case '--background-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--background-output is only valid for extract-mrc-decoded');
                }
                backgroundOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--foreground-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--foreground-output is only valid for extract-mrc-decoded');
                }
                foregroundOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--selection-mask-output':
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--selection-mask-output is only valid for extract-mrc-decoded');
                }
                selectionMaskOutputPath = nextValue(arg, i);
                i += 1;
                break;
            case '--background-format': {
                if (command !== 'extract-mrc-decoded') {
                    throw new PdfPageOpsNativeError('invalid-request', '--background-format is only valid for extract-mrc-decoded');
                }
                const rawFormat = nextValue(arg, i);
                if (rawFormat !== 'png' && rawFormat !== 'ppm') {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --background-format value: ${rawFormat}`);
                }
                backgroundFormat = rawFormat;
                i += 1;
                break;
            }
            case '--keep-partials':
                if (command !== 'extract-mrc-decoded' && command !== 'render-scan-cleanup-raster') {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--keep-partials is only valid for render-scan-cleanup-raster and extract-mrc-decoded',
                    );
                }
                keepPartials = true;
                break;
            case '--mutations-file':
                mutationsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--identity-bindings-file':
                identityBindingsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--password-file':
                if (command !== 'decrypt') {
                    throw new PdfPageOpsNativeError('invalid-request', '--password-file is only valid for decrypt');
                }
                passwordFile = nextValue(arg, i);
                i += 1;
                break;
            case '--metadata-file':
                metadataFile = nextValue(arg, i);
                i += 1;
                break;
            case '--instructions-file':
                instructionsFile = nextValue(arg, i);
                i += 1;
                break;
            case '--modified-at':
                modifiedAt = nextValue(arg, i);
                i += 1;
                break;
            case '--page':
            case '--page-number': {
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', 'Page number must be a positive 32-bit integer');
                }
                pageNumber = parsedValue;
                i += 1;
                break;
            }
            case '--top':
                top = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--bottom':
                bottom = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--left':
                left = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--right':
                right = parseNonNegativeFloatFlag(arg, nextValue(arg, i));
                i += 1;
                break;
            case '--physical':
                physical = true;
                break;
            case '--annotation-ownership-cache':
                if (command !== 'save-mutations') {
                    throw new PdfPageOpsNativeError('invalid-request', `Unknown argument: ${arg}`);
                }
                nextValue(arg, i);
                i += 1;
                break;
            case '--qpdf':
            case '--qpdf-path':
                // Accepted for CLI compatibility; WASM does not invoke native qpdf.
                nextValue(arg, i);
                i += 1;
                break;
            case '--with-evb-ocr-text':
                withEvbOcrText = true;
                break;
            case '--strip-evb-ocr-increment':
                stripEvbOcrIncrement = true;
                break;
            case '--session-id': {
                if (
                    command !== 'ocr-text-visibility' &&
                    command !== 'inspect-scan-cleanup-pdf' &&
                    command !== 'render-scan-cleanup-raster' &&
                    command !== 'extract-mrc-decoded'
                ) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--session-id is only valid for ocr-text-visibility, inspect-scan-cleanup-pdf, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --session-id value: ${raw}`);
                }
                sessionId = parsedValue;
                i += 1;
                break;
            }
            case '--close-session': {
                if (
                    command !== 'ocr-text-visibility' &&
                    command !== 'inspect-scan-cleanup-pdf' &&
                    command !== 'render-scan-cleanup-raster' &&
                    command !== 'extract-mrc-decoded'
                ) {
                    throw new PdfPageOpsNativeError(
                        'invalid-request',
                        '--close-session is only valid for ocr-text-visibility, inspect-scan-cleanup-pdf, render-scan-cleanup-raster, and extract-mrc-decoded',
                    );
                }
                const raw = nextValue(arg, i);
                const parsedValue = Number(raw);
                if (!/^\d+$/u.test(raw) || !Number.isSafeInteger(parsedValue) || parsedValue <= 0 || parsedValue > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid --close-session value: ${raw}`);
                }
                closeSession = parsedValue;
                i += 1;
                break;
            }
            case '--append':
                append = true;
                break;
            case '--append-in-place':
                appendInPlace = true;
                break;
            case '--metadata-only':
                metadataOnly = true;
                break;
            case '--strict':
                strict = true;
                break;
            case '--with-markers':
                withMarkers = true;
                break;
            case '--markers-only':
                markersOnly = true;
                break;
            case '--view-mode':
                viewMode = nextValue(arg, i);
                i += 1;
                break;
            case '--orientation':
                orientation = nextValue(arg, i);
                i += 1;
                break;
            default:
                throw new PdfPageOpsNativeError('invalid-request', `Unknown argument: ${arg}`);
        }
    }

    if (metadataOnly && command !== 'page-sizes') {
        throw new PdfPageOpsNativeError('invalid-request', '--metadata-only is only valid for page-sizes');
    }
    if (strict && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--strict is only valid for pdf-conformance');
    }
    if (withMarkers && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--with-markers is only valid for pdf-conformance');
    }
    if (markersOnly && command !== 'pdf-conformance' && command !== 'conformance') {
        throw new PdfPageOpsNativeError('invalid-request', '--markers-only is only valid for pdf-conformance');
    }
    if (markersOnly && (strict || withMarkers)) {
        throw new PdfPageOpsNativeError('invalid-request', '--markers-only cannot be combined with --strict or --with-markers');
    }
    if (appendInPlace && (!append || command !== 'save-mutations')) {
        throw new PdfPageOpsNativeError('invalid-request', '--append-in-place requires --append on save-mutations');
    }
    if (sources.length > 1 && command !== 'merge-pages') {
        throw new PdfPageOpsNativeError('invalid-request', '--source is repeatable only for merge-pages');
    }
    if (identityBindingsFile !== undefined && command !== 'save-mutations') {
        throw new PdfPageOpsNativeError('invalid-request', '--identity-bindings-file is only valid for save-mutations');
    }
    if (!inputPath && closeSession === undefined) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing --input value');
    }

    return {
        command,
        inputPath: inputPath ?? '',
        ...(outputPath === undefined ? {} : {outputPath}),
        sources,
        ...(afterPage === undefined ? {} : {afterPage}),
        ...(pagesFile === undefined ? {} : {pagesFile}),
        ...(pagesCsv === undefined ? {} : {pagesCsv}),
        ...(pagesRange === undefined ? {} : {pagesRange}),
        ...(requestJson === undefined ? {} : {requestJson}),
        ...(mutationsFile === undefined ? {} : {mutationsFile}),
        ...(identityBindingsFile === undefined ? {} : {identityBindingsFile}),
        ...(passwordFile === undefined ? {} : {passwordFile}),
        ...(metadataFile === undefined ? {} : {metadataFile}),
        ...(instructionsFile === undefined ? {} : {instructionsFile}),
        ...(modifiedAt === undefined ? {} : {modifiedAt}),
        ...(pageNumber === undefined ? {} : {pageNumber}),
        ...(top === undefined ? {} : {top}),
        ...(bottom === undefined ? {} : {bottom}),
        ...(left === undefined ? {} : {left}),
        ...(right === undefined ? {} : {right}),
        physical,
        append,
        appendInPlace,
        metadataOnly,
        strict,
        withMarkers,
        markersOnly,
        withEvbOcrText,
        stripEvbOcrIncrement,
        ...(sessionId === undefined ? {} : {sessionId}),
        ...(closeSession === undefined ? {} : {closeSession}),
        ...(viewMode === undefined ? {} : {viewMode}),
        ...(orientation === undefined ? {} : {orientation}),
        ...(backgroundOutputPath === undefined ? {} : {backgroundOutputPath}),
        ...(foregroundOutputPath === undefined ? {} : {foregroundOutputPath}),
        ...(selectionMaskOutputPath === undefined ? {} : {selectionMaskOutputPath}),
        ...(backgroundFormat === undefined ? {} : {backgroundFormat}),
        keepPartials,
    };
}

function requireOutputPath(parsed: IParsedCliArgs): string {
    if (!parsed.outputPath) {
        throw new PdfPageOpsNativeError('invalid-request', 'Missing --output value');
    }
    return parsed.outputPath;
}

function requireFlag(value: string | undefined, flag: string): string {
    if (value === undefined) {
        throw new PdfPageOpsNativeError('invalid-request', `Missing ${flag} value`);
    }
    return value;
}

function readJsonObjectFile(filePath: string, label: string): Record<string, unknown> {
    const raw = readBoundedSidecarBytes(filePath, label);
    return parseJsonObject(textDecoder.decode(raw), label);
}

function parseJsonObject(text: string, label: string): Record<string, unknown> {
    let parsed: unknown;
    try {
        parsed = JSON.parse(text);
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Invalid ${label} JSON: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    if (!isRecord(parsed)) {
        throw new PdfPageOpsNativeError('invalid-request', `Invalid ${label} JSON: Request must be a JSON object`);
    }
    return parsed;
}

function readRequestPayload(parsed: IParsedCliArgs, label: string): Record<string, unknown> {
    if (parsed.instructionsFile !== undefined && parsed.requestJson !== undefined) {
        throw new PdfPageOpsNativeError('invalid-request', `${parsed.command} cannot combine --instructions-file and --request-json`);
    }
    return parsed.requestJson !== undefined
        ? parseJsonObject(parsed.requestJson, label)
        : readJsonObjectFile(requireFlag(parsed.instructionsFile, '--instructions-file'), label);
}

function rejectOutput(parsed: IParsedCliArgs) {
    if (parsed.outputPath !== undefined) {
        throw new PdfPageOpsNativeError('invalid-request', `${parsed.command} prints its result on stdout and takes no --output`);
    }
}

function rejectCombinedSession(parsed: IParsedCliArgs) {
    if (parsed.sessionId !== undefined && parsed.closeSession !== undefined) {
        throw new PdfPageOpsNativeError('invalid-request', '--session-id and --close-session cannot be combined');
    }
}

function parseInspectSelector(parsed: IParsedCliArgs): TScanCleanupInspectSelector {
    const selectorCount =
        (parsed.pagesFile !== undefined ? 1 : 0) + (parsed.pagesCsv !== undefined ? 1 : 0) + (parsed.pagesRange !== undefined ? 1 : 0);
    if (selectorCount > 1) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            'inspect-scan-cleanup-pdf accepts at most one of --pages-file, --pages, or --pages-range',
        );
    }
    if (parsed.pagesFile !== undefined) {
        return {kind: 'pages', pages: readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS)};
    }
    if (parsed.pagesCsv !== undefined) {
        const rawItems = parsed.pagesCsv
            .split(',')
            .map((item) => item.trim())
            .filter((item) => item.length > 0);
        if (rawItems.length === 0) {
            throw new PdfPageOpsNativeError('invalid-request', 'At least one page must be selected in --pages');
        }
        if (rawItems.length > MAX_COLLECTION_ITEMS) {
            throw new PdfPageOpsNativeError('too-large', `Page selection exceeds the ${MAX_COLLECTION_ITEMS}-item admission ceiling`);
        }
        return {
            kind: 'pages',
            pages: rawItems.map((item) => {
                const value = Number(item);
                if (!/^\d+$/u.test(item) || !Number.isSafeInteger(value) || value <= 0 || value > MAX_U32) {
                    throw new PdfPageOpsNativeError('invalid-request', `Invalid page number in --pages: ${item}`);
                }
                return value;
            }),
        };
    }
    if (parsed.pagesRange !== undefined) {
        const match = /^(\d+):(\d+)$/u.exec(parsed.pagesRange.trim());
        if (match === null) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid --pages-range value: ${parsed.pagesRange}`);
        }
        const first = Number(match[1]!);
        const last = Number(match[2]!);
        if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first <= 0 || last < first || last > MAX_U32) {
            throw new PdfPageOpsNativeError('invalid-request', `Invalid --pages-range bounds: ${parsed.pagesRange}`);
        }
        return {kind: 'range', first, last};
    }
    return {kind: 'all'};
}

/** File side effects the retired CLI performed after a run. */
interface ILegacyPageOpsEffects {
    identityBindingsFile?: string;
    textBoxAppearance?: {outputPath: string; metadataFile: string};
}

export interface ILegacyPageOpsInvocation {
    request: TDesktopPageOpsRequest;
    effects: ILegacyPageOpsEffects;
}

/** Translates one retired `evb-pdf-page-ops` argv into a typed request. */
export function decodeLegacyPageOpsArgv(args: readonly string[]): ILegacyPageOpsInvocation {
    const parsed = parseDesktopPageOpsCliArgs(args);
    const inputPath = parsed.inputPath;
    const none: ILegacyPageOpsEffects = {};
    const plain = (request: TDesktopPageOpsRequest, effects = none): ILegacyPageOpsInvocation => ({request, effects});
    switch (parsed.command) {
        case 'delete-pages':
        case 'extract-pages':
        case 'reorder-pages': {
            const kind =
                parsed.command === 'delete-pages' ? 'deletePages' : parsed.command === 'extract-pages' ? 'extractPages' : 'reorderPages';
            return plain({
                kind,
                inputPath,
                outputPath: requireOutputPath(parsed),
                pages: readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES),
            });
        }
        case 'insert-pages': {
            const source = parsed.sources[0];
            if (source === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --source value');
            }
            if (parsed.afterPage === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --after-page value');
            }
            return plain({
                kind: 'insertPages',
                inputPath,
                outputPath: requireOutputPath(parsed),
                sourcePaths: [source],
                afterPage: parsed.afterPage,
            });
        }
        case 'merge-pages':
            return plain({kind: 'mergePages', inputPath, outputPath: requireOutputPath(parsed), sourcePaths: parsed.sources});
        case 'save-mutations': {
            const outputPath = requireOutputPath(parsed);
            const mutations = readJsonObjectFile(requireFlag(parsed.mutationsFile, '--mutations-file'), 'native mutations');
            return plain(
                {
                    kind: 'saveMutations',
                    inputPath,
                    outputPath,
                    mutations: mutations as TDesktopPageOpsMutations,
                    modifiedAt: requireFlag(parsed.modifiedAt, '--modified-at'),
                    ...(parsed.sources[0] === undefined ? {} : {appearanceSourcePath: parsed.sources[0]}),
                    mode: parsed.appendInPlace ? 'in-place' : 'staged',
                },
                parsed.identityBindingsFile === undefined ? none : {identityBindingsFile: parsed.identityBindingsFile},
            );
        }
        case 'parse-annotations':
            return plain({
                kind: 'parseAnnotations',
                inputPath,
                outputPath: requireOutputPath(parsed),
                modifiedAt: requireFlag(parsed.modifiedAt, '--modified-at'),
                ...(parsed.pagesFile === undefined ? {} : {pages: readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS)}),
            });
        case 'annotation-index':
        case 'annotation-name-index':
            return plain({kind: 'annotationNameIndex', inputPath, outputPath: requireOutputPath(parsed)});
        case 'embedded-shape-index':
        case 'shape-index':
            return plain({kind: 'embeddedShapeIndex', inputPath, outputPath: requireOutputPath(parsed)});
        case 'page-sizes':
            return plain({
                kind: 'pageSizes',
                inputPath,
                outputPath: requireOutputPath(parsed),
                ...(parsed.metadataOnly ? {metadataOnly: true} : {}),
            });
        case 'crop': {
            if (parsed.top === undefined || parsed.bottom === undefined || parsed.left === undefined || parsed.right === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'crop requires --top, --bottom, --left, and --right');
            }
            return plain({
                kind: 'crop',
                inputPath,
                outputPath: requireOutputPath(parsed),
                pages: readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES),
                margins: {top: parsed.top, bottom: parsed.bottom, left: parsed.left, right: parsed.right},
                ...(parsed.physical ? {physical: true} : {}),
            });
        }
        case 'remove-crop':
            return plain({
                kind: 'removeCrop',
                inputPath,
                outputPath: requireOutputPath(parsed),
                pages: readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_PATH_INPUT_PDF_PAGES),
            });
        case 'page-geometry':
        case 'get-page-geometry':
            rejectOutput(parsed);
            if (parsed.pageNumber === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --page value');
            }
            return plain({kind: 'pageGeometry', inputPath, pageNumber: parsed.pageNumber});
        case 'read-document-catalog':
            rejectOutput(parsed);
            return plain(
                parsed.mutationsFile === undefined
                    ? {kind: 'readCatalog', inputPath}
                    : {
                          kind: 'readCatalogWithMutations',
                          inputPath,
                          mutations: readJsonObjectFile(parsed.mutationsFile, 'native mutations') as TDesktopPageOpsMutations,
                      },
            );
        case 'pdf-conformance':
        case 'conformance':
            rejectOutput(parsed);
            return plain(
                parsed.markersOnly
                    ? {kind: 'conformanceMarkers', inputPath}
                    : {
                          kind: 'conformance',
                          inputPath,
                          ...(parsed.strict ? {strict: true} : {}),
                          ...(parsed.withMarkers ? {withMarkers: true} : {}),
                      },
            );
        case 'append-admission':
            rejectOutput(parsed);
            return plain({kind: 'appendAdmission', inputPath});
        case 'repair-page-tree':
            return plain({kind: 'repairPageTree', inputPath, outputPath: requireOutputPath(parsed)});
        case 'decrypt':
            if (parsed.passwordFile !== undefined) {
                throw new PdfPageOpsNativeError(
                    'invalid-request',
                    'PDF passwords are passed as request bytes; --password-file is no longer accepted',
                );
            }
            return plain({kind: 'decrypt', inputPath, outputPath: requireOutputPath(parsed)});
        case 'ocr-text-visibility':
            rejectOutput(parsed);
            rejectCombinedSession(parsed);
            if (parsed.closeSession !== undefined) {
                return plain({kind: 'closeOcrTextVisibilitySession', sessionId: parsed.closeSession});
            }
            return plain({
                kind: 'ocrTextVisibility',
                inputPath,
                pages: readPagesFile(requireFlag(parsed.pagesFile, '--pages-file'), MAX_COLLECTION_ITEMS),
                ...(parsed.stripEvbOcrIncrement ? {stripEvbOcrIncrement: true} : {}),
                ...(parsed.withEvbOcrText ? {withEvbOcrText: true} : {}),
                ...(parsed.sessionId === undefined ? {} : {sessionId: parsed.sessionId}),
            });
        case 'ocr-text-layer': {
            const instructions = readJsonObjectFile(
                requireFlag(parsed.instructionsFile, '--instructions-file'),
                'ocr-text-layer instructions',
            );
            return plain({
                kind: 'ocrTextLayer',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: instructions as IDesktopPageOpsReplyMapInstructions['ocrTextLayer'],
            });
        }
        case 'recompress-images':
            return plain({
                kind: 'recompressImages',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: readJsonObjectFile(
                    requireFlag(parsed.instructionsFile, '--instructions-file'),
                    'recompress-images instructions',
                ) as unknown as IDesktopPageOpsReplyMapInstructions['recompressImages'],
            });
        case 'replace-page-images':
            return plain({
                kind: 'replacePageImages',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: readJsonObjectFile(
                    requireFlag(parsed.instructionsFile, '--instructions-file'),
                    'replace-page-images instructions',
                ) as unknown as IDesktopPageOpsReplyMapInstructions['replacePageImages'],
            });
        case 'classify-page-images':
            rejectOutput(parsed);
            return plain({
                kind: 'classifyPageImages',
                inputPath,
                ...(parsed.pagesFile === undefined ? {} : {pages: readPagesFile(parsed.pagesFile, MAX_COLLECTION_ITEMS)}),
            });
        case 'inspect-pdf-optimize':
            rejectOutput(parsed);
            return plain({kind: 'inspectPdfOptimize', inputPath});
        case 'split-pages':
            return plain({
                kind: 'splitPages',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: readJsonObjectFile(
                    requireFlag(parsed.instructionsFile, '--instructions-file'),
                    'split-pages instructions',
                ) as unknown as IDesktopPageOpsReplyMapInstructions['splitPages'],
            });
        case 'overlay-text': {
            const sourcePath = parsed.sources[0];
            if (!sourcePath) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing --source value');
            }
            return plain({
                kind: 'overlayText',
                inputPath,
                outputPath: requireOutputPath(parsed),
                sourcePath,
                instructions: readJsonObjectFile(
                    requireFlag(parsed.instructionsFile, '--instructions-file'),
                    'overlay-text instructions',
                ) as unknown as IDesktopPageOpsReplyMapInstructions['overlayText'],
            });
        }
        case 'print-layout':
            if (parsed.pagesFile !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', '--pages-file is not valid for print-layout');
            }
            return plain({
                kind: 'printLayout',
                inputPath,
                outputPath: requireOutputPath(parsed),
                viewMode: requireFlag(parsed.viewMode, '--view-mode'),
                orientation: requireFlag(parsed.orientation, '--orientation'),
            });
        case 'text-box-appearance':
            return plain(
                {
                    kind: 'textBoxAppearance',
                    request: readJsonObjectFile(inputPath, 'text box appearance request') as unknown as IPdfNativeTextBoxAppearanceRequest,
                },
                {
                    textBoxAppearance: {
                        outputPath: requireOutputPath(parsed),
                        metadataFile: requireFlag(parsed.metadataFile, '--metadata-file'),
                    },
                },
            );
        case 'inspect-scan-cleanup-pdf':
            rejectOutput(parsed);
            rejectCombinedSession(parsed);
            if (parsed.closeSession !== undefined) {
                return plain({kind: 'closeScanCleanupSession', sessionId: parsed.closeSession});
            }
            return plain({
                kind: 'inspectScanCleanupPdf',
                inputPath,
                selector: parseInspectSelector(parsed),
                ...(parsed.sessionId === undefined ? {} : {sessionId: parsed.sessionId}),
            });
        case 'extract-mrc-layer':
            return plain({
                kind: 'extractMrcLayer',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: readRequestPayload(parsed, 'MRC layer extraction request') as unknown as IExtractMrcLayerInstructions,
            });
        case 'render-scan-cleanup-raster':
            rejectCombinedSession(parsed);
            if (parsed.closeSession !== undefined) {
                return plain({kind: 'closeScanCleanupSession', sessionId: parsed.closeSession});
            }
            return plain({
                kind: 'renderScanCleanupRaster',
                inputPath,
                outputPath: requireOutputPath(parsed),
                instructions: readRequestPayload(parsed, 'scan raster request') as unknown as IScanCleanupRasterInstructions,
                ...(parsed.sessionId === undefined ? {} : {sessionId: parsed.sessionId}),
                ...(parsed.keepPartials ? {keepPartials: true} : {}),
            });
        case 'extract-mrc-decoded': {
            rejectCombinedSession(parsed);
            if (parsed.closeSession !== undefined) {
                return plain({kind: 'closeScanCleanupSession', sessionId: parsed.closeSession});
            }
            const hasTupleOutputs =
                parsed.backgroundOutputPath !== undefined ||
                parsed.foregroundOutputPath !== undefined ||
                parsed.selectionMaskOutputPath !== undefined;
            if (hasTupleOutputs && parsed.outputPath !== undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-decoded cannot combine --output with tuple output flags');
            }
            if (!hasTupleOutputs) {
                return plain({
                    kind: 'extractMrcDecoded',
                    inputPath,
                    outputPath: requireOutputPath(parsed),
                    instructions: readRequestPayload(parsed, 'MRC decoded extraction request') as unknown as IExtractMrcDecodedInstructions,
                    ...(parsed.sessionId === undefined ? {} : {sessionId: parsed.sessionId}),
                    ...(parsed.keepPartials ? {keepPartials: true} : {}),
                });
            }
            const base =
                parsed.requestJson === undefined && parsed.instructionsFile === undefined
                    ? {}
                    : readRequestPayload(parsed, 'MRC decoded extraction request');
            const pageNumber = parsed.pageNumber ?? (typeof base.pageNumber === 'number' ? base.pageNumber : undefined);
            if (pageNumber === undefined) {
                throw new PdfPageOpsNativeError('invalid-request', 'extract-mrc-decoded requires --page or pageNumber');
            }
            const backgroundFormat =
                parsed.backgroundFormat ??
                (base.backgroundFormat === 'png' || base.backgroundFormat === 'ppm' ? base.backgroundFormat : undefined);
            return plain({
                kind: 'extractMrcDecodedTuple',
                inputPath,
                pageNumber,
                backgroundOutputPath: requireFlag(parsed.backgroundOutputPath, '--background-output'),
                foregroundOutputPath: requireFlag(parsed.foregroundOutputPath, '--foreground-output'),
                selectionMaskOutputPath: requireFlag(parsed.selectionMaskOutputPath, '--selection-mask-output'),
                ...(backgroundFormat === undefined ? {} : {backgroundFormat}),
                instructions: {
                    ...(typeof base.maxPixels === 'number' ? {maxPixels: base.maxPixels} : {}),
                    ...(typeof base.maxMemoryBytes === 'number' ? {maxMemoryBytes: base.maxMemoryBytes} : {}),
                },
                ...(parsed.sessionId === undefined ? {} : {sessionId: parsed.sessionId}),
            });
        }
        default:
            throw new PdfPageOpsNativeError('invalid-request', `Unknown command: ${parsed.command}`);
    }
}

type IDesktopPageOpsReplyMapInstructions = {
    [
        K in 'ocrTextLayer' | 'recompressImages' | 'replacePageImages' | 'splitPages' | 'overlayText'
    ]: TDesktopPageOpsRequest<K>['instructions'];
};

function atomicWriteFileSync(targetPath: string, data: Uint8Array | string) {
    const tempPath = createTempSiblingPath(targetPath);
    writeFileSync(tempPath, data);
    renameSync(tempPath, targetPath);
}

/** Serializes a typed reply as the retired CLI printed it, and performs its file side effects. */
export function encodeLegacyPageOpsStdout(
    invocation: ILegacyPageOpsInvocation,
    data: IDesktopPageOpsReplyMap[TDesktopPageOpsKind],
): string {
    const {request, effects} = invocation;
    switch (request.kind) {
        case 'saveMutations':
            if (effects.identityBindingsFile !== undefined) {
                atomicWriteFileSync(
                    effects.identityBindingsFile,
                    JSON.stringify((data as IDesktopPageOpsReplyMap['saveMutations']).report),
                );
            }
            return '';
        case 'textBoxAppearance': {
            const appearance = data as IDesktopPageOpsReplyMap['textBoxAppearance'];
            if (effects.textBoxAppearance !== undefined) {
                atomicWriteFileSync(effects.textBoxAppearance.metadataFile, JSON.stringify(appearance.metadata));
                atomicWriteFileSync(effects.textBoxAppearance.outputPath, appearance.pdfBytes);
            }
            return '';
        }
        case 'closeOcrTextVisibilitySession':
        case 'closeScanCleanupSession':
            return '{}';
        case 'replacePageImages':
        case 'recompressImages':
        case 'printLayout':
            return JSON.stringify((data as {report: unknown}).report);
        case 'splitPages':
        case 'overlayText': {
            const {report} = data as IDesktopPageOpsReplyMap['overlayText'];
            return report.accessibilityTagsRemoved === undefined && report.textOmittedSourcePages.length === 0
                ? ''
                : JSON.stringify(report);
        }
        case 'extractMrcLayer':
        case 'renderScanCleanupRaster':
        case 'extractMrcDecoded': {
            const written = data as IDesktopPageOpsReplyMap['extractMrcLayer'];
            return JSON.stringify(
                written.partialPath === undefined ? written.report : {...written.report, partialPath: written.partialPath},
            );
        }
        case 'extractMrcDecodedTuple':
            return JSON.stringify((data as IDesktopPageOpsReplyMap['extractMrcDecodedTuple']).report);
        case 'decrypt':
            return JSON.stringify(data);
        default:
            return 'written' in (data as object) && Object.keys(data as object).length === 1 ? '' : JSON.stringify(data);
    }
}

export interface IExecuteLegacyDesktopPageOpsOptions {
    stagedOutputPath?: string;
    stagedOutputPaths?: string[];
}

/** Executes one retired `evb-pdf-page-ops` argv against the typed runner. */
export function executeDesktopPageOpsCommand(
    runner: IPdfPageOpsWasmRunner,
    args: readonly string[],
    hostOptions: IExecuteLegacyDesktopPageOpsOptions = {},
): IPageOpsProcessResult {
    const invocation = decodeLegacyPageOpsArgv(args);
    const [bg, fg, mask] = hostOptions.stagedOutputPaths ?? [];
    const data = executeDesktopPageOpsRequest(runner, invocation.request, {
        ...(hostOptions.stagedOutputPath === undefined ? {} : {stagedOutputPath: hostOptions.stagedOutputPath}),
        ...(bg === undefined || fg === undefined || mask === undefined ? {} : {stagedOutputPaths: [bg, fg, mask] as const}),
    });
    return {stdout: encodeLegacyPageOpsStdout(invocation, data), stderr: '', exitCode: 0};
}
