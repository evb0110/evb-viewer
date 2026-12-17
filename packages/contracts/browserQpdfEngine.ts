import * as v from 'valibot';
import { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';

/** Bump with the pinned engine artifact so existing browser caches cannot mix runtimes. */
export const BROWSER_QPDF_ENGINE_REVISION = '12.3.2-r1';
/** Pinned SHA-256 digest of `evb-qpdf.wasm`, shared by desktop checkpoints and web packaging. */
export const BROWSER_QPDF_ENGINE_WASM_SHA256 = 'dded30522af651ab3c7cf62be7b49e242a5576c3d38f08bbe89b00eb45204286';
/**
 * The contiguous-buffer ceiling: bytes handed to the engine, and a rewrite returned as bytes, never exceed it.
 * A Blob is read by range, so a Blob a command only reads, or rewrites into a store file, has no such ceiling.
 */
export const BROWSER_QPDF_MAX_INPUT_BYTES = BROWSER_PAGE_OPS_MAX_REQUEST_BYTES;
/** The bound desktop puts on a native tool's captured stderr. */
export const BROWSER_QPDF_MAX_DIAGNOSTIC_CHARACTERS = 262_144;

/** The qpdf commands that only read their input and write no file. */
const BROWSER_QPDF_READ_ONLY_COMMANDS = ['check', 'page-count'] as const;
/** The rewrites whose command line the request names completely. */
const BROWSER_QPDF_FIXED_REWRITE_COMMANDS = ['rewrite', 'lossless-rewrite', 'conformance-repair'] as const;
/** Optimize PDF's structure pass; its request carries `optimize`, two flags, never argv. */
export const BROWSER_QPDF_OPTIMIZE_COMMAND = 'optimize-rewrite';
/**
 * Scan Cleanup's compact assembly (desktop `assembleWithCompactSourcePages`): interleaves page runs of the
 * preserved split (primary) and the rasterized PDF (secondary) with `--coalesce-contents --pages`.
 */
export const BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND = 'compact-interleave';
/**
 * The qpdf commands the browser may run, by name: the worker builds each
 * command line from `@pdf-core/qpdfCommands`, so no argv crosses the boundary.
 */
export const BROWSER_QPDF_COMMANDS = [
    ...BROWSER_QPDF_READ_ONLY_COMMANDS,
    ...BROWSER_QPDF_FIXED_REWRITE_COMMANDS,
    BROWSER_QPDF_OPTIMIZE_COMMAND,
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
] as const;
export type TBrowserQpdfCommand = (typeof BROWSER_QPDF_COMMANDS)[number];
export type TBrowserQpdfReadOnlyCommand = (typeof BROWSER_QPDF_READ_ONLY_COMMANDS)[number];
export type TBrowserQpdfFixedRewriteCommand = (typeof BROWSER_QPDF_FIXED_REWRITE_COMMANDS)[number];

export function isBrowserQpdfReadOnlyCommand(command: TBrowserQpdfCommand): command is TBrowserQpdfReadOnlyCommand {
    return (BROWSER_QPDF_READ_ONLY_COMMANDS as readonly string[]).includes(command);
}

/**
 * Desktop's append-admission verdicts (`@contracts/pdfAppendAdmission`), at the
 * index `evb_pdf_page_ops_append_admission` returns for each
 * (`native/pdf-page-ops/src/wasm_append_admission.rs`).
 */
export const BROWSER_APPEND_ADMISSION_VERDICTS = ['appendable', 'repairable', 'limited', 'unverified'] as const;

/** Why a request failed, in its error envelope. */
export const BROWSER_QPDF_ENGINE_ERROR_CODES = {
    /** The engine could not be downloaded or started; nothing judged the PDF. */
    unavailable: 'qpdf-engine-unavailable',
    /** qpdf refused the rewrite, or its output still could not take an edit. */
    rewriteFailed: 'qpdf-rewrite-failed',
    /**
     * A stream or the engine's memory exceeded wasm32 limits (desktop's `too-large`); the output was discarded,
     * since qpdf can skip such a stream and still exit with warnings.
     */
    tooLarge: 'too-large',
    /** The store file the output was written to ran out of space; it was left empty. */
    storageFull: 'qpdf-storage-full',
    /** A mounted input Blob became unreadable (e.g. an invalidated OPFS File snapshot); nothing judged the PDF. */
    inputUnreadable: 'qpdf-input-unreadable',
    failed: 'qpdf-engine-failed',
} as const;

/**
 * Desktop's wasm32 limit diagnostics (`@node-runtime/qpdfWasmRunner`): qpdf prints the first when a stream is
 * larger than wasm32 can hold, and the runtime throws or prints the second when its memory cannot grow.
 */
export const BROWSER_QPDF_STREAM_LIMIT_PATTERN =
    /error decoding stream data for object \d+ \d+:\s*(?:std::)?(?:basic_string|bad_alloc|length_error|vector)\b/iu;
export const BROWSER_QPDF_MEMORY_LIMIT_PATTERN =
    /\b(?:cannot enlarge memory|out of memory|abort\(oom\)|std::bad_alloc|bad_alloc|std::length_error|length_error|memory growth|unable to grow)\b/iu;

const requestIdSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positivePageSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
/**
 * A PDF in hand, which the engine's file system takes over, or a Blob such as a store revision's file, which the
 * engine reads by range from a read-only mount and never copies whole. Bytes are one contiguous buffer, so they
 * keep its ceiling; a Blob's ceiling depends on where the command writes (see `fitsContiguousOutput`).
 */
const inputSchema = v.union([
    v.pipe(
        v.custom<Uint8Array>((value) => value instanceof Uint8Array),
        v.check((input) => input.byteLength > 0 && input.byteLength <= BROWSER_QPDF_MAX_INPUT_BYTES),
    ),
    v.pipe(
        v.instance(Blob),
        v.check((input) => input.size > 0),
    ),
]);
/**
 * The store path (`@app/platform/browser/opfsFileHandle`) of a file the request owns exclusively: the engine
 * writes the rewrite there by range instead of returning bytes, and leaves it empty when the rewrite fails.
 */
const outputFileSchema = v.optional(v.pipe(v.string(), v.minLength(1)));
const diagnosticSchema = v.pipe(v.string(), v.maxLength(BROWSER_QPDF_MAX_DIAGNOSTIC_CHARACTERS));

/**
 * `getQpdfOptimizeRewriteArgs`'s two choices. Compressing streams adds
 * `--stream-data=compress --recompress-flate --compression-level=9`; these
 * booleans are the only way a request reaches those flags.
 */
export const BROWSER_QPDF_OPTIMIZE_OPTIONS_SCHEMA = v.strictObject({
    compressStreams: v.boolean(),
    linearize: v.boolean(),
});

/** One run of consecutive pages from one input, 1-based and inclusive. */
export const BROWSER_QPDF_INTERLEAVE_RUN_SCHEMA = v.pipe(
    v.strictObject({
        source: v.picklist(['primary', 'secondary']),
        firstPage: positivePageSchema,
        lastPage: positivePageSchema,
    }),
    v.check((run) => run.firstPage <= run.lastPage),
);
export type IBrowserQpdfInterleaveRun = v.InferOutput<typeof BROWSER_QPDF_INTERLEAVE_RUN_SCHEMA>;

const payloadSchema = v.variant('command', [
    v.object({
        command: v.picklist(BROWSER_QPDF_READ_ONLY_COMMANDS),
        input: inputSchema,
    }),
    v.object({
        command: v.picklist(BROWSER_QPDF_FIXED_REWRITE_COMMANDS),
        input: inputSchema,
        outputFile: outputFileSchema,
    }),
    v.object({
        command: v.literal(BROWSER_QPDF_OPTIMIZE_COMMAND),
        input: inputSchema,
        optimize: BROWSER_QPDF_OPTIMIZE_OPTIONS_SCHEMA,
        outputFile: outputFileSchema,
    }),
    v.object({
        command: v.literal(BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND),
        /** The preserved split: it carries the output's catalog and provenance stamp, and each note once. */
        primaryInput: inputSchema,
        /** The rasterized PDF. */
        secondaryInput: inputSchema,
        runs: v.pipe(v.array(BROWSER_QPDF_INTERLEAVE_RUN_SCHEMA), v.minLength(1)),
        outputFile: outputFileSchema,
    }),
]);

type TBrowserQpdfRunPayload = v.InferOutput<typeof payloadSchema>;

export function getBrowserQpdfPayloadInputs(payload: TBrowserQpdfRunPayload): (Uint8Array | Blob)[] {
    return payload.command === BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND ? [payload.primaryInput, payload.secondaryInput] : [payload.input];
}

/**
 * A rewrite returned as bytes is bounded by the contiguous ceiling as it is written, so its Blob inputs keep that
 * ceiling too; commands that only read, and rewrites into a store file, read Blobs of any size, as desktop does.
 */
function fitsContiguousOutput(payload: TBrowserQpdfRunPayload) {
    if (isBrowserQpdfReadOnlyCommand(payload.command) || ('outputFile' in payload && payload.outputFile !== undefined)) {
        return true;
    }
    return getBrowserQpdfPayloadInputs(payload).every((input) => !(input instanceof Blob) || input.size <= BROWSER_QPDF_MAX_INPUT_BYTES);
}

const requestSchema = v.object({
    id: requestIdSchema,
    type: v.literal('run'),
    payload: v.pipe(payloadSchema, v.check(fitsContiguousOutput)),
});

/**
 * `compact-interleave`'s command line, as desktop builds it (`assembleWithCompactSourcePages`): the primary input
 * first, `.` naming its pages and the secondary's path naming the other's, each run as `N` or `N-M`.
 */
export function getBrowserQpdfCompactInterleaveArgs(
    primaryPath: string,
    secondaryPath: string,
    outputPath: string,
    runs: readonly IBrowserQpdfInterleaveRun[],
) {
    return [
        primaryPath,
        '--coalesce-contents',
        '--pages',
        ...runs.flatMap((run) => [
            run.source === 'primary' ? '.' : secondaryPath,
            run.firstPage === run.lastPage ? String(run.firstPage) : `${String(run.firstPage)}-${String(run.lastPage)}`,
        ]),
        '--',
        outputPath,
    ];
}

export const BROWSER_QPDF_RUN_RESULT_SCHEMA = v.object({
    exitCode: v.pipe(v.number(), v.safeInteger()),
    stdout: diagnosticSchema,
    stderr: diagnosticSchema,
    /** The written file of a rewrite that exited 0 or 3; null otherwise. */
    output: v.nullable(v.custom<Uint8Array>((value) => value instanceof Uint8Array)),
});

/** A rewrite into a store file: the receipt names the written length, and the file holds the bytes. */
export const BROWSER_QPDF_FILE_RUN_RESULT_SCHEMA = v.object({
    exitCode: v.pipe(v.number(), v.safeInteger()),
    stdout: diagnosticSchema,
    stderr: diagnosticSchema,
    /** The output file's length when the rewrite exited 0 or 3; null when it was left empty. */
    outputLength: v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(0))),
});

export const BROWSER_QPDF_NORMALIZE_RESULT_SCHEMA = v.object({
    verdict: v.picklist(BROWSER_APPEND_ADMISSION_VERDICTS),
    /** The repaired base when the verdict was repairable; null when the input stands. */
    output: v.nullable(v.instance(Blob)),
    stderr: diagnosticSchema,
});

export type TBrowserQpdfEngineRequest = v.InferOutput<typeof requestSchema>;
export type IBrowserQpdfRunResult = v.InferOutput<typeof BROWSER_QPDF_RUN_RESULT_SCHEMA>;
export type IBrowserQpdfFileRunResult = v.InferOutput<typeof BROWSER_QPDF_FILE_RUN_RESULT_SCHEMA>;
export type IBrowserQpdfNormalizeResult = v.InferOutput<typeof BROWSER_QPDF_NORMALIZE_RESULT_SCHEMA>;

export function parseBrowserQpdfEngineRequest(value: unknown) {
    const parsed = v.safeParse(requestSchema, value, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}
