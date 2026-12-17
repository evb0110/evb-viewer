import { createHash } from 'node:crypto';
import type { BigIntStats } from 'node:fs';
import { open, stat } from 'node:fs/promises';
import { extname, isAbsolute } from 'path';
import { isSupportedOpenPath } from '@electron/image/pdfConversion';
import {
    commitDocumentMutation,
    createDocumentFromSource,
    discardOpenDocument,
    extensionOf,
    findWorkingCopyPathByOriginalPath,
    forkOpenDocument,
    getWorkingCopyBackingEntry,
    normalizeExpectedDocumentRevisionToken,
    openDocumentFromFile,
    pinOpenDocumentRevision,
    releasePinnedDocumentRevision,
    requireDocumentFile,
    requireOpenDocument,
    restoreOpenDocumentRevision,
    retainOpenDocumentRevisions,
    rewriteOpenDocument,
    type IOpenDocument,
} from '@electron/file-access/documentStore';
import { enqueueWorkingCopyMutation } from '@electron/file-access/workingCopyMutationQueue';
import type { IDocumentMutationRevisionOptions } from '@contracts/electronApiDocuments';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { isPdfFileEncrypted } from '@electron/file-access/isPdfFileEncrypted';
import { decryptWorkingCopyWithWriter, encodePdfPasswordBytes, PdfDecryptAttemptError } from '@electron/file-access/workingCopyDecryption';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import { normalizePdfAppendBase, probePdfAppendAdmission } from '@electron/pdf/pdfAppendBase';
import type { TPdfAppendAdmission } from '@contracts/pdfAppendAdmission';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import { isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { IPC_FILENAME_MAX_LENGTH } from '@electron/utils/ipcLimits';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import type { IDocumentsSenderIdContext } from '@electron/features/documents/documentsContexts';
import { isPdfDecryptPassword, PDF_DECRYPT_PASSWORD_MAX_BYTES } from '@contracts/pdfDecryptSchemas';
import { inheritProtectedSignedOriginal, protectSignedOriginal } from '@electron/features/documents/main/signedOriginalProtection';

const logger = createLogger('documents-dialogs');
const MAX_WORKING_COPY_DATA_BYTES = 16 * 1024 * 1024;

/** Validates the renderer's password at Main IPC ingress and converts it once to the bytes the decrypt reads. */
function toOptionalPdfPasswordBytes(value: unknown): Uint8Array | undefined {
    if (value === undefined) {
        return undefined;
    }
    if (!isPdfDecryptPassword(value)) {
        throw new Error(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
    }
    return encodePdfPasswordBytes(value);
}

const isPdfPath = (path: string) => extname(path).trim().toLowerCase() === '.pdf';

interface IPreparePdfOptions {
    /** The password's UTF-8 bytes; the ingress handler that made them zeros them. */
    passwordBytes?: Uint8Array | undefined;
    signal?: AbortSignal | undefined;
    /** Takes the resources a whole-file rewrite needs before it starts. */
    admitRewrite?: (() => Promise<void>) | undefined;
}

interface IPreparePdfResult {
    wasEncrypted: boolean;
    requiresSaveAsOnFirstSave: boolean;
}

async function isSourceSignedOrInconclusive(filePath: string, signal?: AbortSignal) {
    try {
        const profile = await analyzePdfConformancePath(filePath, {
            markerEvidence: 'structural-only',
            ...(signal ? { signal } : {}),
        });
        return profile.isSigned;
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.warn('Pre-rewrite PDF signature probe was inconclusive; requiring Save As on first save', {
            error: getErrorMessage(error),
        });
        return true;
    }
}

const FULL_PROBE_DIGEST_MAX_BYTES = 4 * 1024 * 1024;
const LARGE_PROBE_HEAD_BYTES = 64 * 1024;
const LARGE_PROBE_TAIL_BYTES = 128 * 1024;

async function statFileIdentity(filePath: string): Promise<BigIntStats | null> {
    return stat(filePath, { bigint: true }).catch(() => null);
}

function sameFileIdentity(left: BigIntStats | null, right: BigIntStats | null): boolean {
    return (
        left !== null &&
        right !== null &&
        left.dev === right.dev &&
        left.ino === right.ino &&
        left.size === right.size &&
        left.mtimeNs === right.mtimeNs &&
        left.ctimeNs === right.ctimeNs
    );
}

async function computeFileProbeDigest(filePath: string, expectedSize: bigint): Promise<string | null> {
    if (expectedSize < 0n || expectedSize > BigInt(Number.MAX_SAFE_INTEGER)) {
        return null;
    }
    const size = Number(expectedSize);
    const hash = createHash('sha256');
    let handle: Awaited<ReturnType<typeof open>> | null = null;
    try {
        handle = await open(filePath, 'r');
        const readRange = async (offset: number, length: number) => {
            const buffer = Buffer.allocUnsafe(length);
            let filled = 0;
            while (filled < length) {
                const { bytesRead } = await handle!.read(buffer, filled, length - filled, offset + filled);
                if (bytesRead <= 0) {
                    return false;
                }
                filled += bytesRead;
            }
            hash.update(buffer);
            return true;
        };
        if (size <= FULL_PROBE_DIGEST_MAX_BYTES) {
            if (size > 0 && !(await readRange(0, size))) {
                return null;
            }
            return `full:${size}:${hash.digest('hex')}`;
        }
        const headLen = Math.min(LARGE_PROBE_HEAD_BYTES, size);
        const tailLen = Math.min(LARGE_PROBE_TAIL_BYTES, size - headLen);
        if (!(await readRange(0, headLen))) {
            return null;
        }
        if (tailLen > 0 && !(await readRange(size - tailLen, tailLen))) {
            return null;
        }
        return `edges:${size}:${hash.digest('hex')}`;
    } catch {
        return null;
    } finally {
        await handle?.close().catch(() => undefined);
    }
}

/**
 * Decrypting or repairing a PDF is its first mutation, made before anyone reads it: the viewer reads decrypted
 * bytes, and the object numbers it captures belong to the file its edits are appended to. An ordinary PDF is left
 * as it is and the document stays without bytes of its own. A wrong password removes the document.
 */
async function preparePdf(entry: IOpenDocument, readPath: string, options: IPreparePdfOptions): Promise<IPreparePdfResult> {
    let wasEncrypted = false;
    let requiresSaveAsOnFirstSave = false;
    try {
        const initialStat = entry.admission ?? (await statFileIdentity(readPath));
        if (initialStat !== null && initialStat.size === 0n) {
            throw new DocumentOpenRefusalError('empty-pdf', 'The PDF file is empty (0 bytes)');
        }
        const encrypted = await isPdfFileEncrypted(readPath);
        let verifiedInitialProbe: { admission: TPdfAppendAdmission; stat: BigIntStats; digest: string } | null = null;
        let needsRewrite = false;
        if (!encrypted) {
            const statBeforeProbe = await statFileIdentity(readPath);
            const initialAdmission = await probePdfAppendAdmission(readPath, options.signal);
            const statAfterProbe = await statFileIdentity(readPath);
            needsRewrite = initialAdmission?.verdict === 'repairable';
            if (needsRewrite && initialAdmission !== null && sameFileIdentity(statBeforeProbe, statAfterProbe)) {
                const digest = await computeFileProbeDigest(readPath, statBeforeProbe!.size);
                const statAfterDigest = await statFileIdentity(readPath);
                const canTrustMetadataOnLargeFile =
                    statBeforeProbe!.size <= BigInt(FULL_PROBE_DIGEST_MAX_BYTES) || statBeforeProbe!.ctimeNs !== 0n;
                if (digest !== null && canTrustMetadataOnLargeFile && sameFileIdentity(statBeforeProbe, statAfterDigest)) {
                    verifiedInitialProbe = { admission: initialAdmission, stat: statBeforeProbe!, digest };
                }
            }
        }
        if (!encrypted && !needsRewrite) {
            return { wasEncrypted: false, requiresSaveAsOnFirstSave: false };
        }
        await rewriteOpenDocument(
            entry,
            async (staged) => {
                if (encrypted) {
                    const decryption = await decryptWorkingCopyWithWriter(staged, options.passwordBytes, options.signal);
                    if (decryption.outcome === 'needs-password' || decryption.outcome === 'unsupported') {
                        throw new PdfDecryptAttemptError(
                            decryption.outcome === 'needs-password' ? 'needs-password' : 'unsupported-encryption',
                        );
                    }
                    wasEncrypted = decryption.wasEncrypted;
                }
                let reusableAdmission: TPdfAppendAdmission | undefined;
                if (!encrypted && !wasEncrypted && verifiedInitialProbe !== null) {
                    const [sourceAfterStage, stagedStat] = await Promise.all([statFileIdentity(readPath), statFileIdentity(staged)]);
                    if (
                        sameFileIdentity(sourceAfterStage, verifiedInitialProbe.stat) &&
                        stagedStat?.size === verifiedInitialProbe.stat.size
                    ) {
                        const stagedDigest = await computeFileProbeDigest(staged, stagedStat.size);
                        if (stagedDigest === verifiedInitialProbe.digest) {
                            reusableAdmission = verifiedInitialProbe.admission;
                        }
                    }
                } else if (encrypted && !wasEncrypted) {
                    reusableAdmission = (await probePdfAppendAdmission(staged, options.signal)) ?? undefined;
                }
                // When decryption already produced unlocked bytes in `staged`, probe them
                // before `normalizePdfAppendBase` can rewrite `staged` in place. For an
                // unencrypted source, `readPath` stays intact, so probe it only after
                // normalization succeeds to avoid spurious signature warnings on refused files.
                const encryptedSignedOrInconclusive = wasEncrypted ? await isSourceSignedOrInconclusive(staged, options.signal) : false;
                const normalized = await normalizePdfAppendBase(staged, staged, {
                    ...(options.signal ? { signal: options.signal } : {}),
                    ...(options.admitRewrite ? { admitRewrite: options.admitRewrite } : {}),
                    ...(reusableAdmission ? { initialAdmission: reusableAdmission } : {}),
                });
                if (wasEncrypted) {
                    requiresSaveAsOnFirstSave = encryptedSignedOrInconclusive;
                } else if (normalized) {
                    requiresSaveAsOnFirstSave = await isSourceSignedOrInconclusive(readPath, options.signal);
                }
            },
            'open',
        );
    } catch (error) {
        await discardOpenDocument(entry);
        throw error;
    }
    return { wasEncrypted, requiresSaveAsOnFirstSave };
}

/** Opens the PDF or image at `path` as a document whose Save replaces that file. */
export async function openFileAsDocument(path: TOpenPath, ownerWebContentsId: number | undefined, options: IPreparePdfOptions = {}) {
    const entry = await openDocumentFromFile(path, ownerWebContentsId === undefined ? {} : { ownerWebContentsId });
    const prepared = isPdfPath(path) ? await preparePdf(entry, path, options) : { wasEncrypted: false, requiresSaveAsOnFirstSave: false };
    if (prepared.requiresSaveAsOnFirstSave) {
        await protectSignedOriginal(entry, path, entry.admission);
    }
    return { entry, ...prepared };
}

/** A new document holding the bytes of `source` that Save As publishes; `originalPath` only names it. */
export async function createDocumentFromFile(source: TOpenPath, originalPath: string | undefined, ownerWebContentsId?: number) {
    const entry = await createDocumentFromSource(source, {
        ext: extensionOf(source),
        ...(originalPath === undefined ? {} : { originalPath }),
        ...(ownerWebContentsId === undefined ? {} : { ownerWebContentsId }),
    });
    if (isPdfPath(source)) {
        await preparePdf(entry, await requireDocumentFile(entry), {});
    }
    return entry;
}

/**
 * New bytes for a document already open from `originalPath`, such as a moved tab's unsaved state: a copy of that
 * document, so its Save keeps checking and replacing the same file, rewritten with `source`.
 */
async function createRevisionOf(document: IOpenDocument, source: string | Uint8Array, ownerWebContentsId?: number) {
    const entry = await forkOpenDocument(document, ownerWebContentsId);
    await inheritProtectedSignedOriginal(document, entry);
    try {
        await commitDocumentMutation(
            entry,
            null,
            {
                kind: 'rewrite',
                source: typeof source === 'string' ? source : (file) => file.writeAt(0, source),
            },
            'replace-working-copy',
        );
    } catch (error) {
        await discardOpenDocument(entry);
        throw error;
    }
    return entry;
}

/**
 * A document holding the bytes of `source`: a new revision of the document open from `originalPath` when there is
 * one this window may use, so its Save keeps its destination, otherwise a new document Save As publishes.
 */
export async function createDocumentForOriginal(source: TOpenPath, originalPath: string | undefined, ownerWebContentsId: number) {
    const ref = originalPath === undefined ? null : findWorkingCopyPathByOriginalPath(originalPath, ownerWebContentsId);
    const document = ref ? getWorkingCopyBackingEntry(ref, ownerWebContentsId) : null;
    return document
        ? createRevisionOf(document, source, ownerWebContentsId)
        : createDocumentFromFile(source, originalPath, ownerWebContentsId);
}

function resolveTrustedOriginalDocument(originalPath: string | undefined, warningContext: string, senderId?: number) {
    const normalized = typeof originalPath === 'string' && originalPath.trim().length > 0 ? originalPath : undefined;
    if (normalized && (!isAbsolute(normalized) || !isSupportedOpenPath(normalized))) {
        throw new Error('Invalid original path');
    }
    const ref = normalized ? findWorkingCopyPathByOriginalPath(normalized, senderId) : null;
    if (normalized && !ref) {
        logger.warn('Ignoring untrusted original path', { warningContext });
    }
    return ref ? requireOpenDocument(ref, senderId) : null;
}

export async function handleCreateWorkingCopyFromData(
    context: IDocumentsSenderIdContext,
    fileName: string,
    data: Uint8Array,
    originalPath?: string,
    password?: string,
) {
    const normalizedName = typeof fileName === 'string' ? fileName.trim() : '';
    if (!normalizedName || normalizedName.length > IPC_FILENAME_MAX_LENGTH) {
        throw new Error('Invalid file name');
    }
    if (!(data instanceof Uint8Array) || data.byteLength === 0 || data.byteLength > MAX_WORKING_COPY_DATA_BYTES) {
        throw new Error('Invalid PDF payload');
    }
    const passwordBytes = toOptionalPdfPasswordBytes(password);
    try {
        const document = resolveTrustedOriginalDocument(originalPath, 'createWorkingCopyFromData', context.senderId);
        if (document) {
            return (await createRevisionOf(document, data, context.senderId)).ref;
        }
        const entry = await createDocumentFromSource(data, {
            ext: extensionOf(normalizedName),
            ...(context.senderId === undefined ? {} : { ownerWebContentsId: context.senderId }),
        });
        if (isPdfPath(normalizedName)) {
            await preparePdf(entry, await requireDocumentFile(entry), { passwordBytes });
        }
        return entry.ref;
    } finally {
        passwordBytes?.fill(0);
    }
}

export async function handleCreateWorkingCopyFromPath(
    context: IDocumentsSenderIdContext,
    sourcePath: TOpenPath,
    originalPath?: string,
    password?: string,
) {
    if (!isSupportedOpenPath(sourcePath)) {
        throw new Error('Invalid source file type');
    }
    const passwordBytes = toOptionalPdfPasswordBytes(password);
    try {
        return await createWorkingCopyFromPath(context, sourcePath, originalPath, passwordBytes);
    } finally {
        passwordBytes?.fill(0);
    }
}

async function createWorkingCopyFromPath(
    context: IDocumentsSenderIdContext,
    sourcePath: TOpenPath,
    originalPath: string | undefined,
    passwordBytes: Uint8Array | undefined,
) {
    const source = getWorkingCopyBackingEntry(sourcePath, context.senderId);
    if (source) {
        const forked = await forkOpenDocument(source, context.senderId);
        await inheritProtectedSignedOriginal(source, forked);
        return forked.ref;
    }
    const document =
        originalPath === sourcePath ? null : resolveTrustedOriginalDocument(originalPath, 'createWorkingCopyFromPath', context.senderId);
    if (document) {
        return (await createRevisionOf(document, sourcePath, context.senderId)).ref;
    }
    try {
        return (await openFileAsDocument(sourcePath, context.senderId, { passwordBytes })).entry.ref;
    } catch (error) {
        if (error instanceof DocumentOpenRefusalError) {
            throw new Error(
                encodeSerializableErrorEnvelope({
                    code: error.code,
                    message: error.code,
                    ...(error.fileName === undefined ? {} : { fileName: error.fileName }),
                }),
                { cause: error },
            );
        }
        throw error;
    }
}

/** Undo or redo of the document's bytes, in order with its other mutations. */
export function handleRestoreDocumentRevision(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    revision: TDocumentRevisionToken,
    options?: IDocumentMutationRevisionOptions,
) {
    const entry = requireOpenDocument(workingPath, context.senderId);
    const expected = normalizeExpectedDocumentRevisionToken(options);
    return enqueueWorkingCopyMutation(entry.ref, () => restoreOpenDocumentRevision(entry, revision, expected));
}

export function handleRetainDocumentRevisions(
    context: IDocumentsSenderIdContext,
    workingPath: string,
    revisions: TDocumentRevisionToken[],
) {
    const entry = requireOpenDocument(workingPath, context.senderId);
    return enqueueWorkingCopyMutation(entry.ref, () => retainOpenDocumentRevisions(entry, revisions)).then(() => undefined);
}

/** Pins the document's current revision for the window that asked, copying nothing until a change needs it. */
export function handlePinDocumentRevision(context: IDocumentsSenderIdContext, workingPath: string, revision: TDocumentRevisionToken) {
    return pinOpenDocumentRevision(workingPath, revision, context.senderId);
}

export function handleReleasePinnedDocumentRevision(context: IDocumentsSenderIdContext, pinnedRef: string) {
    return releasePinnedDocumentRevision(pinnedRef, context.senderId).then(() => undefined);
}
