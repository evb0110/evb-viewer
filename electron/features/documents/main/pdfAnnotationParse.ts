import { createReadStream } from 'node:fs';
import { lstat, mkdtemp, readdir, rm, stat } from 'node:fs/promises';
import { join } from 'node:path';
import type { IPdfAnnotationParseOptions, IPdfAnnotationParseResult } from '@contracts/pdfAnnotationParseTypes';
import { requireDocumentRef } from '@contracts/documentRef';
import { PDF_ANNOTATION_PARSE_MAX_ENTRIES, PDF_ANNOTATION_PARSE_MAX_LINE_BYTES } from '@contracts/pdfAnnotationParseTypes';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { PDF_ANNOTATION_PARSE_ENTRY_SCHEMA, PDF_ANNOTATION_PARSE_SIDECAR_HEADER_SCHEMA } from '@contracts/pdfAnnotationParseSchemas';
import * as v from 'valibot';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import { resolveExistingReadablePdfPath } from '@electron/features/documents/main/documentFilePathResolution';
import {
    assertWorkingCopyRevisionCurrent,
    getWorkingCopyRevision,
    runWithWorkingCopyReadBacking,
} from '@electron/file-access/documentStore';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runNativePdfRead } from '@electron/features/documents/main/nativePdfMetadata';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';

const PARSE_DIRECTORY_PREFIX = 'pdf-annotation-parse-';
const PARSE_FILE_NAME = 'annotations.jsonl';
const PARSE_NATIVE_TIMEOUT_MS = 30 * 60 * 1_000;
const PARSE_DEFAULT_TTL_MS = 10 * 60 * 1_000;
const PARSE_SWEEP_MAX_ENTRIES = 200;
const PARSE_MODIFIED_AT = 'D:19700101000000Z';
const logger = createLogger('pdf-annotation-parse');

function decodeHeader(value: unknown, pageIndices: readonly number[] | undefined) {
    const header = v.safeParse(PDF_ANNOTATION_PARSE_SIDECAR_HEADER_SCHEMA, value, { abortEarly: true });
    if (!header.success) {
        throw new Error(`PDF annotation parse sidecar has an unsupported header: ${v.summarize(header.issues)}`);
    }
    const read = header.output.pageIndices;
    if (read?.length !== pageIndices?.length || read?.some((index, position) => index !== pageIndices![position])) {
        throw new Error('PDF annotation parse sidecar read other pages than requested');
    }
    return header.output.pageCount;
}

const activeDirectories = new Set<string>();
const chunkSchema = v.strictObject({
    chunkIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    entries: v.array(PDF_ANNOTATION_PARSE_ENTRY_SCHEMA),
});

// Frame by bytes before decoding UTF-8. A line can span many stream reads.
async function* readAnnotationLines(path: string, signal: AbortSignal) {
    const { size } = await stat(path, { bigint: true });
    if (size > BigInt(Number.MAX_SAFE_INTEGER)) {
        throw new Error('PDF annotation parse sidecar exceeds the safe offset range');
    }
    const stream = createReadStream(path, { signal });
    let parts: Buffer[] = [];
    let length = 0;
    for await (const chunk of stream) {
        signal.throwIfAborted();
        const bytes = chunk as Buffer;
        let start = 0;
        while (start < bytes.length) {
            const newline = bytes.indexOf(0x0a, start);
            const end = newline === -1 ? bytes.length : newline + 1;
            length += end - start;
            if (length > PDF_ANNOTATION_PARSE_MAX_LINE_BYTES) {
                throw new Error(`PDF annotation parse sidecar line exceeds ${PDF_ANNOTATION_PARSE_MAX_LINE_BYTES} bytes`);
            }
            const part = bytes.subarray(start, end);
            if (newline === -1) {
                parts.push(part);
                break;
            }
            yield parts.length === 0 ? part : Buffer.concat([...parts, part], length);
            parts = [];
            length = 0;
            start = end;
        }
    }
    if (length > 0) {
        yield Buffer.concat(parts, length);
    }
    if (BigInt(stream.bytesRead) !== size) {
        throw new Error('PDF annotation parse sidecar changed while it was being read');
    }
}

async function readAnnotations(path: string, pageIndices: readonly number[] | undefined, signal: AbortSignal) {
    const entities: IPdfAnnotationParseResult['entities'] = [];
    const foreign: IPdfAnnotationParseResult['foreign'] = [];
    let pageCount: number | undefined;
    let expectedChunkIndex = 0;
    for await (const line of readAnnotationLines(path, signal)) {
        signal.throwIfAborted();
        let value: unknown;
        try {
            value = JSON.parse(line.toString('utf8'));
        } catch (error) {
            throw new Error('PDF annotation parse sidecar contains invalid JSON', { cause: error });
        }
        if (pageCount === undefined) {
            pageCount = decodeHeader(value, pageIndices);
            continue;
        }
        const { chunkIndex, entries } = v.parse(chunkSchema, value, { abortEarly: true });
        if (chunkIndex !== expectedChunkIndex++) {
            throw new Error('PDF annotation parse sidecar chunks are out of order');
        }
        if (entities.length + foreign.length + entries.length > PDF_ANNOTATION_PARSE_MAX_ENTRIES) {
            throw new RangeError(`PDF annotation parse contains more than ${PDF_ANNOTATION_PARSE_MAX_ENTRIES} entries`);
        }
        for (const entry of entries) {
            if (entry.kind === 'foreign') {
                foreign.push(entry);
            } else {
                entities.push(entry);
            }
        }
    }
    if (pageCount === undefined) {
        throw new Error('PDF annotation parse sidecar is empty');
    }
    return { pageCount, entities, foreign };
}

/** Streams the parsed annotations of `inputPath` (only `pages` when given) into the sidecar at `outputPath`. */
async function runParseNative(inputPath: string, outputPath: string, signal: AbortSignal, cancelGroup: string, pages?: number[]) {
    const nativePath = resolveNativePageOpsPath();
    if (!nativePath) {
        throw new Error('Cannot parse PDF annotations because the native page tool is unavailable');
    }
    await runDesktopPageOpsWasm(
        nativePath,
        { kind: 'parseAnnotations', inputPath, outputPath, modifiedAt: PARSE_MODIFIED_AT, ...(pages === undefined ? {} : { pages }) },
        {
            timeoutMs: PARSE_NATIVE_TIMEOUT_MS,
            commandLabel: 'evb-pdf-page-ops(parse-annotations)',
            signal,
            cancelGroup,
        },
    );
}

export async function parsePdfAnnotations(
    context: IDocumentsSenderIdContext,
    filePath: string,
    options: IPdfAnnotationParseOptions,
): Promise<IPdfAnnotationParseResult> {
    const expectedRevisionToken = parseDocumentRevisionToken(options?.expectedDocumentRevisionToken);
    if (expectedRevisionToken === null) {
        throw new Error('Document revision token is required to parse PDF annotations');
    }
    const resolvedPath = await resolveExistingReadablePdfPath(filePath, context.senderId);
    const revision = await getWorkingCopyRevision(resolvedPath, context.senderId);
    if (revision.token !== expectedRevisionToken) {
        throw createStaleRevisionError({
            documentRef: requireDocumentRef(resolvedPath),
            expectedRevision: expectedRevisionToken,
            actualRevision: revision.token,
        });
    }
    await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);

    return runNativePdfRead(
        context,
        resolvedPath,
        {
            group: 'pdf-annotation-parse',
            navigation: 'Renderer navigation canceled PDF annotation parsing',
        },
        async (signal, cancelGroup) => {
            const directory = await mkdtemp(join(getAppTempDir(), PARSE_DIRECTORY_PREFIX));
            activeDirectories.add(directory);
            try {
                signal.throwIfAborted();
                const sidecarPath = join(directory, PARSE_FILE_NAME);
                const { pageIndices } = options;
                // The page tool reads one-based page numbers.
                const pages = pageIndices?.map((index) => index + 1);
                await runWithWorkingCopyReadBacking(
                    resolvedPath,
                    (physicalPath) => runParseNative(physicalPath, sidecarPath, signal, cancelGroup, pages),
                    context.senderId === undefined ? {} : { ownerWebContentsId: context.senderId },
                );
                signal.throwIfAborted();
                await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);
                const parsed = await readAnnotations(sidecarPath, pageIndices, signal);
                await assertWorkingCopyRevisionCurrent(resolvedPath, expectedRevisionToken);
                signal.throwIfAborted();
                return {
                    documentRevisionToken: expectedRevisionToken,
                    ...(pageIndices === undefined ? {} : { pageIndices: [...pageIndices] }),
                    ...parsed,
                };
            } finally {
                await rm(directory, { force: true, recursive: true }).catch((error: unknown) => {
                    logger.warn('Failed to remove PDF annotation parse sidecar', { error: String(error) });
                });
                activeDirectories.delete(directory);
            }
        },
    );
}

export async function sweepStalePdfAnnotationParseArtifacts(maxAgeMs = PARSE_DEFAULT_TTL_MS, maxEntries = PARSE_SWEEP_MAX_ENTRIES) {
    const tempDir = getAppTempDir();
    const now = Date.now();
    let entries: string[];
    try {
        entries = await readdir(tempDir);
    } catch {
        return 0;
    }
    let deletedCount = 0;
    for (const entry of entries.filter((name) => name.startsWith(PARSE_DIRECTORY_PREFIX)).slice(0, maxEntries)) {
        const directoryPath = join(tempDir, entry);
        if (activeDirectories.has(directoryPath)) {
            continue;
        }
        try {
            const directoryStat = await lstat(directoryPath);
            if (!directoryStat.isDirectory() || directoryStat.isSymbolicLink()) {
                continue;
            }
            if (now - Math.floor(Math.max(directoryStat.mtimeMs, directoryStat.ctimeMs)) < maxAgeMs) {
                continue;
            }
            await rm(directoryPath, {
                force: true,
                recursive: true,
            });
            deletedCount += 1;
        } catch (error) {
            logger.warn('Failed to sweep stale PDF annotation parse artifact', { directoryPath, error: String(error) });
        }
    }
    return deletedCount;
}
