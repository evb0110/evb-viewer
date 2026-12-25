import type {
    IScanCleanupMarginsMm,
    IScanCleanupPageOverride,
    TScanCleanupLayoutMode,
    TScanCleanupOutputModeSetting,
    TScanCleanupPageOverrides,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    cloneScanCleanupPreferenceValue,
    mergeScanCleanupDocumentPreferencePatches,
    isScanCleanupSourceSha256,
    type IScanCleanupDocumentPreferencePatch,
    type IScanCleanupGlobalPreferences,
    type IScanCleanupGlobalPreferencePatch,
} from '@contracts/scan-cleanup/scanCleanupSettings';
import type { EffectScope } from 'vue';
import { isEqual } from 'es-toolkit/predicate';
import {
    adoptScanCleanupDocumentKey,
    loadScanCleanupDocumentEntry,
    loadScanCleanupPreferences,
    saveScanCleanupDocumentPreferences,
    saveScanCleanupPreferencesPatch,
    SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS,
} from '@app/utils/browserScanCleanupPreferences';
import { BrowserLogger } from '@app/utils/browserLogger';

export interface IScanCleanupDocumentSettingsSnapshot {
    overrides: TScanCleanupPageOverrides;
    pageOverrideDefaults: IScanCleanupPageOverride | null;
    marginsMm: IScanCleanupMarginsMm | null;
    layoutMode: TScanCleanupLayoutMode;
    outputMode: TScanCleanupOutputModeSetting;
}

let preferences: IScanCleanupGlobalPreferences | null = null;
let persistenceScope: EffectScope | null = null;
let persistenceTimer: ReturnType<typeof setTimeout> | null = null;
let pendingPreferences: IScanCleanupGlobalPreferences | null = null;
let lifecycleListenersRegistered = false;
let persistenceRetryTimer: ReturnType<typeof setTimeout> | null = null;
let persistenceRetryAttempt = 0;
let observedPreferences: IScanCleanupGlobalPreferences | null = null;

const pendingGlobalFields = new Map<keyof IScanCleanupGlobalPreferences, unknown>();
// The store is the one owner of a document's settings in this renderer: every
// mounted view of that document hears when an edit to it has been saved.
type TDocumentSettingsCommitListener = (document: { sourceSha256: string | null; legacyDocumentKey: string | null }) => void;
const documentSettingsCommitListeners = new Set<TDocumentSettingsCommitListener>();
function announceDocumentSettingsCommit(sourceSha256: string | null | undefined, legacyDocumentKey: string | null | undefined) {
    const document = {
        sourceSha256: sourceSha256?.toLowerCase() ?? null,
        legacyDocumentKey: legacyDocumentKey ?? null,
    };
    // A view's failure to reread is its own; the write queue and the other
    // views go on.
    for (const listener of [...documentSettingsCommitListeners]) {
        try {
            listener(document);
        } catch (error) {
            BrowserLogger.error('scan-cleanup', 'Failed to reread committed document settings', error, {
                code: 'RENDERER_SCAN_CLEANUP_OPERATION_FAILED',
            });
        }
    }
}
export function onScanCleanupDocumentSettingsCommitted(listener: TDocumentSettingsCommitListener) {
    documentSettingsCommitListeners.add(listener);
    return () => documentSettingsCommitListeners.delete(listener);
}
interface IPendingDocumentUpdate {
    sourceSha256: string | null | undefined;
    legacyDocumentKey: string | null | undefined;
    patch: IScanCleanupDocumentPreferencePatch;
    token: IScanCleanupDocumentPersistenceToken;
}
const pendingDocumentUpdates = new Map<string, IPendingDocumentUpdate>();
let documentPersistenceTimer: ReturnType<typeof setTimeout> | null = null;

const documentPersistenceEpochs = new Map<string, number>();
const PERSISTENCE_RETRY_BASE_DELAY_MS = 1_000;
const PERSISTENCE_RETRY_MAX_DELAY_MS = 30_000;
const MAX_PERSISTENCE_RETRY_ATTEMPTS = 5;

export interface IScanCleanupDocumentPersistenceToken {
    legacyDocumentKey: string | null;
    legacyDocumentKeyEpoch: number;
    sourceSha256: string | null;
    sourceSha256Epoch: number;
}

function documentPersistenceEpochKey(kind: 'legacy' | 'sha256', value: string | null | undefined) {
    if (!value) {
        return null;
    }
    return `${kind}:${kind === 'sha256' ? value.toLowerCase() : value}`;
}

function readDocumentPersistenceEpoch(key: string | null) {
    return key === null ? 0 : (documentPersistenceEpochs.get(key) ?? 0);
}

export function captureScanCleanupDocumentPersistenceToken(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
): IScanCleanupDocumentPersistenceToken {
    const normalizedSourceSha256 = sourceSha256?.toLowerCase() ?? null;
    const normalizedLegacyDocumentKey = legacyDocumentKey ?? null;
    return {
        sourceSha256: normalizedSourceSha256,
        sourceSha256Epoch: readDocumentPersistenceEpoch(documentPersistenceEpochKey('sha256', normalizedSourceSha256)),
        legacyDocumentKey: normalizedLegacyDocumentKey,
        legacyDocumentKeyEpoch: readDocumentPersistenceEpoch(documentPersistenceEpochKey('legacy', normalizedLegacyDocumentKey)),
    };
}

export function isScanCleanupDocumentPersistenceTokenCurrent(token: IScanCleanupDocumentPersistenceToken) {
    return (
        token.sourceSha256Epoch === readDocumentPersistenceEpoch(documentPersistenceEpochKey('sha256', token.sourceSha256)) &&
        token.legacyDocumentKeyEpoch === readDocumentPersistenceEpoch(documentPersistenceEpochKey('legacy', token.legacyDocumentKey))
    );
}

export function extractPendingScanCleanupDocumentDefaultsPatch(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
): IScanCleanupDocumentPreferencePatch {
    const normalizedSha256 = isScanCleanupSourceSha256(sourceSha256) ? sourceSha256.toLowerCase() : null;
    let defaultsPatch: IScanCleanupDocumentPreferencePatch = {};
    const collectDefaults = (patch: IScanCleanupDocumentPreferencePatch | undefined) => {
        if (!patch) {
            return;
        }
        const next: IScanCleanupDocumentPreferencePatch = {};
        if (patch.marginsMm !== undefined) {
            next.marginsMm = cloneScanCleanupPreferenceValue(patch.marginsMm);
        }
        if (patch.layoutMode !== undefined) {
            next.layoutMode = patch.layoutMode;
        }
        if (patch.outputMode !== undefined) {
            next.outputMode = patch.outputMode;
        }
        if (patch.pageOverrideDefaults !== undefined) {
            next.pageOverrideDefaults = cloneScanCleanupPreferenceValue(patch.pageOverrideDefaults);
        }
        if (Object.keys(next).length > 0) {
            defaultsPatch = mergeScanCleanupDocumentPreferencePatches(defaultsPatch, next);
        }
    };
    for (const pending of pendingDocumentUpdates.values()) {
        if (!isScanCleanupDocumentPersistenceTokenCurrent(pending.token)) {
            continue;
        }
        const matchesSha = normalizedSha256 !== null && pending.sourceSha256?.toLowerCase() === normalizedSha256;
        const matchesLegacy =
            legacyDocumentKey !== undefined && legacyDocumentKey !== null && pending.legacyDocumentKey === legacyDocumentKey;
        if (matchesSha || matchesLegacy) {
            collectDefaults(pending.patch);
        }
    }
    return defaultsPatch;
}

export function invalidateScanCleanupDocumentPersistence(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
) {
    for (const key of [documentPersistenceEpochKey('sha256', sourceSha256), documentPersistenceEpochKey('legacy', legacyDocumentKey)]) {
        if (key !== null) {
            documentPersistenceEpochs.set(key, readDocumentPersistenceEpoch(key) + 1);
        }
    }
}

function schedulePersistenceRetry() {
    if (
        persistenceRetryTimer !== null ||
        (pendingDocumentUpdates.size === 0 && pendingPreferences === null)
    ) {
        return;
    }
    if (persistenceRetryAttempt >= MAX_PERSISTENCE_RETRY_ATTEMPTS) {
        BrowserLogger.warn('scan-cleanup', 'Stopped retrying failed settings persistence', () => ({
            attempts: persistenceRetryAttempt,
            reason: 'retry-limit-reached',
        }));
        return;
    }
    const delayMs = Math.min(PERSISTENCE_RETRY_BASE_DELAY_MS * 2 ** persistenceRetryAttempt, PERSISTENCE_RETRY_MAX_DELAY_MS);
    persistenceRetryAttempt += 1;
    persistenceRetryTimer = setTimeout(() => {
        persistenceRetryTimer = null;
        for (const [key, write] of pendingDocumentUpdates) {
            if (!isScanCleanupDocumentPersistenceTokenCurrent(write.token)) {
                pendingDocumentUpdates.delete(key);
                continue;
            }
            void Promise.resolve()
                .then(() => saveScanCleanupDocumentPreferencesInStore(write.sourceSha256, write.legacyDocumentKey, write.patch))
                .then(
                    () => pendingDocumentUpdates.delete(key),
                    () => undefined,
                );
        }
        if (pendingPreferences) {
            void flushScanCleanupPreferencesStore().catch(() => undefined);
        }
    }, delayMs);
}

function scheduleScanCleanupPreferencesPersistence(value: IScanCleanupGlobalPreferences) {
    // The coordinator is also imported by SSR and unit-test runners. There is
    // no durable browser store in those environments, so retaining a retry
    // timer would turn an intentional no-op into an endless error loop.
    if (typeof window === 'undefined') {
        return;
    }
    const previous = observedPreferences ?? cloneScanCleanupPreferenceValue(value);
    const changedKeys = (Object.keys(value) as Array<keyof IScanCleanupGlobalPreferences>).filter(
        (key) => !isEqual(previous[key], value[key]),
    );
    for (const key of changedKeys) {
        pendingGlobalFields.set(key, cloneScanCleanupPreferenceValue(value[key]));
    }
    observedPreferences = cloneScanCleanupPreferenceValue(value);
    pendingPreferences = cloneScanCleanupPreferenceValue(value);
    if (persistenceTimer !== null) {
        clearTimeout(persistenceTimer);
    }
    persistenceTimer = setTimeout(() => {
        void flushScanCleanupPreferencesStore().catch(() => undefined);
    }, SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS);
}

export async function flushScanCleanupPreferencesStore(): Promise<void> {
    if (persistenceTimer !== null) {
        clearTimeout(persistenceTimer);
        persistenceTimer = null;
    }
    const pending = pendingPreferences;
    if (!pending) {
        return;
    }
    const settingsPatch = Object.fromEntries(pendingGlobalFields) as IScanCleanupGlobalPreferencePatch;
    if (Object.keys(settingsPatch).length === 0) {
        pendingPreferences = null;
        persistenceRetryAttempt = 0;
        return;
    }
    try {
        const committed = await saveScanCleanupPreferencesPatch(settingsPatch);
        for (const [key, intent] of pendingGlobalFields) {
            if (isEqual(intent, settingsPatch[key]) || isEqual(intent, committed[key])) {
                pendingGlobalFields.delete(key);
            }
        }
        if (pendingPreferences === pending) {
            pendingPreferences = null;
        }
        persistenceRetryAttempt = 0;
    } catch (error) {
        BrowserLogger.error('scan-cleanup', 'Failed to persist browser settings', error, {
            code: 'RENDERER_SCAN_CLEANUP_OPERATION_FAILED',
        });
        schedulePersistenceRetry();
        return Promise.reject(error);
    }
}

function handleWindowLifecycle() {
    void flushScanCleanupPreferencesStore().catch(() => undefined);
}

function registerLifecycleListeners() {
    if (lifecycleListenersRegistered || typeof window === 'undefined') {
        return;
    }
    lifecycleListenersRegistered = true;
    window.addEventListener('pagehide', handleWindowLifecycle);
}

function unregisterLifecycleListeners() {
    if (!lifecycleListenersRegistered || typeof window === 'undefined') {
        return;
    }
    lifecycleListenersRegistered = false;
    window.removeEventListener('pagehide', handleWindowLifecycle);
}

/** Renderer-wide global preferences shared by every mounted scan-cleanup surface. */
export function getScanCleanupPreferencesStore() {
    if (preferences) {
        return preferences;
    }
    const initialPreferences = loadScanCleanupPreferences();
    const sharedPreferences = reactive(initialPreferences);
    preferences = sharedPreferences;
    observedPreferences = cloneScanCleanupPreferenceValue(initialPreferences);
    persistenceScope = effectScope(true);
    persistenceScope.run(() => {
        watch(
            sharedPreferences,
            (value) => {
                scheduleScanCleanupPreferencesPersistence(value);
            },
            {
                deep: true,
                flush: 'sync',
            },
        );
    });
    registerLifecycleListeners();
    return preferences;
}

export function loadScanCleanupDocumentSettings(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
): Promise<IScanCleanupDocumentSettingsSnapshot> {
    return adoptScanCleanupDocumentKey(sourceSha256, legacyDocumentKey).then((browserDocumentKey) => {
        const entry = loadScanCleanupDocumentEntry(browserDocumentKey);
        return {
            overrides: entry?.overrides ?? {},
            pageOverrideDefaults: entry?.pageOverrideDefaults ?? null,
            marginsMm: entry?.marginsMm ?? null,
            layoutMode: entry?.layoutMode ?? 'auto',
            outputMode: entry?.outputMode ?? 'auto',
        };
    });
}

export function saveScanCleanupDocumentPreferencesInStore(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
    patch: IScanCleanupDocumentPreferencePatch,
) {
    return adoptScanCleanupDocumentKey(sourceSha256, legacyDocumentKey)
        .then((documentKey) => saveScanCleanupDocumentPreferences(documentKey, patch))
        .then(() => announceDocumentSettingsCommit(sourceSha256, legacyDocumentKey));
}

export function scheduleScanCleanupDocumentPreferencesInStore(
    sourceSha256: string | null | undefined,
    legacyDocumentKey: string | null | undefined,
    patch: IScanCleanupDocumentPreferencePatch,
) {
    const key = `${sourceSha256 ?? ''}\0${legacyDocumentKey ?? ''}`;
    const previous = pendingDocumentUpdates.get(key);
    const token = captureScanCleanupDocumentPersistenceToken(sourceSha256, legacyDocumentKey);
    const usablePrevious = previous && isScanCleanupDocumentPersistenceTokenCurrent(previous.token) ? previous : undefined;
    pendingDocumentUpdates.set(key, {
        sourceSha256,
        legacyDocumentKey,
        patch: mergeScanCleanupDocumentPreferencePatches(usablePrevious?.patch, cloneScanCleanupPreferenceValue(patch)),
        token,
    });
    if (documentPersistenceTimer !== null) {
        clearTimeout(documentPersistenceTimer);
    }
    // The flush keeps a patch whose write fails and retries it.
    documentPersistenceTimer = setTimeout(() => {
        documentPersistenceTimer = null;
        void flushScanCleanupDocumentPreferencesStore().catch(() => undefined);
    }, SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS);
    return Promise.resolve();
}

export async function flushScanCleanupDocumentPreferencesStore() {
    if (documentPersistenceTimer !== null) {
        clearTimeout(documentPersistenceTimer);
        documentPersistenceTimer = null;
    }
    const writes = [...pendingDocumentUpdates.values()];
    pendingDocumentUpdates.clear();
    let firstError: unknown = null;
    for (const write of writes) {
        if (!isScanCleanupDocumentPersistenceTokenCurrent(write.token)) {
            continue;
        }
        try {
            await saveScanCleanupDocumentPreferencesInStore(write.sourceSha256, write.legacyDocumentKey, write.patch);
        } catch (error) {
            const key = `${write.sourceSha256 ?? ''}\0${write.legacyDocumentKey ?? ''}`;
            if (isScanCleanupDocumentPersistenceTokenCurrent(write.token)) {
                const newer = pendingDocumentUpdates.get(key);
                pendingDocumentUpdates.set(key, {
                    ...write,
                    patch: mergeScanCleanupDocumentPreferencePatches(write.patch, newer?.patch ?? {}),
                });
            }
            firstError ??= error;
        }
    }
    if (firstError !== null) {
        schedulePersistenceRetry();
        throw firstError instanceof Error ? firstError : new Error('Scan cleanup document persistence failed');
    }
}

/** Re-loads the singleton on its next access. Primarily useful for isolated tests. */
export function resetScanCleanupPreferencesStore() {
    pendingPreferences = null;
    if (persistenceTimer !== null) {
        clearTimeout(persistenceTimer);
    }
    persistenceTimer = null;
    persistenceScope?.stop();
    persistenceScope = null;
    unregisterLifecycleListeners();
    preferences = null;
    pendingDocumentUpdates.clear();
    pendingGlobalFields.clear();
    persistenceRetryAttempt = 0;
    if (persistenceRetryTimer !== null) {
        clearTimeout(persistenceRetryTimer);
        persistenceRetryTimer = null;
    }
    observedPreferences = null;
    if (documentPersistenceTimer !== null) {
        clearTimeout(documentPersistenceTimer);
        documentPersistenceTimer = null;
    }
    documentPersistenceEpochs.clear();
}
