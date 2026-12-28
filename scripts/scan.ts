import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { copyFile, mkdir, mkdtemp, open, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import * as v from 'valibot';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_DETECTION_RECORD_SCHEMA } from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { DEFAULT_SCAN_CLEANUP_PREFERENCES } from '@contracts/scan-cleanup/scanCleanupSettings';
import { decodeScanCleanupPageOverrides } from '@contracts/scan-cleanup/ipcRequestCodecs';
import { runEngine } from './lib/runEngine';

const DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH = '.devkit/tmp/detection-cache';
interface IScanCleanupCliArguments {
    sourcePdfPath: string;
    outputPdfPath: string;
    pages?: number[];
    diagnosticEvidenceDirectory?: string;
    diagnosticMaskPages?: number[];
    detectionCachePath?: string;
    refreshDetection: boolean;
    options: IScanCleanupOptions;
}
function printUsage() {
    process.stderr.write(
        [
            'Usage: pnpm tsx scripts/scan.ts --source <pdf> --out <pdf> [flags]',
            '',
            'Flags:',
            '  --no-crop-content',
            '  --no-match-page-size',
            '  --output-mode auto|bw|gray|color|mixed',
            '  --page-overrides <JSON object keyed by one-based source page>',
            '  --pages <list-or-ranges>',
            '  --preserve-original-quality',
            '  --layout-mode auto|force-single|force-two-page',
            '  --binarization auto|otsu|sauvola|wolf',
            '  --no-normalize-illumination',
            '  --reading-order ltr|rtl',
            '  --thickness <number>',
            '  --despeckle-level off|cautious|normal|aggressive',
            '  --auto-dewarp [--auto-dewarp-depth <number>]',
            '  --skip-blank-pages',
            '  --parity (accepted for compatibility, desktop assembly is now the default)',
            `  --detection-cache [<directory>] (default: ${DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH})`,
            '  --refresh-detection',
            '  --diagnostic-evidence-dir <directory>',
            '  --diagnostic-mask-pages <output-page-list-or-ranges>',
        ].join('\n') + '\n',
    );
}

function parsePageList(value: string) {
    const pages: number[] = [];
    for (const token of value.split(',')) {
        const range = token.trim();
        if (!range) {
            continue;
        }
        const separator = range.indexOf('-');
        if (separator < 0) {
            const page = Number.parseInt(range, 10);
            if (!Number.isSafeInteger(page) || page < 1) {
                throw new Error(`Invalid page selector: ${range}`);
            }
            pages.push(page);
            continue;
        }
        const first = Number.parseInt(range.slice(0, separator), 10);
        const last = Number.parseInt(range.slice(separator + 1), 10);
        if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first < 1 || last < first) {
            throw new Error(`Invalid page range: ${range}`);
        }
        for (let page = first; page <= last; page += 1) {
            pages.push(page);
        }
    }
    if (pages.length === 0) {
        throw new Error('The --pages selector is empty');
    }
    const orderedPages = pages.sort((left, right) => left - right);
    for (let index = 1; index < orderedPages.length; index += 1) {
        if (orderedPages[index] === orderedPages[index - 1]) {
            throw new Error(`Duplicate page selector: ${String(orderedPages[index])}`);
        }
    }
    return orderedPages;
}

function parseMargins(value: string) {
    const values = value.split(',').map((item) => Number.parseFloat(item.trim()));
    if (values.length === 1 && Number.isFinite(values[0])) {
        return {
            leftMm: values[0]!,
            topMm: values[0]!,
            rightMm: values[0]!,
            bottomMm: values[0]!,
        };
    }
    if (values.length !== 4 || values.some((valueItem) => !Number.isFinite(valueItem))) {
        throw new Error(`Invalid margins: ${value}`);
    }
    return {
        leftMm: values[0]!,
        topMm: values[1]!,
        rightMm: values[2]!,
        bottomMm: values[3]!,
    };
}

function parseArguments(argv: readonly string[]): IScanCleanupCliArguments {
    const options: IScanCleanupOptions = {
        ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
        marginsMm: { ...DEFAULT_SCAN_CLEANUP_PREFERENCES.marginsMm },
        layoutMode: 'auto',
        outputMode: 'auto',
        pageOverrides: {},
    };
    let sourcePdfPath: string | undefined;
    let outputPdfPath: string | undefined;
    let pages: number[] | undefined;
    let diagnosticEvidenceDirectory: string | undefined;
    let diagnosticMaskPages: number[] | undefined;
    let detectionCachePath: string | undefined;
    let refreshDetection = false;
    const valueFor = (index: number, flag: string) => {
        const value = argv[index + 1];
        if (value === undefined || value.startsWith('--')) {
            throw new Error(`${flag} requires a value`);
        }
        return value;
    };
    for (let index = 0; index < argv.length; index += 1) {
        const argument = argv[index]!;
        if (argument === '--') {
            continue;
        }
        switch (argument) {
            case '--source':
                sourcePdfPath = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--out':
                outputPdfPath = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--no-crop-content':
                options.crop = false;
                break;
            case '--no-match-page-size':
                options.matchPageSize = false;
                break;
            case '--output-mode': {
                const value = valueFor(index, argument);
                const normalized = value === 'gray' ? 'grayscale' : value;
                if (!['auto', 'bw', 'grayscale', 'color', 'mixed'].includes(normalized)) {
                    throw new Error(`Invalid output mode: ${value}`);
                }
                options.outputMode = v.parse(v.picklist(['auto', 'bw', 'grayscale', 'color', 'mixed']), normalized);
                index += 1;
                break;
            }
            case '--page-overrides':
                options.pageOverrides = decodeScanCleanupPageOverrides(JSON.parse(valueFor(index, argument)));
                index += 1;
                break;
            case '--pages':
                pages = parsePageList(valueFor(index, argument));
                index += 1;
                break;
            case '--preserve-original-quality':
                options.preserveOriginalQuality = true;
                break;
            case '--layout-mode': {
                const value = valueFor(index, argument);
                if (!['auto', 'force-single', 'force-two-page'].includes(value)) {
                    throw new Error(`Invalid layout mode: ${value}`);
                }
                options.layoutMode = v.parse(v.picklist(['auto', 'force-single', 'force-two-page']), value);
                index += 1;
                break;
            }
            case '--binarization': {
                const value = valueFor(index, argument);
                if (!['auto', 'otsu', 'sauvola', 'wolf'].includes(value)) {
                    throw new Error(`Invalid binarization method: ${value}`);
                }
                options.binarization = v.parse(v.picklist(['auto', 'otsu', 'sauvola', 'wolf']), value);
                index += 1;
                break;
            }
            case '--no-normalize-illumination':
                options.normalizeIllumination = false;
                break;
            case '--reading-order': {
                const value = valueFor(index, argument);
                if (value !== 'ltr' && value !== 'rtl') {
                    throw new Error(`Invalid reading order: ${value}`);
                }
                options.readingOrder = value;
                index += 1;
                break;
            }
            case '--thickness': {
                const value = Number.parseFloat(valueFor(index, argument));
                if (!Number.isFinite(value) || value < -5 || value > 5) {
                    throw new Error(`Invalid thickness: ${String(value)}`);
                }
                options.thickness = value;
                index += 1;
                break;
            }
            case '--margins-mm':
                options.marginsMm = parseMargins(valueFor(index, argument));
                index += 1;
                break;
            case '--despeckle-level': {
                const value = valueFor(index, argument);
                if (!['off', 'cautious', 'normal', 'aggressive'].includes(value)) {
                    throw new Error(`Invalid despeckle level: ${value}`);
                }
                options.despeckleLevel = v.parse(v.picklist(['off', 'cautious', 'normal', 'aggressive']), value);
                index += 1;
                break;
            }
            case '--auto-dewarp':
                options.autoDewarp = true;
                break;
            case '--auto-dewarp-depth': {
                const value = Number.parseFloat(valueFor(index, argument));
                if (!Number.isFinite(value) || value < 0.5 || value > 4) {
                    throw new Error(`Invalid auto-dewarp depth: ${String(value)}`);
                }
                options.autoDewarpDepth = value;
                options.autoDewarp = true;
                index += 1;
                break;
            }
            case '--skip-blank-pages':
                options.skipBlankPages = true;
                break;
            case '--parity':
                // Older diagnostics explicitly requested the desktop writer.
                break;
            case '--detection-cache': {
                const value = argv[index + 1];
                detectionCachePath =
                    value === undefined || value.startsWith('--') ? resolve(DEFAULT_SCAN_CLEANUP_DETECTION_CACHE_PATH) : resolve(value);
                if (value !== undefined && !value.startsWith('--')) {
                    index += 1;
                }
                break;
            }
            case '--refresh-detection':
                refreshDetection = true;
                break;
            case '--diagnostic-evidence-dir':
                diagnosticEvidenceDirectory = resolve(valueFor(index, argument));
                index += 1;
                break;
            case '--diagnostic-mask-pages':
                diagnosticMaskPages = parsePageList(valueFor(index, argument));
                index += 1;
                break;
            case '--help':
            case '-h':
                printUsage();
                process.exitCode = 0;
                throw new Error('');
            default:
                throw new Error(`Unknown argument: ${argument}`);
        }
    }
    if (sourcePdfPath === undefined || outputPdfPath === undefined) {
        printUsage();
        throw new Error('--source and --out are required');
    }
    if (sourcePdfPath === outputPdfPath) {
        throw new Error('--source and --out must differ');
    }
    if ((diagnosticEvidenceDirectory === undefined) !== (diagnosticMaskPages === undefined)) {
        throw new Error('--diagnostic-evidence-dir and --diagnostic-mask-pages must be used together');
    }
    return {
        sourcePdfPath,
        outputPdfPath,
        ...(pages === undefined ? {} : { pages }),
        ...(detectionCachePath === undefined ? {} : { detectionCachePath }),
        refreshDetection,
        ...(diagnosticEvidenceDirectory === undefined ? {} : { diagnosticEvidenceDirectory }),
        ...(diagnosticMaskPages === undefined ? {} : { diagnosticMaskPages }),
        options,
    };
}

export async function detectFile(source: string, settings: IScanCleanupOptions, directory: string, refresh = false) {
    const hash = createHash('sha256').update(JSON.stringify(settings));
    for await (const chunk of createReadStream(source)) {
        hash.update(chunk);
    }
    const key = hash.digest('hex');
    await mkdir(directory, { recursive: true });
    const path = join(directory, key + '.records');
    if (refresh || !(await stat(path).catch(() => null))) {
        const result = await runEngine({ kind: 'scan-detect', options: { settings } }, [source], { outputPath: path });
        if (!result.output) {
            throw new Error('Missing detection file');
        }
    }
    const file = await open(path, 'r');
    try {
        const header = Buffer.alloc(8);
        await file.read(header, 0, 8, 0);
        const count = Number(header.readBigUInt64LE()) / 8 - 1;
        if (!Number.isSafeInteger(count) || count < 1 || count * 8 >= (await file.stat()).size) {
            throw new Error('Invalid detection index');
        }
        return { path, key, count };
    } finally {
        await file.close();
    }
}
export async function readVerdict(path: string, page: number) {
    const file = await open(path, 'r');
    try {
        const index = Buffer.alloc(16);
        await file.read(index, 0, 16, (page - 1) * 8);
        const first = Number(index.readBigUInt64LE());
        const length = Number(index.readBigUInt64LE(8)) - first;
        if (length <= 0 || length > 16 * 1024 * 1024) {
            throw new Error('Invalid scan record length');
        }
        const record = Buffer.alloc(length);
        await file.read(record, 0, length, first);
        const result = v.parse(SCAN_DETECTION_RECORD_SCHEMA, JSON.parse(record.toString()));
        if (result.pageNumber !== page) {
            throw new Error('Scan record page mismatch');
        }
        return result;
    } finally {
        await file.close();
    }
}
async function publishMasks(scratch: string, directory: string, selected: readonly number[], outputPdf: string, rows: readonly unknown[]) {
    const jobs = (await readdir(scratch, { withFileTypes: true })).filter((entry) => entry.isDirectory());
    const job = jobs[0];
    if (!job || jobs.length !== 1) {
        throw new Error('Missing scan evidence directory');
    }
    await mkdir(join(directory, 'raw-masks'), { recursive: true });
    const pages = [];
    for (const n of selected) {
        const source = join(scratch, job.name, `mask-${n}.pbm`);
        if (!(await stat(source).catch(() => null))) {
            throw new Error(`Diagnostic mask pages have no raw PBM plane: ${n}`);
        }
        const row = v.parse(v.object({ outputPageNumber: v.number(), sourcePageNumber: v.number(), half: v.string() }), rows[n - 1]);
        const rawMaskPath = `raw-masks/output-${String(n).padStart(4, '0')}.pbm`;
        await copyFile(source, join(directory, rawMaskPath));
        pages.push({ outputPage: row.outputPageNumber, sourcePage: row.sourcePageNumber, half: row.half, rawMaskPath });
    }
    await writeFile(join(directory, 'raw-mask-manifest.json'), JSON.stringify({ schemaVersion: 1, outputPdf, pages }, null, 2) + '\n');
}

export async function main() {
    const args = parseArguments(process.argv.slice(2));
    const { sourcePdfPath: source, outputPdfPath: output, options: settings, pages } = args;
    const started = performance.now();
    const scratch = await mkdtemp(join(tmpdir(), 'scan-cli-'));
    try {
        await mkdir(dirname(output), { recursive: true });
        const detection = await detectFile(source, settings, args.detectionCachePath ?? scratch, args.refreshDetection);
        const detected = performance.now();
        const { diagnosticEvidenceDirectory, diagnosticMaskPages } = args;
        const jobScratch = join(scratch, 'conversion');
        await mkdir(jobScratch);
        const { report, output: pdf } = await runEngine(
            {
                kind: 'scan-convert',
                options: {
                    settings,
                    detection: true,
                    diagnostics: true,
                    ...(diagnosticMaskPages ? { diagnosticMaskPages } : {}),
                    ...(pages ? { pages } : {}),
                },
            },
            [source, detection.path],
            { outputPath: output, scratch: jobScratch },
        );
        if (!pdf || !report.summary) {
            throw new Error('Scan conversion did not return a PDF');
        }
        if (diagnosticEvidenceDirectory && diagnosticMaskPages) {
            await publishMasks(jobScratch, diagnosticEvidenceDirectory, diagnosticMaskPages, output, report.perPageStreamSizes);
        }
        const mapping = new Map<number, number[]>();
        for (const row of report.outputMappings) {
            const { sourcePage, outputOrdinal } = v.parse(v.object({ sourcePage: v.number(), outputOrdinal: v.nullable(v.number()) }), row);
            const outputs = mapping.get(sourcePage) ?? [];
            if (outputOrdinal !== null) {
                outputs.push(outputOrdinal);
            }
            mapping.set(sourcePage, outputs);
        }
        const sourceBytes = (await stat(source)).size;
        const outputBytes = (await stat(output)).size;
        const results = [];
        if (detection.count <= 1024) {
            for (let n = 1; n <= detection.count; n++) {
                const record = await readVerdict(detection.path, n);
                const {
                    pageNumber,
                    classification,
                    confidence,
                    cutterXPx,
                    tier1Verdict,
                    reconciled,
                    clusterAgreement,
                    documentPrior,
                    splitDiagnostics,
                } = record;
                results.push({
                    pageNumber,
                    classification,
                    confidence,
                    cutterXPx,
                    tier1Verdict,
                    reconciled,
                    clusterAgreement,
                    documentPrior,
                    splitDiagnostics,
                });
                if (diagnosticEvidenceDirectory) {
                    await writeFile(join(diagnosticEvidenceDirectory, `analysis-${n}.json`), JSON.stringify(record, null, 2) + '\n');
                }
            }
        }
        const assemblerBackend = settings.preserveOriginalQuality ? 'native-pdf-page-ops' : 'native-pdf-image-combine';
        const transportMode = settings.preserveOriginalQuality ? 'source-preserved' : 'engine';
        const summary = {
            source,
            output,
            pages: report.summary.inputPages,
            outputPages: report.summary.outputPages,
            sourceBytes,
            outputBytes,
            outputToSourceRatio: outputBytes / sourceBytes,
            parity: true,
            assemblerBackend,
            transportMode,
            timings: { detectionMs: detected - started, conversionMs: performance.now() - detected, totalMs: performance.now() - started },
            detection: { pages: detection.count, results },
            conversionSummary: report.summary,
            sourcePageToOutputPages: Array.from(mapping, ([sourcePage, outputPages]) => ({ sourcePage, outputPages })),
            perPageStreamSizes: report.perPageStreamSizes,
            representation: {
                outputBytes,
                outputToSourceByteRatio: outputBytes / sourceBytes,
                outputMappings: report.outputMappings,
                resolvedPlanSha256: report.resolvedPlanSha256,
                assemblerBackend,
                transportMode,
            },
        };
        await writeFile(output + '.summary.json', JSON.stringify(summary, null, 2) + '\n');
    } finally {
        await rm(scratch, { recursive: true, force: true });
    }
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    void main().catch((error: unknown) => {
        if (error instanceof Error && !error.message) {
            return;
        }
        console.error(error);
        process.exitCode = 1;
    });
}
