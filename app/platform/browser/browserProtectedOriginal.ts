import * as v from 'valibot';
import { decodeJson, encodeJson, STORE_ID_PATTERN } from '@document-store/documentDirectory';
import type { IStorePort } from '@document-store/storePort';
import { tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { handleKeyOf, resolveFileHandle } from '@app/platform/browser/browserPublication';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { TProtectedOriginalReason } from '@contracts/documentsPlatformFeatureSchemas';

const PROTECTED_ORIGINALS_DIR = 'signed-originals';
const PROTECTED_ORIGINAL_REASONS = ['signed-original', 'incomplete-original'] as const satisfies readonly TProtectedOriginalReason[];

const PERSISTED_RECORD_SCHEMA = v.pipe(
    v.object({
        version: v.literal(1),
        sourceRef: v.nullable(v.string()),
        handleKey: v.nullable(v.pipe(v.string(), v.minLength(1))),
        reason: v.optional(v.picklist(PROTECTED_ORIGINAL_REASONS)),
        signed: v.optional(v.boolean()),
        incomplete: v.optional(v.boolean()),
    }),
    v.transform((value) => {
        const sourceRef = value.sourceRef === null ? null : parseDocumentRef(value.sourceRef);
        if (value.sourceRef !== null && sourceRef === null) {
            return null;
        }
        // Desktop precedence: incomplete-original > signed-original; legacy records without reason/incomplete were signed.
        const reason: TProtectedOriginalReason = value.reason ?? (value.incomplete === true ? 'incomplete-original' : 'signed-original');
        return { version: 1 as const, reason, sourceRef, handleKey: value.handleKey };
    }),
);

export interface IBrowserProtectedOriginal {
    readonly reason: TProtectedOriginalReason;
    readonly sourceRef: TDocumentRef | null;
    readonly handleKey: string | null;
    readonly handle: FileSystemFileHandle | null;
    readonly directoryId: string | null;
}

const browserProtectedOriginals = new Map<string, IBrowserProtectedOriginal>();
const subscribedStores = new WeakSet<object>();

function recordPath(directoryId: string): string | null {
    return STORE_ID_PATTERN.test(directoryId) ? `${PROTECTED_ORIGINALS_DIR}/${directoryId}.json` : null;
}

function ensureRemovalSubscription() {
    const store = browserDocumentStore as Partial<typeof browserDocumentStore>;
    if (typeof store.onDocumentRecordRemoved !== 'function' || subscribedStores.has(store)) {
        return;
    }
    subscribedStores.add(store);
    store.onDocumentRecordRemoved((ref) => {
        void clearBrowserProtectedOriginal(ref);
    });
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
    return (await browserDocumentStore.ensureEntry(sourceRef).catch(() => null))?.saveHandle ?? null;
}

async function getDurablePort(portOverride?: IStorePort | null): Promise<IStorePort | null> {
    if (portOverride !== undefined) {
        return portOverride;
    }
    const store = browserDocumentStore as Partial<typeof browserDocumentStore>;
    return typeof store.stores === 'function' ? ((await store.stores().catch(() => null))?.durable?.port ?? null) : null;
}

export async function readPersistedBrowserProtectedOriginal(directoryId: string, portOverride?: IStorePort | null) {
    const path = recordPath(directoryId);
    const port = path ? await getDurablePort(portOverride) : null;
    if (!path || !port) {
        return null;
    }
    try {
        const parsed = v.safeParse(PERSISTED_RECORD_SCHEMA, decodeJson(await port.read(path)), { abortEarly: true });
        return parsed.success ? parsed.output : null;
    } catch {
        return null;
    }
}

export function getBrowserProtectedOriginal(workingPath: string): IBrowserProtectedOriginal | null {
    return browserProtectedOriginals.get(workingPath) ?? null;
}

export async function clearBrowserProtectedOriginal(workingPath: string, portOverride?: IStorePort | null): Promise<void> {
    const existing = browserProtectedOriginals.get(workingPath);
    browserProtectedOriginals.delete(workingPath);
    const directoryId = existing?.directoryId ?? tryBrowserDocumentRefId(workingPath);
    const path = directoryId ? recordPath(directoryId) : null;
    const port = path ? await getDurablePort(portOverride) : null;
    if (path && port) {
        await port.remove(path).catch(() => undefined);
    }
}

/** Copies protection only from an explicit parent working copy onto its fork. */
export async function inheritBrowserProtectedOriginal(workingPath: string, sourceWorkingPath?: string | null): Promise<void> {
    const protectedOriginal = sourceWorkingPath ? (browserProtectedOriginals.get(sourceWorkingPath) ?? null) : null;
    if (protectedOriginal !== null) {
        await protectBrowserOriginal(workingPath, protectedOriginal.reason, { fallbackSourceRef: protectedOriginal.sourceRef });
    }
}

export function resetInMemoryBrowserProtectedOriginalsForTests(): void {
    browserProtectedOriginals.clear();
}

export async function protectBrowserOriginal(
    workingPath: string,
    reason: TProtectedOriginalReason,
    options?: { fallbackSourceRef?: TDocumentRef | null; directoryId?: string | null; port?: IStorePort | null },
): Promise<void> {
    ensureRemovalSubscription();
    const existing = browserProtectedOriginals.get(workingPath);
    const effectiveReason: TProtectedOriginalReason = existing?.reason === 'incomplete-original' ? 'incomplete-original' : reason;
    const entry = await browserDocumentStore.ensureEntry(workingPath).catch(() => null);
    const sourceRef = entry?.sourceRef ?? options?.fallbackSourceRef ?? existing?.sourceRef ?? null;
    const handleKey = handleKeyOf(entry?.doc?.state().destination ?? null) ?? existing?.handleKey ?? null;
    const handle = (await resolveProtectedHandle(entry, handleKey, sourceRef)) ?? existing?.handle ?? null;
    const directoryId = options?.directoryId ?? entry?.doc?.id ?? tryBrowserDocumentRefId(workingPath);
    browserProtectedOriginals.set(workingPath, { reason: effectiveReason, sourceRef, handleKey, handle, directoryId });
    const path = directoryId ? recordPath(directoryId) : null;
    if (!path || entry?.memoryOnly) {
        return;
    }
    const port = await getDurablePort(options?.port);
    if (port) {
        await port.writeAtomic(path, encodeJson({ version: 1, reason: effectiveReason, sourceRef, handleKey })).catch(() => undefined);
    }
}

export async function restoreBrowserProtectedOriginal(
    workingPath: TDocumentRef,
    directoryId: string,
    tab: { sourceRef: TDocumentRef | null; requiresSaveAsOnFirstSave?: boolean | undefined },
    portOverride?: IStorePort | null,
): Promise<boolean> {
    ensureRemovalSubscription();
    const persisted = await readPersistedBrowserProtectedOriginal(directoryId, portOverride);
    const entry = await browserDocumentStore.ensureEntry(workingPath).catch(() => null);
    const destinationKey = handleKeyOf(entry?.doc?.state().destination ?? null);
    if (persisted !== null) {
        const sourceRef = persisted.sourceRef ?? tab.sourceRef ?? entry?.sourceRef ?? null;
        const handleKey = persisted.handleKey ?? destinationKey;
        const handle = await resolveProtectedHandle(entry, handleKey, sourceRef);
        browserProtectedOriginals.set(workingPath, { reason: persisted.reason, sourceRef, handleKey, handle, directoryId });
        return true;
    }
    if (tab.requiresSaveAsOnFirstSave === true && (destinationKey !== null || entry?.saveHandle != null)) {
        await protectBrowserOriginal(workingPath, 'signed-original', {
            fallbackSourceRef: tab.sourceRef,
            directoryId,
            port: portOverride ?? null,
        });
        return true;
    }
    return false;
}
