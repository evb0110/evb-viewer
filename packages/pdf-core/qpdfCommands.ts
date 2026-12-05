import {compact} from 'es-toolkit';
import type {IPdfValidationResult} from '@contracts/pdfConformance';

/**
 * The qpdf command lines EVB Viewer runs and how it reads their results. Both
 * desktop and browser run the same qpdf compiled to WebAssembly
 * (`scripts/build-qpdf-wasm.sh`), so both shells take one decision.
 */

/** qpdf finished without warnings. */
export const QPDF_EXIT_CODE_OK = 0;
/** qpdf finished with warnings, for example after rebuilding a damaged cross-reference table. */
export const QPDF_EXIT_CODE_WARNINGS = 3;
/** Exits the commands below accept; 2 (errors) and anything else refuse. */
export const QPDF_SUCCESS_EXIT_CODES: readonly number[] = [QPDF_EXIT_CODE_OK, QPDF_EXIT_CODE_WARNINGS];

export function isQpdfSuccessExitCode(exitCode: number) {
    return QPDF_SUCCESS_EXIT_CODES.includes(exitCode);
}

/** Rewrites a PDF; qpdf rebuilds a damaged cross-reference table while preserving stream data. */
export function getQpdfRewriteArgs(inputPath: string, outputPath: string) {
    return ['--stream-data=preserve', inputPath, outputPath];
}

/** Rebuilds a damaged cross-reference table for conformance inspection without dropping unreferenced objects or re-encoding streams. */
export function getQpdfConformanceRepairArgs(inputPath: string, outputPath: string) {
    return ['--warning-exit-0', '--preserve-unreferenced', '--stream-data=preserve', inputPath, outputPath];
}

/** The full structural check behind PDF validation. */
export function getQpdfCheckArgs(inputPath: string) {
    return ['--check', inputPath];
}

/** Reads the page tree: the page count, and a quick structural check. */
export function getQpdfPageCountArgs(inputPath: string) {
    return ['--show-npages', inputPath];
}

/** Save As optimization: linearized, object streams generated, stream data untouched. */
export function getQpdfLosslessRewriteArgs(inputPath: string, outputPath: string) {
    return ['--linearize', '--stream-data=preserve', '--object-streams=generate', inputPath, outputPath];
}

/**
 * Optimize PDF's closing structure pass. Compressing streams recompresses
 * every Flate stream at level 9 and compresses uncompressed ones; qpdf leaves
 * DCT, CCITT, JBIG2 and JPX image data byte for byte, so the pass is lossless.
 * Object streams pack the remaining objects; linearizing is opt-in because it
 * adds bytes.
 */
export function getQpdfOptimizeRewriteArgs(
    inputPath: string,
    outputPath: string,
    {compressStreams = true, linearize = false}: {compressStreams?: boolean; linearize?: boolean} = {},
) {
    const streamArgs = compressStreams
        ? ['--stream-data=compress', '--recompress-flate', '--compression-level=9']
        : ['--stream-data=preserve'];
    return [...streamArgs, '--object-streams=generate', ...(linearize ? ['--linearize'] : []), inputPath, outputPath];
}

export interface IQpdfInput {
    inputPath: string;
}

export interface IQpdfRewritePaths extends IQpdfInput {
    outputPath: string;
}

export type TQpdfInspect =
    | {kind: 'version'}
    | (IQpdfInput & {kind: 'pages'})
    | (IQpdfInput & {kind: 'json'; key?: 'outlines' | 'qpdf'})
    | (IQpdfInput & {kind: 'object'; objectNumber: string; generation?: string; stream?: 'raw' | 'filtered'});

/** A `--pages` source: `.` (the primary input) or another file, with an optional range (all pages when omitted). */
export type TQpdfPageSelection = {source: 'primary'; range: string} | (IQpdfInput & {source: 'file'; range?: string});

export interface IQpdfRotation {
    degrees: 0 | 90 | 180 | 270;
    range: string;
}

/**
 * The named qpdf commands EVB Viewer runs. Callers name a command and its host
 * paths; each shell maps those paths onto its own sandbox and derives argv
 * through `buildQpdfCommandArgs`, so a host path never reaches qpdf as a flag,
 * page range or null device.
 */
export type TQpdfCommand =
    | (IQpdfInput & {command: 'check' | 'page-count' | 'discard'})
    | {command: 'inspect'; inspect: TQpdfInspect}
    | (IQpdfRewritePaths & {command: 'rewrite' | 'lossless-rewrite' | 'conformance-repair'})
    | (IQpdfRewritePaths & {command: 'optimize-rewrite'; optimize: {compressStreams: boolean; linearize: boolean}})
    | (IQpdfRewritePaths & {command: 'page-subset'; range: string})
    | {
          command: 'assemble-pages';
          primaryInputPath?: string;
          pages: readonly TQpdfPageSelection[];
          coalesceContents?: true;
          outputPath: string;
      }
    | (IQpdfRewritePaths & {command: 'rotate'; rotations: readonly IQpdfRotation[]})
    | (IQpdfRewritePaths & {command: 'qdf'})
    | (IQpdfRewritePaths & {command: 'default-rewrite'; warningExitZero?: true})
    | (IQpdfRewritePaths & {
          command: 'fixture-encrypt';
          userPassword: string;
          ownerPassword: string;
          revision: 2 | 3 | 4 | 5 | 6;
          preserveStreamData?: true;
          disableObjectStreams?: true;
      });

/** Maps a command's host paths onto the argv slots of the shell that runs it. */
export interface IQpdfCommandPaths {
    input: (inputPath: string) => string;
    output: string;
}

/** A qpdf `--pages` / `--rotate` page range such as `1-3,z`, `r2-z` or `1-z:odd`. */
export const QPDF_PAGE_RANGE_PATTERN = /^(?:r?\d+|z)(?:-(?:r?\d+|z))?(?:,(?:r?\d+|z)(?:-(?:r?\d+|z))?)*(?::(?:even|odd))?$/u;
const QPDF_OBJECT_NUMBER_PATTERN = /^\d+$/u;
const QPDF_NULL_DEVICE = '/dev/null';

const QPDF_ENCRYPTION_BY_REVISION: Readonly<Record<2 | 3 | 4 | 5 | 6, {weak: boolean; bits: string; flags: readonly string[]}>> = {
    2: {weak: true, bits: '40', flags: []},
    3: {weak: true, bits: '128', flags: ['--use-aes=n']},
    4: {weak: false, bits: '128', flags: ['--use-aes=y']},
    5: {weak: true, bits: '256', flags: ['--force-R5']},
    6: {weak: false, bits: '256', flags: []},
};

function checkedPageRange(range: string) {
    if (!QPDF_PAGE_RANGE_PATTERN.test(range)) {
        throw new RangeError(`Invalid qpdf page range: ${JSON.stringify(range)}`);
    }
    return range;
}

function checkedObjectNumber(value: string) {
    if (!QPDF_OBJECT_NUMBER_PATTERN.test(value)) {
        throw new RangeError(`Invalid qpdf object reference: ${JSON.stringify(value)}`);
    }
    return value;
}

function getQpdfInspectArgs(inspect: TQpdfInspect, paths: IQpdfCommandPaths) {
    switch (inspect.kind) {
        case 'version':
            return ['--version'];
        case 'pages':
            return ['--show-pages', paths.input(inspect.inputPath)];
        case 'json':
            return ['--json', ...(inspect.key === undefined ? [] : [`--json-key=${inspect.key}`]), paths.input(inspect.inputPath)];
        case 'object': {
            const reference = [inspect.objectNumber, ...(inspect.generation === undefined ? [] : [inspect.generation])]
                .map(checkedObjectNumber)
                .join(',');
            const streamFlags = inspect.stream === undefined ? [] : [`--${inspect.stream}-stream-data`];
            return [`--show-object=${reference}`, ...streamFlags, paths.input(inspect.inputPath)];
        }
    }
}

function getQpdfAssemblePagesArgs(command: Extract<TQpdfCommand, {command: 'assemble-pages'}>, paths: IQpdfCommandPaths) {
    if (command.pages.length === 0) {
        throw new RangeError('qpdf page assembly needs at least one page selection');
    }
    // Register the primary input before the page sources so it takes the first slot.
    const primary = command.primaryInputPath === undefined ? '--empty' : paths.input(command.primaryInputPath);
    const selections = command.pages.flatMap((selection) => {
        if (selection.source === 'primary') {
            if (command.primaryInputPath === undefined) {
                throw new RangeError('qpdf page assembly selects primary pages without a primary input');
            }
            return ['.', checkedPageRange(selection.range)];
        }
        const source = paths.input(selection.inputPath);
        return selection.range === undefined ? [source] : [source, checkedPageRange(selection.range)];
    });
    return [primary, ...(command.coalesceContents ? ['--coalesce-contents'] : []), '--pages', ...selections, '--', paths.output];
}

function getQpdfFixtureEncryptArgs(command: Extract<TQpdfCommand, {command: 'fixture-encrypt'}>, paths: IQpdfCommandPaths) {
    const {weak, bits, flags} = QPDF_ENCRYPTION_BY_REVISION[command.revision];
    return [
        ...(command.preserveStreamData ? ['--stream-data=preserve'] : []),
        ...(command.disableObjectStreams ? ['--object-streams=disable'] : []),
        ...(weak ? ['--allow-weak-crypto'] : []),
        '--encrypt',
        command.userPassword,
        command.ownerPassword,
        bits,
        ...flags,
        '--',
        paths.input(command.inputPath),
        paths.output,
    ];
}

/**
 * The qpdf argv for a named command. Host paths only pass through `paths`, in
 * the order qpdf reads them; malformed ranges and object references throw
 * `RangeError` before any argv exists.
 */
export function buildQpdfCommandArgs(command: TQpdfCommand, paths: IQpdfCommandPaths): string[] {
    switch (command.command) {
        case 'check':
            return getQpdfCheckArgs(paths.input(command.inputPath));
        case 'page-count':
            return getQpdfPageCountArgs(paths.input(command.inputPath));
        case 'discard':
            return ['--decode-level=none', '--compress-streams=n', paths.input(command.inputPath), QPDF_NULL_DEVICE];
        case 'inspect':
            return getQpdfInspectArgs(command.inspect, paths);
        case 'rewrite':
            return getQpdfRewriteArgs(paths.input(command.inputPath), paths.output);
        case 'lossless-rewrite':
            return getQpdfLosslessRewriteArgs(paths.input(command.inputPath), paths.output);
        case 'conformance-repair':
            return getQpdfConformanceRepairArgs(paths.input(command.inputPath), paths.output);
        case 'optimize-rewrite':
            return getQpdfOptimizeRewriteArgs(paths.input(command.inputPath), paths.output, command.optimize);
        case 'page-subset': {
            const input = paths.input(command.inputPath);
            return [input, '--pages', input, checkedPageRange(command.range), '--', paths.output];
        }
        case 'assemble-pages':
            return getQpdfAssemblePagesArgs(command, paths);
        case 'rotate':
            return [
                ...command.rotations.map(({degrees, range}) => `--rotate=${degrees}:${checkedPageRange(range)}`),
                paths.input(command.inputPath),
                paths.output,
            ];
        case 'qdf':
            return ['--qdf', '--object-streams=disable', paths.input(command.inputPath), paths.output];
        case 'default-rewrite':
            return [...(command.warningExitZero ? ['--warning-exit-0'] : []), paths.input(command.inputPath), paths.output];
        case 'fixture-encrypt':
            return getQpdfFixtureEncryptArgs(command, paths);
    }
}

/** The diagnostic lines of a qpdf run, without its progress lines. */
export function extractQpdfWarnings(text: string) {
    return compact(text.split(/\r?\n/u).map((line) => line.trim())).filter((line) => !/^checking /iu.test(line));
}

/** The page count `--show-npages` printed (including `0`), or null when it printed anything else. */
export function parseQpdfPageCount(stdout: string) {
    const text = stdout.trim();
    const pageCount = Number(text);
    return /^(?:0|[1-9]\d*)$/u.test(text) && Number.isSafeInteger(pageCount) ? pageCount : null;
}

const QPDF_VALIDATE_BASE_TIMEOUT_MS = 30_000;
export const QPDF_VALIDATE_MAX_TIMEOUT_MS = 10 * 60_000;
const QPDF_VALIDATE_TIMEOUT_SCALE_START_BYTES = 64 * 1024 * 1024;
const QPDF_VALIDATE_TIMEOUT_BYTES_PER_STEP = 16 * 1024 * 1024;
const QPDF_VALIDATE_TIMEOUT_STEP_MS = 1_000;
export const QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS = 10_000;
export const QPDF_LOSSLESS_REWRITE_TIMEOUT_MS = 600_000;

export function resolveQpdfValidationTimeoutMs(fileSize: number | bigint | undefined) {
    const normalizedFileSize =
        typeof fileSize === 'bigint' ? Number(fileSize > BigInt(Number.MAX_SAFE_INTEGER) ? Number.MAX_SAFE_INTEGER : fileSize) : fileSize;
    if (typeof normalizedFileSize !== 'number' || !Number.isFinite(normalizedFileSize)) {
        return QPDF_VALIDATE_BASE_TIMEOUT_MS;
    }
    const extraBytes = Math.max(0, normalizedFileSize - QPDF_VALIDATE_TIMEOUT_SCALE_START_BYTES);
    const extraSteps = Math.ceil(extraBytes / QPDF_VALIDATE_TIMEOUT_BYTES_PER_STEP);
    return Math.min(QPDF_VALIDATE_MAX_TIMEOUT_MS, QPDF_VALIDATE_BASE_TIMEOUT_MS + extraSteps * QPDF_VALIDATE_TIMEOUT_STEP_MS);
}

/**
 * Both shells keep an optimized PDF only when it is a nonempty, valid and
 * strictly smaller copy; otherwise they publish the original unchanged.
 */
export function shouldKeepPdfOptimizationCandidate(originalBytes: number, candidateBytes: number, validation: IPdfValidationResult) {
    return candidateBytes > 0 && candidateBytes < originalBytes && validation.isValid;
}
