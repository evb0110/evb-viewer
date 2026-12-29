#!/usr/bin/env node
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { PDFDocument } from 'pdf-lib';
import { access, copyFile, mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { constants as fsConstants, createReadStream, existsSync } from 'node:fs';
import { availableParallelism, homedir, tmpdir } from 'node:os';
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { tsImport } from 'tsx/esm/api';
import {
    findExternalExecutableOnPath,
    isBundledPopplerResourcePath,
    isExternalPdfOracleTool,
    resolveExternalPdfOracle,
} from '../externalPdfOracle.mjs';
import { crossResolutionModeEvidence, resolveFixturePages } from './scan-cleanup-corpus-plan.mjs';
import { runDiagnosticCommand } from './scan-cleanup-command.mjs';
export { resolveFixturePages } from './scan-cleanup-corpus-plan.mjs';

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const tsconfig = process.env.TSX_TSCONFIG_PATH ?? join(projectRoot, 'tsconfig.scripts.json');
const importTs = (specifier) => tsImport(specifier, { parentURL: import.meta.url, tsconfig });
const [{ detectFile, readVerdict }, { engineParallelism, runEngine }] = await Promise.all([
    importTs('../scan.ts'),
    importTs('../lib/runEngine.ts'),
]);

const CORPUS_BINARIZATION_METHODS = new Set(['auto', 'otsu', 'sauvola', 'wolf']);
const DETECTION_DPI = 150;
const defaultConfigPath = join(projectRoot, '.devkit/scan-cleanup-corpus.json');
// Expected results describe private corpus documents, so they stay machine-local
// next to the private fixture config instead of in the repository.
const defaultExpectedPath = join(homedir(), '.config', 'evb-viewer', 'scan-cleanup-corpus-expected-results.json');
const corpusOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    binarization: 'auto',
    normalizeIllumination: true,
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckleLevel: 'normal',
    autoDewarp: false,
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};
// A physical 0.05 mm tolerance is about 0.7 pixels on the current 360-DPI
// dominant-bilevel grid. It covers coordinate rounding without coupling this
// exact source-component ledger to whichever render grid policy is active.
const SCANNER_BOUNDARY_BBOX_TOLERANCE_MM = 0.05;
const OUTPUT_MODES = ['bw', 'grayscale', 'color', 'mixed'];
const corpusPageConcurrency = Math.max(
    1,
    Math.min(
        4,
        engineParallelism(),
        Math.floor(availableParallelism() / 2),
        Number.parseInt(process.env.EVB_SCAN_CLEANUP_CORPUS_CONCURRENCY ?? '4', 10) || 4,
    ),
);
const SHA256_HEX_PATTERN = /^[a-f0-9]{64}$/iu;
const PALE_COLLAPSE_WARNING_PATTERN =
    /^Black-and-white rendering left source page \d+ \((?:full page|left half|right half)\) empty although the leaf carries structure; the grayscale rendition was emitted instead$/u;

/**
 * Resolve the deliberately small set of corpus-level policy overrides. The
 * rest of the corpus policy remains the standing matrix below.
 */
export function resolveFixtureOptions(fixture) {
    const optionSources = [fixture.options, fixture.overrides].filter((value) => value !== undefined);
    if (optionSources.length > 1) {
        throw new Error(`Fixture "${String(fixture.id)}" must use only one of options or overrides`);
    }
    const raw = optionSources[0];
    if (raw === undefined) {
        return {
            ...corpusOptions,
            marginsMm: { ...corpusOptions.marginsMm },
            pageOverrides: {},
        };
    }
    if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) {
        throw new Error(`Invalid scan-cleanup options for fixture "${String(fixture.id)}"`);
    }
    const unknownKeys = Object.keys(raw).filter((key) => !['binarization', 'cropContent'].includes(key));
    if (unknownKeys.length > 0) {
        throw new Error(
            [
                `Unsupported scan-cleanup fixture override(s) for "${String(fixture.id)}": ${unknownKeys.join(', ')}`,
                'Only binarization and cropContent may vary in the standing corpus matrix.',
            ].join(' '),
        );
    }
    if (raw.binarization !== undefined && !CORPUS_BINARIZATION_METHODS.has(raw.binarization)) {
        throw new Error(`Invalid binarization override for fixture "${String(fixture.id)}"`);
    }
    if (raw.cropContent !== undefined && typeof raw.cropContent !== 'boolean') {
        throw new Error(`Invalid cropContent override for fixture "${String(fixture.id)}"`);
    }
    return {
        ...corpusOptions,
        ...(raw.binarization === undefined ? {} : { binarization: raw.binarization }),
        ...(raw.cropContent === undefined ? {} : { crop: raw.cropContent }),
        marginsMm: { ...corpusOptions.marginsMm },
        pageOverrides: {},
    };
}

function expandCorpusEnvironmentValue(value, label, optional = false) {
    if (typeof value !== 'string') {
        return value;
    }
    const match = /^\$\{([A-Z_][A-Z0-9_]*)\}$/u.exec(value);
    if (!match) {
        return value;
    }
    const environmentValue = process.env[match[1]];
    if (!environmentValue) {
        if (optional) {
            return join(projectRoot, '.devkit', 'missing-optional-corpus-fixtures', match[1]);
        }
        throw new Error(`Missing required environment variable ${match[1]} for ${label}`);
    }
    return environmentValue;
}

function parseCorpusPageSelector(value, label) {
    const pages = String(value)
        .split(',')
        .flatMap((part) => {
            const trimmed = part.trim();
            if (trimmed === '') {
                return [];
            }
            const rangeMatch = /^(\d+)-(\d+)$/u.exec(trimmed);
            if (!rangeMatch) {
                const page = Number(trimmed);
                if (!Number.isSafeInteger(page) || page < 1) {
                    throw new Error(`Invalid page selector ${String(value)} for ${label}`);
                }
                return [page];
            }
            const from = Number(rangeMatch[1]);
            const to = Number(rangeMatch[2]);
            if (!Number.isSafeInteger(from) || !Number.isSafeInteger(to) || from < 1 || to < from) {
                throw new Error(`Invalid page selector ${String(value)} for ${label}`);
            }
            return Array.from({ length: to - from + 1 }, (_, index) => from + index);
        });
    if (pages.length === 0 || new Set(pages).size !== pages.length) {
        throw new Error(`Invalid page selector ${String(value)} for ${label}`);
    }
    return pages;
}

function materializeFixtureConfig(fixture) {
    if (fixture === null || typeof fixture !== 'object' || Array.isArray(fixture)) {
        throw new Error(`Invalid corpus fixture config: ${JSON.stringify(fixture)}`);
    }
    const pdfPath = expandCorpusEnvironmentValue(fixture.pdfPath, `fixture ${String(fixture.id)} PDF path`, fixture.optional === true);
    let pages = fixture.pages;
    if (typeof fixture.pages === 'string') {
        pages = parseCorpusPageSelector(
            expandCorpusEnvironmentValue(fixture.pages, `fixture ${String(fixture.id)} pages`),
            `fixture ${String(fixture.id)}`,
        );
    } else if (typeof fixture.pagesEnv === 'string') {
        const pagesValue = process.env[fixture.pagesEnv];
        if (!pagesValue) {
            throw new Error(`Missing required environment variable ${fixture.pagesEnv} for fixture ${String(fixture.id)} pages`);
        }
        pages = parseCorpusPageSelector(pagesValue, `fixture ${String(fixture.id)}`);
    }
    return {
        ...fixture,
        pdfPath,
        ...(pages === undefined ? {} : { pages }),
    };
}

async function mapWithConcurrency(items, concurrency, task) {
    const results = new Array(items.length);
    let cursor = 0;
    const workers = Array.from({ length: Math.min(concurrency, items.length) }, async () => {
        while (cursor < items.length) {
            const index = cursor;
            cursor += 1;
            results[index] = await task(items[index], index);
        }
    });
    await Promise.all(workers);
    return results;
}

export function resolveFixtureExpectations(fixture, canonicalExpected) {
    const resolved = canonicalExpected ? { ...canonicalExpected } : {};
    if (fixture.expectedOutputBytes !== undefined) {
        if (!Number.isSafeInteger(fixture.expectedOutputBytes) || fixture.expectedOutputBytes <= 0) {
            throw new Error(`Invalid expectedOutputBytes for fixture "${fixture.id}"`);
        }
        resolved.expectedOutputBytes = fixture.expectedOutputBytes;
    }
    if (fixture.maxOutputToSourceRatio !== undefined) {
        if (
            typeof fixture.maxOutputToSourceRatio !== 'number' ||
            !Number.isFinite(fixture.maxOutputToSourceRatio) ||
            fixture.maxOutputToSourceRatio <= 0
        ) {
            throw new Error(`Invalid expected maxOutputToSourceRatio for fixture "${fixture.id}"`);
        }
        resolved.maxOutputToSourceRatio = fixture.maxOutputToSourceRatio;
    }
    if (fixture.requireOutputSmallerThanSource !== undefined) {
        if (typeof fixture.requireOutputSmallerThanSource !== 'boolean') {
            throw new Error(`Invalid expected requireOutputSmallerThanSource for fixture "${fixture.id}"`);
        }
        resolved.requireOutputSmallerThanSource = fixture.requireOutputSmallerThanSource;
    }
    if (fixture.expectedModeDistribution !== undefined) {
        const distribution = fixture.expectedModeDistribution;
        if (
            distribution === null ||
            typeof distribution !== 'object' ||
            Array.isArray(distribution) ||
            Object.keys(distribution).length === 0 ||
            Object.keys(distribution).some((mode) => !OUTPUT_MODES.includes(mode)) ||
            Object.values(distribution).some((count) => !Number.isSafeInteger(count) || count < 0) ||
            Object.values(distribution).reduce((sum, count) => sum + count, 0) === 0
        ) {
            throw new Error(`Invalid expectedModeDistribution for fixture "${fixture.id}"`);
        }
        resolved.expectedModeDistribution = { ...distribution };
    }
    if (resolved.scannerBoundaryExceptions !== undefined) {
        const exceptions = resolved.scannerBoundaryExceptions;
        const valid =
            Array.isArray(exceptions) &&
            exceptions.length > 0 &&
            exceptions.every(
                (exception) =>
                    exception !== null &&
                    typeof exception === 'object' &&
                    Number.isSafeInteger(exception.page) &&
                    exception.page > 0 &&
                    typeof exception.reason === 'string' &&
                    exception.reason.trim() !== '' &&
                    exception.bboxMm !== null &&
                    typeof exception.bboxMm === 'object' &&
                    ['height', 'left', 'top', 'width'].every(
                        (key) =>
                            typeof exception.bboxMm[key] === 'number' &&
                            Number.isFinite(exception.bboxMm[key]) &&
                            exception.bboxMm[key] >= 0,
                    ) &&
                    exception.bboxMm.width > 0 &&
                    exception.bboxMm.height > 0,
            );
        if (!valid) {
            throw new Error(`Invalid expected scannerBoundaryExceptions for fixture "${fixture.id}"`);
        }
        resolved.scannerBoundaryExceptions = exceptions.map((exception) => ({
            ...exception,
            bboxMm: { ...exception.bboxMm },
        }));
    }
    return resolved;
}

export function compareModeDistribution(outputModes, expectedDistribution) {
    const actual = Object.fromEntries(OUTPUT_MODES.map((mode) => [mode, outputModes.filter((outputMode) => outputMode === mode).length]));
    const expected = Object.fromEntries(OUTPUT_MODES.map((mode) => [mode, expectedDistribution[mode] ?? 0]));
    return {
        actual,
        expected,
        passed:
            outputModes.length === Object.values(expected).reduce((sum, count) => sum + count, 0) &&
            OUTPUT_MODES.every((mode) => actual[mode] === expected[mode]),
    };
}

function parseArgs(argv) {
    const parsed = {
        config: defaultConfigPath,
        expected: defaultExpectedPath,
        allowMissingExpectations: false,
        keepArtifacts: false,
        workDir: null,
    };
    for (let index = 0; index < argv.length; index += 1) {
        const argument = argv[index];
        if (argument === '--') {
            continue;
        }
        if (argument === '--keep-artifacts') {
            parsed.keepArtifacts = true;
        } else if (argument === '--allow-missing-expectations') {
            parsed.allowMissingExpectations = true;
        } else if (argument === '--config' || argument === '--expected' || argument === '--work-dir') {
            const value = argv[index + 1];
            if (!value) {
                throw new Error(`Missing value for ${argument}`);
            }
            parsed[argument === '--work-dir' ? 'workDir' : argument.slice(2)] = resolve(value);
            index += 1;
        } else if (argument === '--help' || argument === '-h') {
            console.log(`Usage: node scripts/diagnostics/scan-cleanup-corpus-verify.mjs [options]

Options:
  --config <path>       Machine-local fixture config (default: .devkit/scan-cleanup-corpus.json)
  --expected <path>     Machine-local expected results JSON
                         (default: ~/.config/evb-viewer/scan-cleanup-corpus-expected-results.json)
  --work-dir <path>     Write artifacts to an explicit directory
  --allow-missing-expectations
                         Run structural/parity checks for exploratory standing matrices
  --keep-artifacts      Retain an automatically created work directory after a passing run`);
            process.exit(0);
        } else {
            throw new Error(`Unknown argument: ${argument}`);
        }
    }
    return parsed;
}

function resolveExternalQpdf(env) {
    const rawOverride = env.EVB_QPDF_PATH?.trim();
    if (rawOverride) {
        if (isBundledPopplerResourcePath(rawOverride)) {
            throw new Error(`External PDF oracle 'qpdf' must not point into app-bundled resources: ${rawOverride}`);
        }
        if (existsSync(rawOverride)) {
            return rawOverride;
        }
    }
    return findExternalExecutableOnPath('qpdf', { env }) ?? 'qpdf';
}

function resolveOraclePython(env) {
    const override = env.EVB_PYTHON?.trim();
    if (override && existsSync(override)) {
        return override;
    }
    const venvPython = join(homedir(), '.cache', 'evb-viewer', 'venv', 'bin', 'python3');
    if (existsSync(venvPython)) {
        return venvPython;
    }
    return 'python3';
}

async function run(command, args, options = {}) {
    const env = {
        ...process.env,
        ...options.env,
    };
    const resolvedCommand = isExternalPdfOracleTool(command)
        ? resolveExternalPdfOracle(command, { env })
        : command === 'qpdf'
          ? resolveExternalQpdf(env)
          : command === 'python3'
            ? resolveOraclePython(env)
            : command;
    return runDiagnosticCommand(resolvedCommand, args, {
        allowFailure: options.allowFailure,
        cwd: projectRoot,
        env,
    });
}

function assertionReporter(fixtureId) {
    const assertions = [];
    return {
        add(label, passed, detail) {
            assertions.push({
                detail,
                label,
                passed,
            });
            console.log(`  [${passed ? 'PASS' : 'FAIL'}] ${label}: ${detail}`);
        },
        assertions,
        fixtureId,
    };
}

async function sha256File(path) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(path)) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

function resolveFixtureExpectedSha256(fixture) {
    const configured = [fixture.sha256, fixture.expectedSha256].filter((value) => value !== undefined);
    if (configured.length > 1 && configured[0] !== configured[1]) {
        throw new Error(`Fixture "${String(fixture.id)}" must use one matching sha256 value`);
    }
    if (configured.length === 0) {
        return null;
    }
    const expectedSha256 = configured[0];
    if (typeof expectedSha256 !== 'string' || !SHA256_HEX_PATTERN.test(expectedSha256)) {
        throw new Error(`Invalid SHA-256 checksum for fixture "${String(fixture.id)}"`);
    }
    return expectedSha256.toLowerCase();
}

function resolveFixtureRequired(fixture) {
    if (fixture.optional !== undefined && typeof fixture.optional !== 'boolean') {
        throw new Error(`Invalid optional flag for fixture "${String(fixture.id)}"`);
    }
    if (fixture.required !== undefined && typeof fixture.required !== 'boolean') {
        throw new Error(`Invalid required flag for fixture "${String(fixture.id)}"`);
    }
    if (fixture.optional === true && fixture.required === true) {
        throw new Error(`Fixture "${String(fixture.id)}" cannot be both optional and required`);
    }
    return fixture.required ?? fixture.optional !== true;
}

/**
 * Admit a source file before any native tool is invoked. A checksum is
 * optional for the standing local corpus, but when configured it pins the
 * exact external source. Optional fixtures keep their existing absent-file
 * skip behavior.
 */
export async function inspectFixtureSource(fixture) {
    const expectedSha256 = resolveFixtureExpectedSha256(fixture);
    const required = resolveFixtureRequired(fixture);
    const fixturePath = fixture.pdfPath;
    if (!(await readableFile(fixturePath))) {
        const admissionStatus = required ? 'rejected' : 'skipped';
        return {
            actualSha256: null,
            admissionStatus,
            error: required ? `Required corpus fixture is absent: ${fixturePath}` : null,
            expectedSha256,
            fixturePath,
            reason: required ? 'required source is absent' : 'optional source is absent',
        };
    }
    const actualSha256 = await sha256File(fixturePath);
    if (expectedSha256 !== null && actualSha256 !== expectedSha256) {
        return {
            actualSha256,
            admissionStatus: 'rejected',
            error: [`Corpus fixture SHA-256 mismatch: ${fixturePath}`, `Expected: ${expectedSha256}`, `Actual:   ${actualSha256}`].join(
                '\n',
            ),
            expectedSha256,
            fixturePath,
            reason: 'source checksum mismatch',
        };
    }
    return {
        actualSha256,
        admissionStatus: 'admitted',
        error: null,
        expectedSha256,
        fixturePath,
        reason: expectedSha256 === null ? 'source is readable; no checksum configured' : 'source checksum matches',
    };
}

function selectMrcStreamPair(images, pageNumber) {
    const pageImages = images.filter((image) => image.page === pageNumber);
    const maskIndex = pageImages.findIndex((image) => image.type === 'smask' && image.bitsPerComponent === 1 && image.encoding === 'jbig2');
    if (maskIndex <= 0) {
        return null;
    }
    const mask = pageImages[maskIndex];
    const foreground = pageImages[maskIndex - 1];
    if (
        foreground.type !== 'image' ||
        foreground.encoding !== 'jpx' ||
        foreground.width !== mask.width ||
        foreground.height !== mask.height
    ) {
        return null;
    }
    return {
        foreground,
        mask,
    };
}

function extractedStreamPath(prefix, image, extension) {
    return `${prefix}-${String(image.number).padStart(3, '0')}.${extension}`;
}

function extractedImagePath(prefix, image) {
    const extension =
        {
            ccitt: 'ccitt',
            jbig2: 'jb2e',
            jpeg: 'jpg',
            jpx: 'jp2',
        }[image.encoding] ?? 'png';
    return extractedStreamPath(prefix, image, extension);
}

async function extractedImageBytes(prefix, images) {
    const sizes = await Promise.all(images.map(async (image) => (await stat(extractedImagePath(prefix, image))).size));
    return sizes.reduce((sum, size) => sum + size, 0);
}

async function readableFile(path) {
    try {
        await access(path, fsConstants.R_OK);
        return true;
    } catch {
        return false;
    }
}

export function parsePdfImages(output) {
    return output
        .split(/\r?\n/u)
        .map((line) => line.trim().split(/\s+/u))
        .filter((parts) => Number.isSafeInteger(Number(parts[0])) && parts.length >= 14)
        .map((parts) => ({
            bitsPerComponent: Number(parts[7]),
            encoding: parts[8],
            height: Number(parts[4]),
            number: Number(parts[1]),
            objectId: Number(parts[10]),
            page: Number(parts[0]),
            type: parts[2],
            width: Number(parts[3]),
            xDpi: Number(parts[12]),
            yDpi: Number(parts[13]),
        }));
}

export function parseQpdfPageContentCounts(output) {
    const pages = [];
    let currentPage = null;
    let readingContent = false;
    for (const line of output.split(/\r?\n/u)) {
        const pageMatch = line.match(/^page\s+(\d+):/u);
        if (pageMatch) {
            currentPage = {
                contentStreamCount: 0,
                pageNumber: Number.parseInt(pageMatch[1], 10),
            };
            pages.push(currentPage);
            readingContent = false;
            continue;
        }
        if (currentPage === null) {
            continue;
        }
        if (/^\s+content:\s*$/u.test(line)) {
            readingContent = true;
            continue;
        }
        if (readingContent && /^\s{4,}\d+\s+\d+\s+R\s*$/u.test(line)) {
            currentPage.contentStreamCount += 1;
            continue;
        }
        if (line.trim() !== '') {
            readingContent = false;
        }
    }
    return pages;
}

function parseMediaBoxes(output) {
    return output.split(/\r?\n/u).flatMap((line) => {
        const match = /^Page\s+\d+\s+MediaBox:\s+[-\d.]+\s+[-\d.]+\s+([-\d.]+)\s+([-\d.]+)/u.exec(line);
        return match ? [[Number(match[1]), Number(match[2])]] : [];
    });
}

export function parseConnectedComponents(output) {
    return output.split(/\r?\n/u).flatMap((line) => {
        const match = /^\s*\d+:\s+(\d+)x(\d+)\+(\d+)\+(\d+)\s+[\d.]+,[\d.]+\s+([\d.e+-]+)\s+gray\(([^)]+)\)/iu.exec(line);
        if (!match) {
            return [];
        }
        return [
            {
                area: Number(match[5]),
                gray: Number(match[6]),
                height: Number(match[2]),
                left: Number(match[3]),
                top: Number(match[4]),
                width: Number(match[1]),
            },
        ];
    });
}

export function scannerBoundaryComponents(components, width, height, dpi) {
    const minimumThickness = Math.max(2, Math.round((dpi * 0.6) / 25.4));
    const minimumArea = Math.max(24, Math.round((dpi * dpi * 12) / (25.4 * 25.4)));
    const boundaryDepth = Math.max(8, Math.round((dpi * 32) / 25.4));
    const boundaryContact = Math.max(6, Math.round((dpi * 30) / 25.4));
    // The artifact-level gate targets catastrophic page-spanning rails and
    // crescents. Smaller edge components can be legitimate titles, folios, or
    // marginal notes; ownership-aware suppression is tested inside the native
    // renderer for those ambiguous cases.
    const minimumBoundarySpan = Math.max(24, Math.round((dpi * 40) / 25.4));
    return components.filter((component) => {
        if (component.gray > 32 || component.area < minimumArea) {
            return false;
        }
        const right = component.left + component.width - 1;
        const leftBoundary =
            component.left <= boundaryContact &&
            right <= boundaryDepth &&
            component.height >= minimumBoundarySpan &&
            component.width >= minimumThickness;
        const rightBoundary =
            width - 1 - right <= boundaryContact &&
            width - component.left <= boundaryDepth &&
            component.height >= minimumBoundarySpan &&
            component.width >= minimumThickness;
        return leftBoundary || rightBoundary;
    });
}

function scannerBoundaryPhysicalBbox(component) {
    const millimetersPerPixel = 25.4 / component.dpi;
    return {
        height: component.height * millimetersPerPixel,
        left: component.left * millimetersPerPixel,
        top: component.top * millimetersPerPixel,
        width: component.width * millimetersPerPixel,
    };
}

export function reconcileScannerBoundaryExceptions(artifacts, exceptions) {
    const usedArtifacts = new Set();
    const matched = [];
    const stale = [];
    for (const exception of exceptions) {
        const candidates = artifacts.flatMap((artifact, index) => {
            if (usedArtifacts.has(index) || artifact.pdfPage !== exception.page || !Number.isFinite(artifact.dpi) || artifact.dpi <= 0) {
                return [];
            }
            const bboxMm = scannerBoundaryPhysicalBbox(artifact);
            const bboxMatches = ['height', 'left', 'top', 'width'].every(
                (key) => Math.abs(bboxMm[key] - exception.bboxMm[key]) <= SCANNER_BOUNDARY_BBOX_TOLERANCE_MM,
            );
            return bboxMatches
                ? [
                      {
                          artifact,
                          bboxMm,
                          index,
                      },
                  ]
                : [];
        });
        if (candidates.length !== 1) {
            stale.push({
                ...exception,
                matchCount: candidates.length,
            });
            continue;
        }
        const [candidate] = candidates;
        usedArtifacts.add(candidate.index);
        matched.push({
            artifact: candidate.artifact,
            bboxMm: candidate.bboxMm,
            exception,
        });
    }
    return {
        matched,
        stale,
        unexpected: artifacts.filter((_, index) => !usedArtifacts.has(index)),
    };
}

function scaledContentBox(previewOutput, finalGeometry) {
    const box = previewOutput?.contentBox;
    const previewRegion = previewOutput?.sourceRegion;
    const finalRegion = finalGeometry?.sourceRegion;
    if (
        !box ||
        !previewRegion ||
        !finalRegion ||
        previewRegion.widthPx <= 0 ||
        previewRegion.heightPx <= 0 ||
        finalRegion.widthPx <= 0 ||
        finalRegion.heightPx <= 0
    ) {
        return null;
    }
    const scaleX = finalRegion.widthPx / previewRegion.widthPx;
    const scaleY = finalRegion.heightPx / previewRegion.heightPx;
    return {
        xPx: box.xPx * scaleX,
        yPx: box.yPx * scaleY,
        widthPx: box.widthPx * scaleX,
        heightPx: box.heightPx * scaleY,
    };
}

function normalizedRectInSheet(rect, width, height, rotationDegrees = 0) {
    const fullWidth = rotationDegrees === 90 || rotationDegrees === 270 ? height : width;
    const fullHeight = rotationDegrees === 90 || rotationDegrees === 270 ? width : height;
    if (!rect || fullWidth <= 0 || fullHeight <= 0 || rect.widthPx <= 0 || rect.heightPx <= 0) {
        return null;
    }
    return {
        x: rect.xPx / fullWidth,
        y: rect.yPx / fullHeight,
        width: rect.widthPx / fullWidth,
        height: rect.heightPx / fullHeight,
        fullWidth,
        fullHeight,
    };
}

function forwardTransformAngleDegrees(transform) {
    const matrix = transform?.matrix;
    if (!Array.isArray(matrix) || matrix.length < 2 || !Array.isArray(matrix[0]) || !Array.isArray(matrix[1])) {
        return null;
    }
    const a = Number(matrix[0][0]);
    const c = Number(matrix[1][0]);
    if (!Number.isFinite(a) || !Number.isFinite(c)) {
        return null;
    }
    return (Math.atan2(c, a) * 180) / Math.PI;
}

function enginePlanParityFailures(analysis, previewOutputs, finalRow, summaryWarnings) {
    const failures = [];
    const previewOutput = previewOutputs.find((output) => output.half === finalRow.half);
    if (previewOutput === undefined) {
        return [`missing preview output for ${String(finalRow.half)}`];
    }
    const paleCollapseGrayscaleFallback =
        analysis.recommendedOutputMode === 'bw' &&
        finalRow.semanticMode === 'grayscale' &&
        Array.isArray(summaryWarnings) &&
        summaryWarnings.some((warning) => typeof warning === 'string' && PALE_COLLAPSE_WARNING_PATTERN.test(warning));
    if (
        finalRow.representation !== 'source-preserved' &&
        finalRow.semanticMode !== analysis.recommendedOutputMode &&
        !paleCollapseGrayscaleFallback
    ) {
        failures.push(`mode ${String(finalRow.semanticMode)} != ${String(analysis.recommendedOutputMode)}`);
    }
    const expectedTone = previewOutput.textToneDiagnostics;
    if (expectedTone !== undefined && finalRow.textToneApplied !== (expectedTone.applied === true)) {
        failures.push(`text tone applied=${String(finalRow.textToneApplied)} != canonical ${String(expectedTone.applied === true)}`);
    }
    const previewCrop = normalizedRectInSheet(
        previewOutput.cropRect,
        previewOutput.inputWidthPx,
        previewOutput.inputHeightPx,
        previewOutput.rotationDegrees ?? 0,
    );
    const finalGeometry = finalRow.renderGeometry;
    const finalCrop = normalizedRectInSheet(
        finalGeometry?.cropRect,
        finalGeometry?.inputWidthPx,
        finalGeometry?.inputHeightPx,
        finalRow.rotationDegrees ?? 0,
    );
    if (previewCrop !== null && finalCrop !== null) {
        const tolX = 1.0 / Math.max(1, Math.min(previewCrop.fullWidth, finalCrop.fullWidth)) + Number.EPSILON * 16;
        const tolY = 1.0 / Math.max(1, Math.min(previewCrop.fullHeight, finalCrop.fullHeight)) + Number.EPSILON * 16;
        if (
            Math.abs(previewCrop.x - finalCrop.x) > tolX ||
            Math.abs(previewCrop.width - finalCrop.width) > tolX * 2 ||
            Math.abs(previewCrop.y - finalCrop.y) > tolY ||
            Math.abs(previewCrop.height - finalCrop.height) > tolY * 2
        ) {
            failures.push(
                `crop rect ${JSON.stringify({ x: finalCrop.x, y: finalCrop.y, width: finalCrop.width, height: finalCrop.height })} != canonical ${JSON.stringify({ x: previewCrop.x, y: previewCrop.y, width: previewCrop.width, height: previewCrop.height })}`,
            );
        }
    }
    if (previewOutput.skewApplied === true) {
        const previewAngle = forwardTransformAngleDegrees(previewOutput.forwardTransform);
        const finalAngle = forwardTransformAngleDegrees(finalGeometry?.forwardTransform);
        if (previewAngle !== null && finalAngle !== null && Math.abs(previewAngle - finalAngle) > 0.05) {
            failures.push(`skew ${finalAngle.toFixed(4)} != canonical ${previewAngle.toFixed(4)}`);
        }
    }
    return failures;
}

async function runEnginePreview(sourcePdfPath, detectionPath, settings, pageNumber, fixtureDir, options = {}) {
    const { detection = true, previewDpi, tag = detection ? 'preview' : 'final-input-analysis' } = options;
    const previewBinPath = join(fixtureDir, `.${tag}-${String(pageNumber)}.bin`);
    try {
        const { report } = await runEngine(
            {
                kind: 'scan-convert',
                options: {
                    settings,
                    preview: pageNumber,
                    detection,
                    ...(previewDpi === undefined ? {} : { previewDpi }),
                },
            },
            detection ? [sourcePdfPath, detectionPath] : [sourcePdfPath],
            { outputPath: previewBinPath },
        );
        if (!report.preview) {
            throw new Error(`Engine preview for page ${String(pageNumber)} returned no preview payload`);
        }
        return report.preview;
    } finally {
        await rm(previewBinPath, { force: true });
    }
}

function parsePbmP4(bytes) {
    let index = 0;
    const readToken = () => {
        while (index < bytes.length) {
            const byte = bytes[index];
            if (byte === 0x23) {
                while (index < bytes.length && bytes[index] !== 0x0a) {
                    index += 1;
                }
            } else if (byte === 0x20 || byte === 0x09 || byte === 0x0a || byte === 0x0d) {
                index += 1;
            } else {
                break;
            }
        }
        const start = index;
        while (index < bytes.length) {
            const byte = bytes[index];
            if (byte === 0x20 || byte === 0x09 || byte === 0x0a || byte === 0x0d || byte === 0x23) {
                break;
            }
            index += 1;
        }
        return Buffer.from(bytes.subarray(start, index)).toString('ascii');
    };
    const magic = readToken();
    if (magic !== 'P4') {
        throw new Error(`Expected P4 PBM header, got "${magic}"`);
    }
    const width = Number.parseInt(readToken(), 10);
    const height = Number.parseInt(readToken(), 10);
    if (!Number.isSafeInteger(width) || width < 1 || !Number.isSafeInteger(height) || height < 1) {
        throw new Error(`Invalid P4 PBM dimensions: ${String(width)}x${String(height)}`);
    }
    // Exactly one whitespace byte separates the height token from the raster data.
    if (index >= bytes.length) {
        throw new Error('Truncated P4 PBM header');
    }
    index += 1;
    const rowBytes = Math.ceil(width / 8);
    if (bytes.length - index < rowBytes * height) {
        throw new Error(`Truncated P4 PBM data for ${String(width)}x${String(height)}`);
    }
    return {
        data: bytes.subarray(index, index + rowBytes * height),
        height,
        rowBytes,
        width,
    };
}

/**
 * Materialize a tight content PBM onto the full matched canvas when
 * `pdfImagePlacement` placed the embedded stream inside margins. Both
 * `scan-cleanup-artifact-audit.py` and `scannerBoundaryComponents` inspect
 * canvas-space coordinates, while `compare -metric AE` compares the raw
 * embedded stream directly.
 */
async function writeCanvasAlignedPbm(sourceMaskPath, targetCanvasPath, cleanMetadata) {
    const raw = await readFile(sourceMaskPath);
    const parsed = parsePbmP4(raw);
    const canvasWidth = Math.round(Number(cleanMetadata.canvasWidthPx) || parsed.width);
    const canvasHeight = Math.round(Number(cleanMetadata.canvasHeightPx) || parsed.height);
    const offsetX = Math.round(Number(cleanMetadata.placementOffsetXPx) || 0);
    const offsetY = Math.round(Number(cleanMetadata.placementOffsetYPx) || 0);
    const contentWidth = Math.round(Number(cleanMetadata.matchedCanvasContentWidthPx) || parsed.width);
    const contentHeight = Math.round(Number(cleanMetadata.matchedCanvasContentHeightPx) || parsed.height);
    const overflowLeft = Math.round(Number(cleanMetadata.matchedCanvasIntrinsicOverflowLeftPx) || 0);
    const overflowTop = Math.round(Number(cleanMetadata.matchedCanvasIntrinsicOverflowTopPx) || 0);
    if (
        !cleanMetadata.pdfImagePlacement ||
        (canvasWidth === parsed.width &&
            canvasHeight === parsed.height &&
            offsetX === 0 &&
            offsetY === 0 &&
            contentWidth === parsed.width &&
            contentHeight === parsed.height)
    ) {
        await writeFile(targetCanvasPath, raw);
        return;
    }
    const dstRowBytes = Math.ceil(canvasWidth / 8);
    const dstData = new Uint8Array(canvasHeight * dstRowBytes);
    const drawWidth = Math.max(1, contentWidth);
    const drawHeight = Math.max(1, contentHeight);
    for (let dy = 0; dy < drawHeight; dy += 1) {
        const canvasY = offsetY - overflowTop + dy;
        if (canvasY < 0 || canvasY >= canvasHeight) {
            continue;
        }
        const srcY = Math.min(parsed.height - 1, Math.floor((dy * parsed.height) / drawHeight));
        const srcRowOffset = srcY * parsed.rowBytes;
        const dstRowOffset = canvasY * dstRowBytes;
        for (let dx = 0; dx < drawWidth; dx += 1) {
            const canvasX = offsetX - overflowLeft + dx;
            if (canvasX < 0 || canvasX >= canvasWidth) {
                continue;
            }
            const srcX = Math.min(parsed.width - 1, Math.floor((dx * parsed.width) / drawWidth));
            if ((parsed.data[srcRowOffset + (srcX >> 3)] >> (7 - (srcX & 7))) & 1) {
                dstData[dstRowOffset + (canvasX >> 3)] |= 1 << (7 - (canvasX & 7));
            }
        }
    }
    const header = Buffer.from(`P4\n${String(canvasWidth)} ${String(canvasHeight)}\n`, 'ascii');
    await writeFile(targetCanvasPath, Buffer.concat([header, dstData]));
}

async function locateConversionJobScratchDir(conversionScratch) {
    const entries = (await readdir(conversionScratch, { withFileTypes: true }).catch(() => [])).filter((entry) => entry.isDirectory());
    return entries.length === 1 ? join(conversionScratch, entries[0].name) : null;
}

export function requireFinalPerPageRows(convertReport) {
    const rows = Array.isArray(convertReport?.perPageStreamSizes) ? convertReport.perPageStreamSizes : [];
    const expectedOutputs = Array.isArray(convertReport?.outputMappings)
        ? convertReport.outputMappings.filter((mapping) => mapping.outputOrdinal !== null).length
        : 0;
    if (rows.length !== expectedOutputs) {
        throw new Error(
            `Scan conversion diagnostics emitted ${String(rows.length)} perPageStreamSizes row(s) for ${String(expectedOutputs)} output page(s)`,
        );
    }
    return rows;
}

export function collectAutomaticCompactPreservedPages(combinedPages) {
    return combinedPages.filter((page) => page.representation === 'preserved-compact-source' && page.preserveOriginalQuality !== true);
}

async function verifyFixture(fixture, expectedFixture, workRoot, sourceAdmission) {
    const fixtureOptions = resolveFixtureOptions(fixture);
    const engineSettings = {
        ...fixtureOptions,
        ...(fixture.preserveOriginalQuality === true ? { preserveOriginalQuality: true } : {}),
    };
    const report = assertionReporter(fixture.id);
    const fixtureDir = join(workRoot, fixture.id);
    await mkdir(fixtureDir, { recursive: true });
    console.log(`\n${fixture.id}`);

    const detection = await detectFile(fixture.pdfPath, engineSettings, fixtureDir, true);
    const analyzedRuns = await Promise.all(
        fixture.pages.map(async (pageNumber) => {
            const analysis = await readVerdict(detection.path, pageNumber);
            const analysisMetadataPath = join(fixtureDir, `analysis-${String(pageNumber)}.json`);
            await writeFile(analysisMetadataPath, `${JSON.stringify(analysis, null, 2)}\n`);
            const sourceDpi = Number(analysis.sourcePageMetadata?.sourceDpi) || 300;
            const detectionDpi = Number(analysis.outputModeDiagnostics?.analysisDpi) || Math.min(DETECTION_DPI, sourceDpi);
            return {
                analysis,
                analysisMetadataPath,
                detectionDpi,
                pageNumber,
                sourceDpi,
            };
        }),
    );

    const conversionScratch = join(fixtureDir, '.engine-conversion-scratch');
    await mkdir(conversionScratch, { recursive: true });
    const outputPdfPath = join(fixtureDir, `${fixture.id}.pdf`);
    const diagnosticMaskPages = Array.from({ length: fixture.pages.length * 2 }, (_, index) => index + 1);
    let convertReport;
    let combineWallMs;
    const maskCopies = new Map();
    try {
        const combineStartedAt = performance.now();
        const result = await runEngine(
            {
                kind: 'scan-convert',
                options: {
                    settings: engineSettings,
                    pages: fixture.pages,
                    detection: true,
                    diagnostics: true,
                    diagnosticMaskPages,
                },
            },
            [fixture.pdfPath, detection.path],
            { outputPath: outputPdfPath, scratch: conversionScratch },
        );
        combineWallMs = performance.now() - combineStartedAt;
        if (!result.output || !result.report.summary) {
            throw new Error(`Scan conversion for fixture "${fixture.id}" did not produce a PDF`);
        }
        convertReport = result.report;
        const jobScratchDir = await locateConversionJobScratchDir(conversionScratch);
        if (jobScratchDir !== null) {
            for (const row of convertReport.perPageStreamSizes) {
                const outputPageNumber = row.outputPageNumber;
                const maskSource = join(jobScratchDir, `mask-${String(outputPageNumber)}.pbm`);
                if (await readableFile(maskSource)) {
                    const stagedMask = join(fixtureDir, `output-mask-${String(outputPageNumber)}.pbm`);
                    await copyFile(maskSource, stagedMask);
                    maskCopies.set(outputPageNumber, stagedMask);
                }
            }
        }
    } finally {
        await rm(conversionScratch, { force: true, recursive: true });
    }

    const finalRowsBySourcePage = new Map();
    const rawRows = requireFinalPerPageRows(convertReport);
    for (const row of rawRows) {
        const list = finalRowsBySourcePage.get(row.sourcePageNumber) ?? [];
        list.push(row);
        finalRowsBySourcePage.set(row.sourcePageNumber, list);
    }

    const previewRuns = await mapWithConcurrency(analyzedRuns, corpusPageConcurrency, async (page) => {
        const finalRows = finalRowsBySourcePage.get(page.pageNumber) ?? [];
        const renderDpi = Number(finalRows[0]?.renderDpi) || page.sourceDpi;
        const settledPreview = await runEnginePreview(fixture.pdfPath, detection.path, engineSettings, page.pageNumber, fixtureDir, {
            detection: true,
            tag: 'preview',
        });
        const previewOutputs = [];
        const previewMetadataPaths = [];
        for (const [outputIndex, output] of (settledPreview.outputs ?? []).entries()) {
            const metadataPath = join(fixtureDir, `preview-${String(page.pageNumber)}-${String(outputIndex)}.json`);
            await writeFile(metadataPath, `${JSON.stringify(output.metadata, null, 2)}\n`);
            previewOutputs.push(output.metadata);
            previewMetadataPaths.push(metadataPath);
        }
        if (previewOutputs.length === 0) {
            throw new Error(`Preview plan for page ${String(page.pageNumber)} produced no output metadata`);
        }

        const finalAnalysisMetadataPath = join(fixtureDir, `final-input-analysis-${String(page.pageNumber)}.json`);
        const finalInputAnalysis =
            settledPreview.pageMetadata?.recommendedOutputMode !== undefined ? settledPreview.pageMetadata : page.analysis;
        await writeFile(finalAnalysisMetadataPath, `${JSON.stringify(finalInputAnalysis, null, 2)}\n`);
        return {
            ...page,
            finalAnalysisMetadataPath,
            finalInputAnalysis,
            previewMetadataPaths,
            previewOutputs,
            renderDpi,
            requestedRenderDpi: renderDpi,
        };
    });

    const combinedPages = [];
    const planParityFailures = [];
    const outputMetadataPathsBySourcePage = new Map();
    const summaryWarnings = convertReport.summary.warnings ?? [];
    for (const page of previewRuns) {
        const expectedPage = expectedFixture?.pages?.[String(page.pageNumber)];
        const pageFinalRows = (finalRowsBySourcePage.get(page.pageNumber) ?? []).sort(
            (left, right) => left.outputPageNumber - right.outputPageNumber,
        );
        const pageMetadataPaths = [];
        for (const [outputIndex, finalRow] of pageFinalRows.entries()) {
            const parityFailures = enginePlanParityFailures(page.analysis, page.previewOutputs, finalRow, summaryWarnings);
            planParityFailures.push(
                ...parityFailures.map((failure) => `page ${String(page.pageNumber)} ${String(finalRow.half)}: ${failure}`),
            );
            const previewOutput = page.previewOutputs.find((output) => output.half === finalRow.half) ?? page.previewOutputs[outputIndex];
            const geometry = finalRow.renderGeometry ?? {};
            const contentBox = scaledContentBox(previewOutput, geometry);
            const cleanMetadata = {
                ...geometry,
                half: finalRow.half,
                outputMode: finalRow.semanticMode,
                renderDpi: finalRow.renderDpi,
                rotationDegrees: finalRow.rotationDegrees,
                sourcePageIndex: finalRow.sourcePageNumber - 1,
                illuminationNormalized: finalRow.illuminationNormalized,
                binarizationMode: finalRow.binarizationMode,
                ...(finalRow.preservationReason === 'auto-mixed-trusted-mrc-tone-preserved' ? { trustedMrcBackgroundPreserved: true } : {}),
                ...(contentBox ? { contentBox } : {}),
                ...(previewOutput?.contentDiagnostics ? { contentDiagnostics: previewOutput.contentDiagnostics } : {}),
            };
            const cleanMetadataPath = join(fixtureDir, `clean-${String(page.pageNumber)}-${String(outputIndex)}.json`);
            await writeFile(cleanMetadataPath, `${JSON.stringify(cleanMetadata, null, 2)}\n`);
            pageMetadataPaths.push(cleanMetadataPath);

            const stagedMaskPath = maskCopies.get(finalRow.outputPageNumber) ?? null;
            let bilevelPath = null;
            let rawBilevelPath = null;
            let foregroundMaskPath = null;
            if (stagedMaskPath !== null) {
                if (finalRow.representation === 'bilevel') {
                    bilevelPath = join(fixtureDir, `clean-${String(page.pageNumber)}-${String(outputIndex)}.pbm`);
                    rawBilevelPath = stagedMaskPath;
                    await writeCanvasAlignedPbm(stagedMaskPath, bilevelPath, cleanMetadata);
                } else if (finalRow.representation === 'mixed' && (finalRow.streamBytes?.foregroundMask ?? 0) > 0) {
                    foregroundMaskPath = join(fixtureDir, `clean-${String(page.pageNumber)}-${String(outputIndex)}-mask.pbm`);
                    await writeCanvasAlignedPbm(stagedMaskPath, foregroundMaskPath, cleanMetadata);
                }
            }
            combinedPages.push({
                bilevelPath,
                foregroundMaskPath,
                metadata: cleanMetadata,
                mode: finalRow.semanticMode ?? page.analysis.recommendedOutputMode,
                pdfPage: finalRow.outputPageNumber,
                preservationReason: finalRow.preservationReason ?? null,
                preserveOriginalQuality: fixture.preserveOriginalQuality === true,
                rawBilevelPath,
                renderDpi: finalRow.renderDpi ?? page.renderDpi,
                representation: finalRow.representation,
                sourcePageNumber: page.pageNumber,
            });
        }
        outputMetadataPathsBySourcePage.set(page.pageNumber, pageMetadataPaths);
        if (expectedPage) {
            report.add(
                `page ${String(page.pageNumber)} resolved mode`,
                page.analysis.recommendedOutputMode === expectedPage.mode,
                `${String(page.analysis.recommendedOutputMode)} (expected ${expectedPage.mode})`,
            );
            report.add(
                `page ${String(page.pageNumber)} recommendation reason`,
                page.analysis.recommendedOutputModeReason === expectedPage.reason,
                `${String(page.analysis.recommendedOutputModeReason)} (expected ${expectedPage.reason})`,
            );
            const confidence = Number(page.analysis.recommendedOutputModeConfidence);
            report.add(
                `page ${String(page.pageNumber)} confidence`,
                confidence >= expectedPage.minConfidence,
                `${confidence.toFixed(4)} (minimum ${expectedPage.minConfidence.toFixed(2)})`,
            );
            report.add(
                `page ${String(page.pageNumber)} output count`,
                pageFinalRows.length === expectedPage.outputCount,
                `${String(pageFinalRows.length)} (expected ${String(expectedPage.outputCount)})`,
            );
        }
    }
    combinedPages.sort((left, right) => left.pdfPage - right.pdfPage);

    report.add(
        '150-DPI preview plan matches final render',
        planParityFailures.length === 0,
        planParityFailures.length === 0
            ? `${String(combinedPages.length)} output(s) preserve mode, crop, skew, and text-tone identity`
            : planParityFailures.slice(0, 8).join('; '),
    );
    const missingDiagnosticsPages = previewRuns
        .filter((page) => page.analysis.outputModeDiagnostics === undefined)
        .map((page) => page.pageNumber);
    report.add(
        'automatic decision evidence coverage',
        missingDiagnosticsPages.length === 0,
        missingDiagnosticsPages.length === 0
            ? `${String(previewRuns.length)}/${String(previewRuns.length)} page(s)`
            : `missing pages ${missingDiagnosticsPages.slice(0, 20).join(', ')}`,
    );
    const modeEvidence = crossResolutionModeEvidence(previewRuns);
    report.add(
        '150-DPI Auto mode preserves material final-input evidence',
        modeEvidence.destructivePages.length === 0,
        modeEvidence.destructivePages.length === 0
            ? `${String(previewRuns.length)}/${String(previewRuns.length)} page(s)`
            : modeEvidence.destructivePages.slice(0, 20).join(', '),
    );
    report.add(
        'cross-resolution Auto mode differences are conservative',
        modeEvidence.destructivePages.length === 0,
        modeEvidence.unstablePages.length === 0 ? 'exact agreement' : modeEvidence.unstablePages.slice(0, 20).join(', '),
    );
    const unauthorizedSourceMrcPages = combinedPages.filter(
        (page) => page.metadata.layeredForegroundKind === 'source-mrc' && page.preserveOriginalQuality !== true,
    );
    report.add(
        'fresh raster pages do not publish source-MRC layers',
        unauthorizedSourceMrcPages.length === 0,
        unauthorizedSourceMrcPages.length === 0
            ? 'none'
            : unauthorizedSourceMrcPages.map((page) => String(page.sourcePageNumber)).join(', '),
    );

    const preservedPages = collectAutomaticCompactPreservedPages(combinedPages);
    if (preservedPages.length > 0) {
        report.add(
            'compact source-layer retention',
            true,
            `${String(preservedPages.length)} automatic page(s) kept their original image objects`,
        );
    }

    const pageStructure = await run('qpdf', ['--show-pages', outputPdfPath]);
    await writeFile(join(fixtureDir, 'qpdf-show-pages.txt'), pageStructure.stdout);
    const pageContentCounts = parseQpdfPageContentCounts(pageStructure.stdout);
    const missingContentPages = pageContentCounts.filter((page) => page.contentStreamCount < 1);
    report.add(
        'output pages expose at least one content stream each',
        pageContentCounts.length === combinedPages.length && missingContentPages.length === 0,
        missingContentPages.length === 0
            ? `${String(pageContentCounts.length)} page(s), all non-empty`
            : `missing content streams: ${missingContentPages.map((page) => `${String(page.pageNumber)}:${String(page.contentStreamCount)}`).join(', ')}`,
    );

    const bilevelPages = combinedPages.filter((page) => page.bilevelPath !== null);
    const layeredPages = combinedPages.filter((page) => page.foregroundMaskPath !== null);

    const imageListingResult = await run('pdfimages', ['-list', outputPdfPath]);
    await writeFile(join(fixtureDir, 'pdfimages-list.txt'), imageListingResult.stdout);
    const imageListing = parsePdfImages(imageListingResult.stdout);
    const sourceImageListingResult = await run('pdfimages', ['-list', fixture.pdfPath]);
    await writeFile(join(fixtureDir, 'source-pdfimages-list.txt'), sourceImageListingResult.stdout);
    const sourceImageListing = parsePdfImages(sourceImageListingResult.stdout);
    const sourceRawPrefix = join(fixtureDir, 'source-raw-stream');
    const outputRawPrefix = join(fixtureDir, 'output-raw-stream');
    await Promise.all([
        run('pdfimages', ['-all', fixture.pdfPath, sourceRawPrefix]),
        run('pdfimages', ['-all', outputPdfPath, outputRawPrefix]),
    ]);

    const compactStreamHashes = [];
    const pageClassSizeBudgets = [];
    for (const [outputPageIndex, page] of combinedPages.entries()) {
        const expectsPreservedMrc =
            page.representation === 'preserved-compact-source' && selectMrcStreamPair(sourceImageListing, page.sourcePageNumber) !== null;
        if (!expectsPreservedMrc) {
            continue;
        }
        const sourcePair = selectMrcStreamPair(sourceImageListing, page.sourcePageNumber);
        const outputPair = selectMrcStreamPair(imageListing, outputPageIndex + 1);
        if (sourcePair === null || outputPair === null) {
            report.add(
                `output page ${String(outputPageIndex + 1)} compact stream identity`,
                false,
                sourcePair === null ? 'source JPX/JBIG2 MRC pair not found' : 'output JPX/JBIG2 MRC pair not found',
            );
            continue;
        }
        const sourceForegroundPath = extractedStreamPath(sourceRawPrefix, sourcePair.foreground, 'jp2');
        const outputForegroundPath = extractedStreamPath(outputRawPrefix, outputPair.foreground, 'jp2');
        const sourceMaskPath = extractedStreamPath(sourceRawPrefix, sourcePair.mask, 'jb2e');
        const outputMaskPath = extractedStreamPath(outputRawPrefix, outputPair.mask, 'jb2e');
        const [sourceForegroundHash, outputForegroundHash, sourceMaskHash, outputMaskHash] = await Promise.all([
            sha256File(sourceForegroundPath),
            sha256File(outputForegroundPath),
            sha256File(sourceMaskPath),
            sha256File(outputMaskPath),
        ]);
        const hashesMatch = sourceForegroundHash === outputForegroundHash && sourceMaskHash === outputMaskHash;
        compactStreamHashes.push({
            outputPageNumber: outputPageIndex + 1,
            sourcePageNumber: page.sourcePageNumber,
            foreground: {
                outputSha256: outputForegroundHash,
                sourceSha256: sourceForegroundHash,
            },
            mask: {
                outputSha256: outputMaskHash,
                sourceSha256: sourceMaskHash,
            },
            passed: hashesMatch,
        });
        const sourceBackgroundImages = sourceImageListing.filter(
            (image) =>
                image.page === page.sourcePageNumber &&
                image.type === 'image' &&
                image.bitsPerComponent > 1 &&
                image.number !== sourcePair.foreground.number,
        );
        const outputBackgroundImages = imageListing.filter(
            (image) =>
                image.page === outputPageIndex + 1 &&
                image.type === 'image' &&
                image.bitsPerComponent > 1 &&
                image.number !== outputPair.foreground.number,
        );
        const [sourceBackgroundBytes, outputBackgroundBytes] = await Promise.all([
            extractedImageBytes(sourceRawPrefix, sourceBackgroundImages),
            extractedImageBytes(outputRawPrefix, outputBackgroundImages),
        ]);
        const maximumBackgroundBytes = Math.ceil(Math.max(sourceBackgroundBytes * 1.5, 96 * 1024));
        const backgroundBudgetPassed = outputBackgroundBytes <= maximumBackgroundBytes;
        pageClassSizeBudgets.push({
            class: 'preserved-compact-source',
            maximumBytes: maximumBackgroundBytes,
            outputBytes: outputBackgroundBytes,
            outputPageNumber: outputPageIndex + 1,
            passed: backgroundBudgetPassed,
            sourceBytes: sourceBackgroundBytes,
        });
        report.add(
            `output page ${String(outputPageIndex + 1)} compact stream identity`,
            hashesMatch,
            hashesMatch ? 'JPX foreground and JBIG2 mask are byte-identical to source' : 'foreground or mask hash differs from source',
        );
        report.add(
            `output page ${String(outputPageIndex + 1)} compact background budget`,
            backgroundBudgetPassed,
            `${String(outputBackgroundBytes)} B (maximum ${String(maximumBackgroundBytes)} B; ` +
                `${String(sourceBackgroundBytes)} B source background)`,
        );
    }
    await writeFile(join(fixtureDir, 'compact-stream-hash-audit.json'), `${JSON.stringify(compactStreamHashes, null, 2)}\n`);

    for (const [outputPageIndex, page] of combinedPages.entries()) {
        if (page.mode === 'bw') {
            continue;
        }
        const sourceContinuousImages = sourceImageListing.filter(
            (image) => image.page === page.sourcePageNumber && image.type === 'image' && image.bitsPerComponent > 1,
        );
        const outputContinuousImages = imageListing.filter(
            (image) => image.page === outputPageIndex + 1 && image.type === 'image' && image.bitsPerComponent > 1,
        );
        const maximumSourceWidth = Math.max(0, ...sourceContinuousImages.map((image) => image.width));
        const maximumSourceHeight = Math.max(0, ...sourceContinuousImages.map((image) => image.height));
        const oversized = outputContinuousImages.filter((image) => image.width > maximumSourceWidth || image.height > maximumSourceHeight);
        report.add(
            `output page ${String(outputPageIndex + 1)} continuous-tone dimensions`,
            sourceContinuousImages.length > 0 && outputContinuousImages.length > 0 && oversized.length === 0,
            oversized.length === 0
                ? `${String(outputContinuousImages.length)} image(s) within source ${String(maximumSourceWidth)}x${String(maximumSourceHeight)}`
                : `upscaled ${oversized.map((image) => `${String(image.width)}x${String(image.height)}`).join(', ')}`,
        );
    }

    for (const page of bilevelPages) {
        const sourceImages = sourceImageListing.filter((image) => image.page === page.sourcePageNumber);
        const outputImages = imageListing.filter((image) => image.page === page.pdfPage);
        const [sourcePageImageBytes, outputPageImageBytes] = await Promise.all([
            extractedImageBytes(sourceRawPrefix, sourceImages),
            extractedImageBytes(outputRawPrefix, outputImages),
        ]);
        // Binary cleanup can modestly increase the encoded JBIG2/CCITT stream
        // even when it retains the source raster's measured grid.
        const maximumBilevelBytes = Math.ceil(sourcePageImageBytes * 1.65);
        const bilevelBudgetPassed = outputPageImageBytes <= maximumBilevelBytes;
        pageClassSizeBudgets.push({
            class: 'bilevel',
            maximumBytes: maximumBilevelBytes,
            outputBytes: outputPageImageBytes,
            outputPageNumber: page.pdfPage,
            passed: bilevelBudgetPassed,
            sourceBytes: sourcePageImageBytes,
        });
        report.add(
            `output page ${String(page.pdfPage)} bilevel stream budget`,
            bilevelBudgetPassed,
            `${String(outputPageImageBytes)} B (maximum ${String(maximumBilevelBytes)} B; ` +
                `${String(sourcePageImageBytes)} B source image streams)`,
        );
    }
    await writeFile(join(fixtureDir, 'page-class-size-budget.json'), `${JSON.stringify(pageClassSizeBudgets, null, 2)}\n`);

    for (const page of bilevelPages) {
        const image = imageListing.find((candidate) => candidate.page === page.pdfPage && candidate.type === 'image');
        report.add(
            `output page ${String(page.pdfPage)} is 1-bit JBIG2`,
            image?.bitsPerComponent === 1 && image.encoding === 'jbig2',
            image ? `${String(image.bitsPerComponent)}-bit ${image.encoding}` : 'no image found',
        );
    }
    for (const page of layeredPages) {
        const mask = imageListing.find((candidate) => candidate.page === page.pdfPage && candidate.type === 'stencil');
        report.add(
            `output page ${String(page.pdfPage)} foreground mask is 1-bit JBIG2`,
            mask?.bitsPerComponent === 1 && mask.encoding === 'jbig2',
            mask ? `${String(mask.bitsPerComponent)}-bit ${mask.encoding}` : 'no mask found',
        );
    }

    const boundaryComponentAudits = await mapWithConcurrency(layeredPages, corpusPageConcurrency, async (page) => {
        const result = await run('magick', [
            page.foregroundMaskPath,
            '-define',
            'connected-components:verbose=true',
            '-connected-components',
            '8',
            'null:',
        ]);
        const components = parseConnectedComponents(`${result.stdout}\n${result.stderr}`);
        return {
            artifacts: scannerBoundaryComponents(components, page.metadata.canvasWidthPx, page.metadata.canvasHeightPx, page.renderDpi),
            page,
        };
    });
    const boundaryArtifacts = boundaryComponentAudits.flatMap(({ artifacts, page }) =>
        artifacts.map((component) => ({
            ...component,
            dpi: page.renderDpi,
            pdfPage: page.pdfPage,
        })),
    );
    const boundaryReconciliation = reconcileScannerBoundaryExceptions(boundaryArtifacts, expectedFixture?.scannerBoundaryExceptions ?? []);
    report.add(
        'configured scanner-boundary exceptions match one-to-one',
        boundaryReconciliation.stale.length === 0,
        boundaryReconciliation.stale.length === 0
            ? `${String(boundaryReconciliation.matched.length)} physical bbox exception(s) matched exactly once`
            : boundaryReconciliation.stale
                  .map((exception) => `page ${String(exception.page)} ${exception.reason}: ${String(exception.matchCount)} match(es)`)
                  .join('; '),
    );
    const unexpectedBoundaryArtifacts = boundaryReconciliation.unexpected;
    report.add(
        'layered foregrounds contain no unexpected vertical scanner-boundary components',
        unexpectedBoundaryArtifacts.length === 0,
        unexpectedBoundaryArtifacts.length === 0
            ? `${String(layeredPages.length)} reconstructed layer(s) inspected; ` +
                  `${String(boundaryReconciliation.matched.length)} ledger exception(s) consumed`
            : unexpectedBoundaryArtifacts
                  .slice(0, 8)
                  .map(
                      (component) =>
                          `page ${String(component.pdfPage)} ${String(component.width)}x${String(component.height)}` +
                          `+${String(component.left)}+${String(component.top)} area=${String(component.area)}`,
                  )
                  .join('; '),
    );

    if (bilevelPages.length > 0) {
        const extractedPrefix = join(fixtureDir, 'extracted');
        const firstBilevelPdfPage = Math.min(...bilevelPages.map((page) => page.pdfPage));
        const lastBilevelPdfPage = Math.max(...bilevelPages.map((page) => page.pdfPage));
        await run('pdfimages', [
            '-f',
            String(firstBilevelPdfPage),
            '-l',
            String(lastBilevelPdfPage),
            '-png',
            outputPdfPath,
            extractedPrefix,
        ]);
        const extractedImages = imageListing.filter(
            (candidate) => candidate.page >= firstBilevelPdfPage && candidate.page <= lastBilevelPdfPage,
        );
        for (const page of bilevelPages) {
            const embeddedImage = imageListing.find((candidate) => candidate.page === page.pdfPage && candidate.type === 'image');
            const extractedIndex = embeddedImage === undefined ? -1 : extractedImages.indexOf(embeddedImage);
            const extractedPath = extractedIndex < 0 ? '' : `${extractedPrefix}-${String(extractedIndex).padStart(3, '0')}.png`;
            if (!extractedPath || !(await readableFile(extractedPath))) {
                report.add(`output page ${String(page.pdfPage)} PBM roundtrip`, false, 'embedded image extraction was not found');
                continue;
            }
            const comparison = await run('compare', ['-metric', 'AE', page.rawBilevelPath ?? page.bilevelPath, extractedPath, 'null:'], {
                allowFailure: true,
            });
            const metricMatch = /^\s*([0-9.e+-]+)/iu.exec(comparison.stderr);
            const absoluteError = metricMatch ? Number(metricMatch[1]) : Number.NaN;
            report.add(
                `output page ${String(page.pdfPage)} PBM roundtrip`,
                absoluteError === 0,
                `absolute error ${Number.isFinite(absoluteError) ? String(absoluteError) : comparison.stderr.trim()} (exit ${String(comparison.code)})`,
            );
        }
    }

    const mediaBoxResult = await run('pdfinfo', ['-f', '1', '-l', String(combinedPages.length), '-box', outputPdfPath]);
    await writeFile(join(fixtureDir, 'pdfinfo-box.txt'), mediaBoxResult.stdout);
    const boxes = parseMediaBoxes(mediaBoxResult.stdout);
    const boxKeys = new Set(boxes.map((box) => box.map((value) => value.toFixed(2)).join('x')));
    report.add(
        'uniform MediaBoxes',
        boxes.length === combinedPages.length && boxKeys.size === 1,
        boxes.length === 0 ? 'no MediaBoxes found' : [...boxKeys].join(', '),
    );

    const artifactAuditDir = join(fixtureDir, 'artifact-audit');
    const artifactAuditSummaryPath = join(artifactAuditDir, 'summary.json');
    const sourcePageSequence = combinedPages.map((page) => String(page.sourcePageNumber)).join(',');
    const artifactAudit = await run(
        'python3',
        [
            join(projectRoot, 'scripts/diagnostics/scan-cleanup-artifact-audit.py'),
            '--source-pdf',
            fixture.pdfPath,
            '--output-pdf',
            outputPdfPath,
            '--metadata-dir',
            fixtureDir,
            '--analysis-metadata-dir',
            fixtureDir,
            '--artifact-dir',
            artifactAuditDir,
            '--dpi',
            String(DETECTION_DPI),
            '--source-pages',
            sourcePageSequence,
            '--metadata-pages',
            sourcePageSequence,
            '--worst-count',
            String(Math.min(48, combinedPages.length)),
        ],
        { allowFailure: true },
    );
    await Promise.all([
        writeFile(join(fixtureDir, 'artifact-audit-stdout.log'), artifactAudit.stdout),
        writeFile(join(fixtureDir, 'artifact-audit-stderr.log'), artifactAudit.stderr),
    ]);
    const artifactAuditSummary = (await readableFile(artifactAuditSummaryPath))
        ? JSON.parse(await readFile(artifactAuditSummaryPath, 'utf8'))
        : null;
    const artifactFailures = artifactAuditSummary?.acceptanceFailures ?? [];
    const neighborFailures = artifactAuditSummary?.neighborComparisons?.failures ?? [];
    report.add(
        'assembled artifact image-quality audit',
        artifactAudit.code === 0 && artifactAuditSummary !== null && artifactFailures.length === 0 && neighborFailures.length === 0,
        artifactAuditSummary === null
            ? `audit did not publish summary (exit ${String(artifactAudit.code)}): ${artifactAudit.stderr.trim()}`
            : `${String(artifactAuditSummary.evaluatedPages)}/${String(combinedPages.length)} page(s),` +
                  ` ${String(artifactFailures.length)} page failure(s),` +
                  ` ${String(neighborFailures.length)} neighbor failure(s)`,
    );

    const outputBytes = (await stat(outputPdfPath)).size;
    const sourceBytes = (await stat(fixture.pdfPath)).size;
    const outputToSourceRatio = outputBytes / sourceBytes;
    const actualModeDistribution = Object.fromEntries(
        OUTPUT_MODES.map((mode) => [mode, combinedPages.filter((page) => page.mode === mode).length]),
    );
    if (expectedFixture?.expectedModeDistribution) {
        const modeDistribution = compareModeDistribution(
            combinedPages.map((page) => page.mode),
            expectedFixture.expectedModeDistribution,
        );
        const formatDistribution = (distribution) =>
            OUTPUT_MODES.filter((mode) => distribution[mode] > 0)
                .map((mode) => `${mode}=${String(distribution[mode])}`)
                .join(', ');
        report.add(
            'output mode distribution',
            modeDistribution.passed,
            `${formatDistribution(modeDistribution.actual)} (expected ${formatDistribution(modeDistribution.expected)})`,
        );
    }
    if (expectedFixture?.expectedOutputBytes) {
        const lower = expectedFixture.expectedOutputBytes * 0.7;
        const upper = expectedFixture.expectedOutputBytes * 1.3;
        report.add(
            'output size envelope',
            outputBytes >= lower && outputBytes <= upper,
            `${outputBytes.toLocaleString('en-US')} B (expected ${expectedFixture.expectedOutputBytes.toLocaleString('en-US')} B ±30%)`,
        );
    }
    if (expectedFixture?.maxOutputToSourceRatio) {
        report.add(
            'output/source size budget',
            outputToSourceRatio <= expectedFixture.maxOutputToSourceRatio,
            `${outputToSourceRatio.toFixed(3)}x (maximum ${expectedFixture.maxOutputToSourceRatio.toFixed(3)}x)`,
        );
    }
    if (expectedFixture?.requireOutputSmallerThanSource === true) {
        report.add('output is smaller than source', outputToSourceRatio < 1, `${outputToSourceRatio.toFixed(3)}x (required <1.000x)`);
    }

    const pageEvidence = previewRuns.map((page) => ({
        analysisMetadataPath: page.analysisMetadataPath,
        confidence: page.analysis.recommendedOutputModeConfidence,
        detectionDpi: page.detectionDpi,
        diagnostics: page.analysis.outputModeDiagnostics ?? null,
        finalInputAnalysisMetadataPath: page.finalAnalysisMetadataPath,
        finalInputConfidence: page.finalInputAnalysis.recommendedOutputModeConfidence,
        finalInputDiagnostics: page.finalInputAnalysis.outputModeDiagnostics ?? null,
        finalInputMode: page.finalInputAnalysis.recommendedOutputMode,
        finalInputReason: page.finalInputAnalysis.recommendedOutputModeReason,
        mode: page.analysis.recommendedOutputMode,
        outputMetadataPaths: outputMetadataPathsBySourcePage.get(page.pageNumber) ?? [],
        pageNumber: page.pageNumber,
        previewMetadataPaths: page.previewMetadataPaths,
        reason: page.analysis.recommendedOutputModeReason,
        renderDpi: page.renderDpi,
        requestedRenderDpi: page.requestedRenderDpi,
        sourceDpi: page.sourceDpi,
    }));
    await writeFile(join(fixtureDir, 'page-evidence.json'), `${JSON.stringify(pageEvidence, null, 2)}\n`);
    const fixtureReport = {
        ...report,
        actualModeDistribution,
        actualSha256: sourceAdmission.actualSha256,
        admissionStatus: sourceAdmission.admissionStatus,
        fixturePath: fixture.pdfPath,
        expectedSha256: sourceAdmission.expectedSha256,
        outputBytes,
        outputToSourceRatio,
        outputPdfPath,
        pageCount: previewRuns.length,
        pageEvidencePath: join(fixtureDir, 'page-evidence.json'),
        artifactAuditSummaryPath,
        sourceAdmission: {
            actualSha256: sourceAdmission.actualSha256,
            expectedSha256: sourceAdmission.expectedSha256,
            reason: sourceAdmission.reason,
            status: sourceAdmission.admissionStatus,
        },
        timing: { combineWallMs },
    };
    await writeFile(join(fixtureDir, 'fixture-report.json'), `${JSON.stringify(fixtureReport, null, 2)}\n`);
    return fixtureReport;
}

async function writeFixtureAdmissionReport(fixture, admission, workRoot) {
    const fixtureDir = join(workRoot, fixture.id);
    await mkdir(fixtureDir, { recursive: true });
    const report = {
        actualSha256: admission.actualSha256,
        admissionStatus: admission.admissionStatus,
        error: admission.error,
        expectedSha256: admission.expectedSha256,
        fixtureId: fixture.id,
        fixturePath: fixture.pdfPath,
        reason: admission.reason,
        sourceAdmission: {
            actualSha256: admission.actualSha256,
            expectedSha256: admission.expectedSha256,
            reason: admission.reason,
            status: admission.admissionStatus,
        },
    };
    const reportPath = join(fixtureDir, 'fixture-admission.json');
    const serialized = `${JSON.stringify(report, null, 2)}\n`;
    await writeFile(reportPath, serialized);
    return {
        ...admission,
        admissionReportPath: reportPath,
    };
}

const execute = promisify(execFile);
const causes = ['leftover', 'letter', 'margins', 'split', 'crop', 'tilt', 'erased', 'blank', 'mode', 'size', 'readingOrder'];

// Keep entire fixture families together. These are constructed books, not editions.
async function publicBooks(root, labelSynthetic) {
    const { stdout } = await execute(process.env.SCAN_HARNESS ?? 'native/target/release/scan-cleanup-harness', [
        '--book-inputs',
        '--baseline',
        'native/scan-cleanup/harness-baseline.json',
        '--out',
        root,
    ]);
    const groups = Object.groupBy(JSON.parse(stdout), ({ id }) => {
        if (id.startsWith('spread-')) {
            return id.replace(/-\d+$/, '');
        }
        if (id.startsWith('synthetic-skew')) {
            return 'tilted';
        }
        if (id.startsWith('synthetic-manuscript')) {
            return 'plates';
        }
        return id.split('-')[0];
    });
    const books = [];
    for (const [name, sheets] of Object.entries(groups)) {
        const pdf = await PDFDocument.create();
        for (const sheet of sheets) {
            const { id, dpi } = sheet;
            const png = await readFile(join(root, id + '.png'));
            if (id.startsWith('synthetic-')) {
                await labelSynthetic(sheet, png);
            }
            const image = await pdf.embedPng(png);
            const { width, height } = image.scale(72 / dpi);
            pdf.addPage([width, height]).drawImage(image, { width, height });
        }
        const path = join(root, name + '.pdf');
        await writeFile(path, await pdf.save());
        books.push({ name, path, sheets });
    }
    return books;
}

// Bounded grayscale decode of the actual PDF, including sparse pages. Poppler
// writes a binary PGM to stdout when no output prefix is given.
async function raster(path, page) {
    const { stdout } = await execute(
        resolveExternalPdfOracle('pdftoppm'),
        ['-f', String(page), '-l', String(page), '-singlefile', '-scale-to', '1200', '-gray', path],
        { encoding: 'buffer', maxBuffer: 2_000_000 },
    );
    const match = /^P5\s+(\d+)\s+(\d+)\s+255\s/.exec(stdout.toString('ascii', 0, 64));
    if (!match || stdout.length !== match[0].length + Number(match[1]) * Number(match[2])) {
        throw new Error('Invalid raster');
    }
    return { pixels: stdout.subarray(match[0].length), width: Number(match[1]) };
}

export function ink({ pixels, width }, half) {
    let dark = 0;
    let edge = 0;
    const columns = new Uint8Array(width);
    for (let i = 0; i < pixels.length; i++) {
        if (pixels[i] >= 150) {
            continue;
        }
        const x = i % width;
        if ((half === 'left' && x >= width / 2) || (half === 'right' && x < width / 2)) {
            continue;
        }
        columns[x] = 1;
        dark++;
        if (x === 0 || x === width - 1 || i < width || i >= pixels.length - width) {
            edge++;
        }
    }
    const runs = columns.reduce((n, value, x) => n + Number(value && !columns[x - 1]), 0);
    return { dark, edge, runs };
}

// Same coordinate planes as the artifact audit: source -> intrinsic raster -> matched PDF.
function checkMarkers(sheet, row, { pixels, width }) {
    const g = row.renderGeometry;
    if (!sheet.markers?.length || !g.forwardTransform || g.dewarped) {
        return;
    }
    const [w, h] = sheet.dimensions;
    const [a, b] = g.forwardTransform.matrix;
    const sx = g.outputWidthPx / (g.intrinsicRasterWidthPx ?? g.outputWidthPx);
    const sy = g.outputHeightPx / (g.intrinsicRasterHeightPx ?? g.outputHeightPx);
    const height = pixels.length / width;
    for (const [x, y, radius] of sheet.markers) {
        const u = ((x + 0.5) * g.inputWidthPx) / w;
        const v = ((y + 0.5) * g.inputHeightPx) / h;
        const px = ((g.placementOffsetXPx + sx * (a[0] * u + a[1] * v + a[2])) * width) / g.canvasWidthPx;
        const py = ((g.placementOffsetYPx + sy * (b[0] * u + b[1] * v + b[2])) * height) / g.canvasHeightPx;
        const r = Math.ceil((((radius * g.inputWidthPx) / w) * sx * width) / g.canvasWidthPx) + 1;
        let found = false;
        for (let j = Math.max(0, Math.floor(py - r)); j <= Math.min(height - 1, py + r); j++) {
            for (let i = Math.max(0, Math.floor(px - r)); i <= Math.min(width - 1, px + r); i++) {
                found ||= pixels[j * width + i] < 150;
            }
        }
        if (!found) {
            row.erased = true;
            row.clipped ||= px < 0 || px >= width || py < 0 || py >= height;
        }
    }
}

// Stronger horizontal line alignment after a rotation suggests residual tilt.
// Sample the central band so a scanner frame cannot dominate the projection.
function tilted({ pixels, width }) {
    const height = pixels.length / width;
    const scores = [0, -4, -2, 2, 4].map((degrees) => {
        const rows = new Uint32Array(height);
        const slope = Math.tan((degrees * Math.PI) / 180);
        for (let x = Math.floor(width / 8); x < width * 0.875; x += 3) {
            const shift = Math.round((x - width / 2) * slope);
            for (let y = Math.floor(height / 8); y < height * 0.875; y++) {
                if (pixels[y * width + x] < 150 && Math.abs(shift) < height / 8) {
                    rows[y + shift]++;
                }
            }
        }
        return rows.reduce((sum, n) => sum + n * n, 0);
    });
    return scores[0] > 10000 && Math.max(...scores) > 1.35 * scores[0];
}

export function scoreSheet(sheet, rows) {
    const spread = sheet.layout === 'two-page-spread';
    const halves = spread ? ['left', 'right'] : ['full'];
    if (sheet.rtl) {
        halves.reverse();
    }
    const wrongSplit =
        (sheet.layout === 'single-uncut-page' && rows[0]?.half !== 'full') ||
        rows.length !== halves.length ||
        (spread && !halves.every((half) => rows.some((r) => r.half === half)));
    return halves.map((half, index) => {
        const row = spread ? rows.find((r) => r.half === half) : rows[0];
        const leaf = sheet.leaves?.[half === 'right' ? 1 : 0];
        const blank = leaf ? !leaf.groups.length : sheet.id === 'spread-grammar-06' && half === 'right';
        const disappeared = row && !blank && (leaf || row.before.dark > 10) && !row.after.dark;
        const flags = {
            split: wrongSplit,
            leftover: row?.leftover,
            margins: row?.margins,
            letter: row?.letterOutlier,
            readingOrder: row?.reordered || (spread && !wrongSplit && rows[index] !== row),
            size: row?.sizeOutlier || row?.resized,
            mode: row?.toneLost || ((leaf?.kind === 'plate' || sheet.tone) && row?.semanticMode === 'bw'),
            tilt: sheet.tilt != null && row?.angle != null ? Math.abs(sheet.tilt + row.angle) > 0.5 : row?.tilted,
            crop: row?.shifted || row?.clipped || (row?.after.edge > 3 && !row.before.edge),
            blank: blank ? row?.after.dark > 10 : disappeared,
            erased: row?.erased || disappeared || (sheet.id === 'synthetic-page-number-only' && row?.after.runs < 2),
        };
        const faults = causes.filter((cause) => flags[cause]);
        const known = leaf ? row?.inspected : blank;
        const settings = leaf ? ['split'] : undefined;
        if (settings && !wrongSplit) {
            settings.push('mode', 'size', 'crop');
            if (spread) {
                settings.push('readingOrder');
            }
            if (leaf.groups.length) {
                settings.push('margins');
            }
            if (row.letter) {
                settings.push('tilt', 'letter');
            }
        }
        return {
            status: faults.length ? 'fail' : known ? 'pass' : 'unknown',
            faults,
            settings,
            narrowInput: row?.narrowInput,
            greyText: leaf && !blank && leaf.kind !== 'plate' && row?.semanticMode === 'grayscale',
            mode: row?.semanticMode,
        };
    });
}

function counts(items) {
    const result = { total: items.length, pass: 0, fail: 0, unknown: 0 };
    for (const item of items) {
        result[item.status]++;
    }
    return result;
}

export function summarize(books) {
    const leaves = books.flatMap((book) => book.leaves);
    const pages = counts(leaves);
    return {
        pages,
        narrowInputPages: leaves.filter((l) => l.narrowInput).length,
        greyTextPages: leaves.filter((l) => l.greyText).length,
        settings: leaves.some((l) => l.settings)
            ? Object.fromEntries(
                  ['split', 'readingOrder', 'mode', 'margins', 'size', 'tilt', 'letter', 'crop'].map((key) => {
                      const checked = leaves.filter((l) => l.settings?.includes(key));
                      return [key, { wrong: checked.filter((l) => l.faults.includes(key)).length, checked: checked.length }];
                  }),
              )
            : undefined,
        sheets: books.reduce((total, book) => total + (book.sheets?.length ?? 0), 0),
        books: counts(
            books.map(({ leaves, error }) => ({
                status: leaves.some((l) => l.status === 'fail')
                    ? 'fail'
                    : error || leaves.some((l) => l.status === 'unknown')
                      ? 'unknown'
                      : 'pass',
            })),
        ),
        errors: books.filter((b) => b.error).length,
        causes: Object.fromEntries(causes.map((cause) => [cause, leaves.filter((l) => l.faults.includes(cause)).length])),
    };
}

export function checkLetters(rows) {
    const letters = rows
        .map((r) => r.letter)
        .filter(Boolean)
        .sort((a, b) => a - b);
    const typical = letters[Math.floor(letters.length / 2)];
    for (const row of rows) {
        row.letterOutlier = !!row.letter && Math.abs(row.letter / typical - 1) > 0.03 + Number.EPSILON;
    }
}

async function assess(book, root, settings, inspect) {
    const started = performance.now();
    const detection = await detectFile(book.path, settings, root, true);
    if (book.seed) {
        book.detectMs = Math.round(performance.now() - started);
        book.order = (await readVerdict(detection.path, 1)).bookReadingOrder ?? 'abstain';
    }
    if (!book.sheets) {
        book.sheets = Array.from({ length: detection.count }, () => ({}));
        for (let page = 1; page <= detection.count; page++) {
            const record = await readVerdict(detection.path, page);
            book.sheets[page - 1] = {
                layout: record.classification,
                tone:
                    ['mixed', 'grayscale', 'color'].includes(record.recommendedOutputMode) && record.recommendedOutputModeConfidence >= 0.9,
            };
        }
    }
    if (book.sheets.length !== detection.count) {
        throw new Error('Source count mismatch');
    }
    const { output, report } = await runEngine(
        {
            kind: 'scan-convert',
            options: { settings, detection: true, diagnostics: true },
        },
        [book.path, detection.path],
        {
            outputPath: join(root, 'clean.pdf'),
            onProgress(completed) {
                if (completed > 0) {
                    book.firstSeconds ??= Math.round(performance.now() - started) / 1000;
                }
            },
        },
    );
    book.conversionMs = Math.round(performance.now() - started);
    const rows = requireFinalPerPageRows(report).sort((a, b) => a.outputPageNumber - b.outputPageNumber);
    const byPage = Object.groupBy(rows, (r) => r.sourcePageNumber);
    const { stdout } = await execute(resolveExternalPdfOracle('pdfinfo'), ['-f', '1', '-l', String(rows.length), '-box', output], {
        maxBuffer: 32 * 1024 * 1024,
    });
    const boxes = parseMediaBoxes(stdout);
    if (boxes.length !== rows.length || Number(/^Pages:\s+(\d+)/m.exec(stdout)?.[1]) !== rows.length) {
        throw new Error('PDF count mismatch');
    }
    const median = [0, 1].map((axis) => boxes.map((box) => box[axis]).sort((a, b) => a - b)[Math.floor(boxes.length / 2)]);
    for (const [i, row] of rows.entries()) {
        if (!book.sheets[row.sourcePageNumber - 1] || row.outputPageNumber !== i + 1) {
            throw new Error('Unexpected output');
        }
        row.reordered = rows[i - 1]?.sourcePageNumber > row.sourcePageNumber || rows[i + 1]?.sourcePageNumber < row.sourcePageNumber;
        row.angle = forwardTransformAngleDegrees(row.renderGeometry.forwardTransform);
        row.sizeOutlier = boxes.length >= 3 && boxes[i].some((side, axis) => Math.abs(side / median[axis] - 1) > 0.1);
    }
    for (const [i, sheet] of book.sheets.entries()) {
        const source = sheet.leaves ? null : await raster(book.path, i + 1);
        const outputs = byPage[i + 1] ?? [];
        for (const row of outputs) {
            row.before = source ? ink(source, row.half) : { dark: 0, edge: 0 };
            const rendered = await raster(output, row.outputPageNumber);
            row.after = ink(rendered);
            if (sheet.leaves) {
                if (row.half === 'full' && sheet.leaves.length === 2) {
                    continue;
                }
                const leaf = sheet.leaves[row.half === 'right' ? 1 : 0];
                if (leaf) {
                    inspect(sheet, leaf, row, rendered, boxes[row.outputPageNumber - 1]);
                }
                continue;
            }
            row.tilted = tilted(rendered);
            checkMarkers(sheet, row, rendered);
        }
    }
    checkLetters(rows);
    for (const [i, sheet] of book.sheets.entries()) {
        book.leaves.push(...scoreSheet(sheet, byPage[i + 1] ?? []));
    }
}

async function reportQuality(args, orderOnly = false) {
    const { DEFAULT_SCAN_CLEANUP_PREFERENCES } = await importTs('../../packages/contracts/scan-cleanup/scanCleanupSettings.ts');
    const settings = {
        ...DEFAULT_SCAN_CLEANUP_PREFERENCES,
        readingOrder: 'auto',
        layoutMode: 'auto',
        outputMode: 'auto',
        pageOverrides: {},
    };
    const [folder] = args;
    if (args.length > 1 || folder === '' || (orderOnly && folder)) {
        throw new Error('Expected one PDF directory');
    }
    const root = await mkdtemp(join(tmpdir(), 'scan-quality-'));
    try {
        const { generatedBooks, inspect, labelSynthetic } = await import('./scan-cleanup-books.mjs');
        const books = folder
            ? (await readdir(folder, { withFileTypes: true }))
                  .filter((file) => file.isFile() && /\.pdf$/i.test(file.name))
                  .map((file) => ({ path: resolve(folder, file.name) }))
            : [
                  ...(await generatedBooks(root, 3958, orderOnly)),
                  ...(await generatedBooks(root, 7927, orderOnly)),
                  ...(orderOnly ? [] : await publicBooks(root, labelSynthetic)),
              ];
        if (!books.length) {
            throw new Error('No books');
        }
        for (const book of books) {
            book.leaves = [];
            const dir = await mkdtemp(join(root, 'book-'));
            try {
                await assess(book, dir, settings, inspect);
            } catch (error) {
                if (!folder) {
                    throw error;
                }
                book.error = true;
                const total = book.sheets?.reduce((n, s) => n + (s.layout === 'two-page-spread' ? 2 : 1), 0) ?? 0;
                while (book.leaves.length < total) {
                    book.leaves.push({ status: 'unknown', faults: [] });
                }
            } finally {
                await rm(dir, { recursive: true, force: true });
            }
        }
        if (orderOnly) {
            const rows = books.map(({ name, seed, order, detectMs, leaves, sheets }) => {
                const expected = sheets[0].rtl ? 'rtl' : 'ltr';
                const status = order === 'abstain' ? 'abstained' : order === expected ? 'right' : 'wrong';
                const outputErrors = leaves.filter((l) => l.faults.includes('readingOrder')).length;
                const splitErrors = leaves.filter((l) => l.faults.includes('split')).length;
                return { name, seed, order, expected, status, detectMs, outputErrors, splitErrors };
            });
            console.log(JSON.stringify(rows));
            if (
                rows.some(
                    (r) => r.status === 'wrong' || r.splitErrors || (r.outputErrors && (r.status !== 'abstained' || r.expected === 'ltr')),
                )
            ) {
                process.exitCode = 1;
            }
            return;
        }
        const result = summarize(folder ? books : books.filter((b) => b.seed === 3958));
        if (!folder) {
            result.heldOut = summarize(books.filter((b) => b.seed === 7927));
            result.baseline = summarize(books.filter((b) => !b.seed));
            result.unknownFixtures = books.flatMap((b) => {
                let i = 0;
                return b.sheets
                    .filter((sheet) => {
                        const start = i;
                        i += sheet.layout === 'two-page-spread' ? 2 : 1;
                        return b.leaves.slice(start, i).some((l) => l.status === 'unknown');
                    })
                    .map((s) => s.id);
            });
            result.details = books.map(({ name, seed, leaves, conversionMs, firstSeconds, order, detectMs }) => ({
                name,
                seed,
                leaves: leaves.map(({ status, faults, mode, narrowInput }) => ({ status, faults, mode, narrowInput })),
                firstSeconds,
                order,
                detectMs,
                seconds: conversionMs / 1000,
            }));
        }
        console.log(JSON.stringify(result));
        if (result.errors || result.pages.fail || result.heldOut?.pages.fail || result.baseline?.pages.fail) {
            process.exitCode = 1;
        }
    } finally {
        await rm(root, { recursive: true, force: true });
    }
}

async function main() {
    if (process.argv[2] === '--quality' || process.argv[2] === '--quality-order') {
        return reportQuality(process.argv.slice(3), process.argv[2] === '--quality-order');
    }
    const args = parseArgs(process.argv.slice(2));
    resolveExternalPdfOracle('pdftoppm');
    resolveExternalPdfOracle('pdfimages');
    resolveExternalPdfOracle('pdfinfo');
    const config = JSON.parse(await readFile(args.config, 'utf8'));
    const expected = JSON.parse(await readFile(args.expected, 'utf8'));
    if (!Array.isArray(config.fixtures) || config.fixtures.length === 0) {
        throw new Error('Corpus config must contain a non-empty fixtures array');
    }
    const fixtureRuns = config.fixtures.map((rawFixture) => {
        const fixture = materializeFixtureConfig(rawFixture);
        if (typeof fixture.id !== 'string' || typeof fixture.pdfPath !== 'string' || !isAbsolute(fixture.pdfPath)) {
            throw new Error(`Invalid corpus fixture config: ${JSON.stringify(fixture)}`);
        }
        const pages = resolveFixturePages(fixture);
        const expectations = resolveFixtureExpectations(fixture, expected.fixtures?.[fixture.id]);
        if (Object.keys(expectations).length === 0 && !args.allowMissingExpectations) {
            throw new Error(
                [
                    `Missing required expectations for fixture "${fixture.id}".`,
                    'The corpus verifier cannot report a quality pass from parity and structural checks alone.',
                    'Add explicit fixture expectations or use the lower-level diagnostic scripts for an exploratory run.',
                ].join(' '),
            );
        }
        return {
            expectations,
            fixture: {
                ...fixture,
                pages,
            },
        };
    });
    const workRoot =
        args.workDir ?? join(projectRoot, '.devkit', `scan-cleanup-corpus-${new Date().toISOString().replaceAll(/[:.]/gu, '-')}`);
    await mkdir(workRoot, { recursive: true });
    const admittedRuns = [];
    for (const fixtureRun of fixtureRuns) {
        const admission = await writeFixtureAdmissionReport(fixtureRun.fixture, await inspectFixtureSource(fixtureRun.fixture), workRoot);
        if (admission.admissionStatus === 'rejected') {
            throw new Error(admission.error);
        }
        admittedRuns.push({
            ...fixtureRun,
            admission,
        });
    }
    const reports = [];
    const skipped = [];
    for (const { admission, expectations, fixture } of admittedRuns) {
        if (admission.admissionStatus === 'skipped') {
            console.log(`\n[SKIP] ${fixture.id}: optional fixture is absent (${fixture.pdfPath})`);
            const skippedReport = {
                actualSha256: admission.actualSha256,
                admissionStatus: admission.admissionStatus,
                assertions: [],
                expectedSha256: admission.expectedSha256,
                fixtureId: fixture.id,
                fixturePath: fixture.pdfPath,
                sourceAdmission: {
                    actualSha256: admission.actualSha256,
                    expectedSha256: admission.expectedSha256,
                    reason: admission.reason,
                    status: admission.admissionStatus,
                },
            };
            await writeFile(join(workRoot, fixture.id, 'fixture-report.json'), `${JSON.stringify(skippedReport, null, 2)}\n`);
            skipped.push(skippedReport);
            continue;
        }
        reports.push(await verifyFixture(fixture, expectations, workRoot, admission));
    }
    const assertionCount = reports.flatMap((report) => report.assertions).length;
    const failed = reports.flatMap((report) => report.assertions).filter((assertion) => !assertion.passed);
    const corpusSummary = {
        assertionCount,
        failedAssertions: failed,
        fixtureCount: reports.length,
        fixtures: reports.map((report) => ({
            actualModeDistribution: report.actualModeDistribution,
            assertionCount: report.assertions.length,
            failedAssertionCount: report.assertions.filter((assertion) => !assertion.passed).length,
            fixtureId: report.fixtureId,
            fixturePath: report.fixturePath,
            actualSha256: report.actualSha256,
            admissionStatus: report.admissionStatus,
            expectedSha256: report.expectedSha256,
            outputBytes: report.outputBytes,
            outputPdfPath: report.outputPdfPath,
            pageCount: report.pageCount,
            pageEvidencePath: report.pageEvidencePath,
            artifactAuditSummaryPath: report.artifactAuditSummaryPath,
            timing: report.timing,
        })),
        generatedAt: new Date().toISOString(),
        fixtureAdmissions: admittedRuns.map(({ admission, fixture }) => ({
            actualSha256: admission.actualSha256,
            admissionReportPath: admission.admissionReportPath,
            admissionStatus: admission.admissionStatus,
            expectedSha256: admission.expectedSha256,
            fixtureId: fixture.id,
            fixturePath: fixture.pdfPath,
            reason: admission.reason,
        })),
        skippedFixtures: skipped.map((report) => ({
            actualSha256: report.actualSha256,
            admissionStatus: report.admissionStatus,
            expectedSha256: report.expectedSha256,
            fixtureId: report.fixtureId,
            fixturePath: report.fixturePath,
        })),
        workRoot,
    };
    await writeFile(join(workRoot, 'corpus-summary.json'), `${JSON.stringify(corpusSummary, null, 2)}\n`);
    console.log(
        `\nCorpus summary: ${String(reports.length)} fixture(s),` +
            ` ${String(assertionCount)} assertions, ${String(failed.length)} failure(s)`,
    );
    console.log(`Artifacts: ${workRoot}`);
    if (failed.length > 0) {
        process.exitCode = 1;
    }
    if (!args.keepArtifacts && !args.workDir && failed.length === 0) {
        await rm(workRoot, {
            force: true,
            recursive: true,
        });
        console.log('Artifacts removed after passing run (use --keep-artifacts to retain them).');
    }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await main().catch((error) => {
        if (process.argv[2] === '--quality' && process.argv.length > 3) {
            console.error('{"errors":1}');
        } else {
            console.error(`\n[FATAL] ${getCliErrorMessage(error)}`);
        }
        process.exitCode = 1;
    });
}
