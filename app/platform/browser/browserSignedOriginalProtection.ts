import { decodeJson, encodeJson, isRecord, STORE_ID_PATTERN } from '@document-store/documentDirectory';
import type { IStorePort } from '@document-store/storePort';
import { tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { handleKeyOf, resolveFileHandle } from '@app/platform/browser/browserPublication';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';

const SIGNED_ORIGINALS_DIR = 'signed-originals';

export interface IBrowserProtectedSignedOriginal {
    readonly sourceRef: TDocumentRef | null;
    readonly handleKey: string | null;
    readonly handle: FileSystemFileHandle | null;
}

interface IPersistedBrowserProtectedSignedOriginal {
    readonly version: 1;
    readonly sourceRef: TDocumentRef | null;
    readonly handleKey: string | null;
}

const browserProtectedSignedOriginals = new Map<string, IBrowserProtectedSignedOriginal>();
const knownUnsignedWorkingCopies = new Set<string>();

function signedOriginalRecordPath(directoryId: string): string | null {
    return STORE_ID_PATTERN.test(directoryId) ? `${SIGNED_ORIGINALS_DIR}/${directoryId}.json` : null;
}

async function resolveProtectedHandle(
    entry: Awaited<ReturnType<typeof browserDocumentStore.ensureEntry>>,
    handleKey: string | null,
    sourceRef: TDocumentRef | null,
): Promise<FileSystemFileHandle | null> {
    const handle = entry?.saveHandle ?? (handleKey === null ? null : await resolveFileHandle(handleKey).catch(() => null));
    if (handle || !sourceRef) {
        return handle;
    }
    const sourceEntry = await browserDocumentStore.ensureEntry(sourceRef).catch(() => null);
    return sourceEntry?.saveHandle ?? null;
}

async function getDurablePort(portOverride?: IStorePort | null): Promise<IStorePort | null> {
    if (portOverride !== undefined) {
        return portOverride;
    }
    const store = browserDocumentStore as Partial<typeof browserDocumentStore>;
    if (typeof store.stores !== 'function') {
        return null;
    }
    return (await store.stores().catch(() => null))?.durable?.port ?? null;
}

function decodePersistedRecord(value: unknown): IPersistedBrowserProtectedSignedOriginal | null {
    if (!isRecord(value) || value.version !== 1) {
        return null;
    }
    const sourceRef = value.sourceRef === null ? null : parseDocumentRef(value.sourceRef);
    if (value.sourceRef !== null && sourceRef === null) {
        return null;
    }
    const handleKey =
        value.handleKey === null ? null : typeof value.handleKey === 'string' && value.handleKey.length > 0 ? value.handleKey : null;
    if (value.handleKey !== null && handleKey === null) {
        return null;
    }
    return { version: 1, sourceRef, handleKey };
}

export async function readPersistedBrowserProtectedSignedOriginal(
    directoryId: string,
    portOverride?: IStorePort | null,
): Promise<IPersistedBrowserProtectedSignedOriginal | null> {
    const path = signedOriginalRecordPath(directoryId);
    const port = path ? await getDurablePort(portOverride) : null;
    if (!path || !port) {
        return null;
    }
    try {
        return decodePersistedRecord(decodeJson(await port.read(path)));
    } catch {
        return null;
    }
}

export function getBrowserProtectedSignedOriginal(workingPath: string): IBrowserProtectedSignedOriginal | null {
    return browserProtectedSignedOriginals.get(workingPath) ?? null;
}

export function isBrowserWorkingCopyKnownUnsigned(workingPath: string): boolean {
    return knownUnsignedWorkingCopies.has(workingPath);
}

export function markBrowserWorkingCopyUnsigned(workingPath: string): void {
    if (!browserProtectedSignedOriginals.has(workingPath)) {
        knownUnsignedWorkingCopies.add(workingPath);
    }
}

export function clearBrowserWorkingCopyUnsigned(workingPath: string): void {
    knownUnsignedWorkingCopies.delete(workingPath);
}

export function resetInMemoryBrowserProtectedSignedOriginalsForTests(): void {
    browserProtectedSignedOriginals.clear();
    knownUnsignedWorkingCopies.clear();
}

export async function registerBrowserProtectedSignedOriginal(
    workingPath: string,
    options?: {
        fallbackSourceRef?: TDocumentRef | null;
        directoryId?: string | null;
        port?: IStorePort | null;
    },
): Promise<void> {
    const entry = await browserDocumentStore.ensureEntry(workingPath).catch(() => null);
    const sourceRef = entry?.sourceRef ?? options?.fallbackSourceRef ?? null;
    const handleKey = handleKeyOf(entry?.doc?.state().destination ?? null);
    const handle = await resolveProtectedHandle(entry, handleKey, sourceRef);
    knownUnsignedWorkingCopies.delete(workingPath);
    browserProtectedSignedOriginals.set(workingPath, {
        sourceRef,
        handleKey,
        handle,
    });
    const directoryId = options?.directoryId ?? entry?.doc?.id ?? tryBrowserDocumentRefId(workingPath);
    const path = directoryId ? signedOriginalRecordPath(directoryId) : null;
    if (!path || entry?.memoryOnly) {
        return;
    }
    const port = await getDurablePort(options?.port);
    if (port) {
        await port
            .writeAtomic(path, encodeJson({ version: 1, sourceRef, handleKey } satisfies IPersistedBrowserProtectedSignedOriginal))
            .catch(() => undefined);
    }
}

export async function restoreBrowserProtectedSignedOriginal(
    workingPath: TDocumentRef,
    directoryId: string,
    tab: { sourceRef: TDocumentRef | null; requiresSaveAsOnFirstSave?: boolean | undefined },
    portOverride?: IStorePort | null,
): Promise<boolean> {
    const persisted = await readPersistedBrowserProtectedSignedOriginal(directoryId, portOverride);
    const entry = await browserDocumentStore.ensureEntry(workingPath).catch(() => null);
    const destinationKey = handleKeyOf(entry?.doc?.state().destination ?? null);
    if (persisted !== null) {
        const sourceRef = persisted.sourceRef ?? tab.sourceRef ?? entry?.sourceRef ?? null;
        const handleKey = persisted.handleKey ?? destinationKey;
        const handle = await resolveProtectedHandle(entry, handleKey, sourceRef);
        browserProtectedSignedOriginals.set(workingPath, {
            sourceRef,
            handleKey,
            handle,
        });
        return true;
    }
    if (tab.requiresSaveAsOnFirstSave === true && (destinationKey !== null || entry?.saveHandle != null)) {
        await registerBrowserProtectedSignedOriginal(workingPath, {
            fallbackSourceRef: tab.sourceRef,
            directoryId,
            port: portOverride ?? null,
        });
        return true;
    }
    return false;
}
