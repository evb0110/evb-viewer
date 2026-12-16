import { getInputFileExtension } from '@electron/utils/documentFileTypes';
import { existsSync, lstatSync, realpathSync, statSync } from 'fs';
import { resolve } from 'path';
import {
    describeReadPathValidationForDiagnostics,
    isReservedTempPath,
    resolveAllowedReadPath,
    getManagedTempPathAccessDecision,
} from '@electron/utils/pathValidator';
import {
    findWorkingCopyPathByOriginalPath,
    getOpenDocument,
    getWorkingCopyBackingEntry,
    type IOpenDocument,
} from '@electron/file-access/documentStore';
import { isAllowedDjvuViewingPath } from '@electron/features/djvu/public';
import { requireOpenPath } from '@electron/file-access/openPathCapabilities';

const MAX_IPC_READ_BYTES = 16 * 1024 * 1024;
const ALLOWED_DOCUMENT_BINARY_READ_EXTENSIONS = new Set(['.pdf', '.djvu', '.djv']);
const ALLOWED_IMAGE_BINARY_READ_EXTENSIONS = new Set([
    '.apng',
    '.avif',
    '.bmp',
    '.gif',
    '.jpeg',
    '.jpg',
    '.png',
    '.svg',
    '.svgz',
    '.webp',
    '.ico',
]);
const ALLOWED_DIRECT_SOURCE_READ_EXTENSIONS = new Set(['.djvu', '.djv']);

export function normalizeNonEmptyPath(filePath: unknown) {
    if (typeof filePath !== 'string' || !filePath.trim()) {
        throw new Error('Invalid file path: path must be a non-empty string');
    }
    return filePath;
}

function resolveDirectSourceReadPath(normalizedPath: string, extension: string, senderId?: number) {
    if (!ALLOWED_DIRECT_SOURCE_READ_EXTENSIONS.has(extension)) {
        return null;
    }

    const isDirectReadAllowed =
        typeof senderId === 'number' ? isAllowedDjvuViewingPath(normalizedPath, senderId) : isAllowedDjvuViewingPath(normalizedPath);
    if (!isDirectReadAllowed) {
        return null;
    }

    const absolutePath = resolve(normalizedPath);
    try {
        // Sync on purpose: packaged Windows Electron mishandles fs.promises
        // metadata calls through its ASAR fs shim (issue #82).
        if (lstatSync(absolutePath).isSymbolicLink()) {
            return null;
        }

        const resolved = realpathSync(absolutePath);
        return isReservedTempPath(resolved) ? null : resolved;
    } catch {
        return null;
    }
}

function pathExists(path: string) {
    return existsSync(path);
}

/** An open document's ref: its bytes are reached through the document store, not at the path itself. */
function isManagedRef(normalizedPath: string, senderId?: number) {
    return getWorkingCopyBackingEntry(normalizedPath, senderId) !== null;
}

function isReadablePathAllowedForSender(path: string, senderId?: number) {
    if (getManagedTempPathAccessDecision(senderId === undefined ? {} : { senderId }, path) === null) {
        return false;
    }
    // A file of an open document belongs to the window that owns the document.
    return getOpenDocument(path) === null || getOpenDocument(path, senderId) !== null;
}

export interface IResolvedReadableTarget {
    readonly path: string;
    readonly entry: IOpenDocument | null;
}

async function resolveReadableTarget(
    normalizedPath: string,
    extension: string,
    senderId?: number,
): Promise<IResolvedReadableTarget | null> {
    // An exact managed document ref is a logical store key (nothing is stored
    // under it on disk) and is never inside the reserved pinned-revisions dir.
    // Resolving it first avoids dozens of synchronous realpath/lstat syscalls
    // per IPC range read on the main thread.
    const directEntry = getWorkingCopyBackingEntry(normalizedPath, senderId);
    if (directEntry !== null) {
        return {
            path: directEntry.ref,
            entry: directEntry,
        };
    }

    if (isReservedTempPath(normalizedPath) || !isReadablePathAllowedForSender(normalizedPath, senderId)) {
        return null;
    }
    // The renderer may still name the original of an open document.
    const mappedWorkingCopyPath = findWorkingCopyPathByOriginalPath(normalizedPath, senderId);
    if (mappedWorkingCopyPath) {
        return {
            path: mappedWorkingCopyPath,
            entry: getWorkingCopyBackingEntry(mappedWorkingCopyPath, senderId),
        };
    }

    const directResolvedPath = await resolveAllowedReadPath(normalizedPath);
    if (directResolvedPath && isReadablePathAllowedForSender(directResolvedPath, senderId)) {
        return {
            path: directResolvedPath,
            entry: getWorkingCopyBackingEntry(directResolvedPath, senderId),
        };
    }

    const fallbackPath =
        resolveGrantedReadablePathSync(normalizedPath, senderId) ?? resolveDirectSourceReadPath(normalizedPath, extension, senderId);
    return fallbackPath === null
        ? null
        : {
              path: fallbackPath,
              entry: getWorkingCopyBackingEntry(fallbackPath, senderId),
          };
}

function resolveGrantedReadablePathSync(normalizedPath: string, senderId?: number) {
    try {
        const grantedPath = requireOpenPath(normalizedPath, senderId);
        return isReservedTempPath(grantedPath) ? null : grantedPath;
    } catch {
        return null;
    }
}

/**
 * Read rejections must name what was rejected and whether a working-copy
 * mapping existed, or the failure stage cannot be localized from the
 * renderer-visible error (issue #82 took two release attempts to even find
 * the failing path). Paths already appear in sibling errors ("File not
 * found: ..."), so this leaks nothing new.
 */
function describeRejectedReadPath(normalizedPath: string, senderId?: number) {
    const mappedWorkingCopyPath = findWorkingCopyPathByOriginalPath(normalizedPath, senderId);
    const scopedDocument = isManagedRef(normalizedPath, senderId) ? 'yes' : 'no';
    const unscopedDocument = isManagedRef(normalizedPath) ? 'yes' : 'no';
    return (
        'Invalid file path: reads only allowed within temp directory ' +
        `(rejected: ${normalizedPath}; mapped working copy: ${mappedWorkingCopyPath ?? 'none'}; ` +
        `document[sender=${senderId ?? 'none'}]=${scopedDocument}; document[any]=${unscopedDocument}; ` +
        `${describeReadPathValidationForDiagnostics(normalizedPath)})`
    );
}

export async function resolveExistingReadableBinaryPath(filePath: unknown, senderId?: number) {
    const normalizedPath = normalizeNonEmptyPath(filePath);
    const extension = getInputFileExtension(normalizedPath);
    if (!ALLOWED_DOCUMENT_BINARY_READ_EXTENSIONS.has(extension)) {
        throw new Error('Invalid file type: only PDF and DjVu files are allowed');
    }

    return resolveExistingReadablePath(normalizedPath, extension, senderId);
}

export async function resolveExistingReadableDocumentOrImageTarget(filePath: unknown, senderId?: number): Promise<IResolvedReadableTarget> {
    const normalizedPath = normalizeNonEmptyPath(filePath);
    const extension = getInputFileExtension(normalizedPath);
    if (!isAllowedBinaryReadExtension(extension)) {
        throw new Error('Invalid file type: only supported document and image files are allowed');
    }

    return resolveExistingReadableTarget(normalizedPath, extension, senderId);
}

export async function resolveExistingReadableDocumentOrImagePath(filePath: unknown, senderId?: number) {
    return (await resolveExistingReadableDocumentOrImageTarget(filePath, senderId)).path;
}

async function resolveExistingReadableTarget(
    normalizedPath: string,
    extension: string,
    senderId?: number,
): Promise<IResolvedReadableTarget> {
    const target = await resolveReadableTarget(normalizedPath, extension, senderId);
    if (!target) {
        throw new Error(describeRejectedReadPath(normalizedPath, senderId));
    }

    if (target.entry === null && !pathExists(target.path)) {
        throw new Error(`File not found: ${normalizedPath}`);
    }

    return target;
}

async function resolveExistingReadablePath(normalizedPath: string, extension: string, senderId?: number) {
    return (await resolveExistingReadableTarget(normalizedPath, extension, senderId)).path;
}

export async function resolveExistingReadablePdfPath(filePath: unknown, senderId?: number) {
    const normalizedPath = normalizeNonEmptyPath(filePath);
    const extension = getInputFileExtension(normalizedPath);
    if (extension !== '.pdf') {
        throw new Error('Invalid file type: only PDF files are allowed');
    }

    return resolveExistingReadablePath(normalizedPath, extension, senderId);
}

export function assertWithinIpcReadBudget(resolvedPath: string, knownSize?: number) {
    const size = knownSize ?? statSync(resolvedPath).size;
    if (size > MAX_IPC_READ_BYTES) {
        throw new Error(`Invalid file: exceeds max IPC read size (${MAX_IPC_READ_BYTES} bytes); use range reads`);
    }
}

export function isAllowedBinaryReadExtension(extension: string) {
    const normalized = extension.toLowerCase();
    return ALLOWED_DOCUMENT_BINARY_READ_EXTENSIONS.has(normalized) || ALLOWED_IMAGE_BINARY_READ_EXTENSIONS.has(normalized);
}
