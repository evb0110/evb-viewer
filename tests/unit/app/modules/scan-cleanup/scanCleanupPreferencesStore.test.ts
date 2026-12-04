// @vitest-environment happy-dom

import {mkdir, mkdtemp, readFile, rename, rm} from 'node:fs/promises';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, createApp, defineComponent, h, nextTick, ref} from 'vue';
import type * as preferencesStoreModule from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';
import {BrowserLogger} from '@app/utils/browserLogger';
import {createScanCleanupSettingsStore} from '@electron/features/scan-cleanup/createScanCleanupSettingsStore';
import {createScanCleanupPageOverride, getScanCleanupPageOverrideDefaults} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {resolveScanCleanupOutputPlacement} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {createDefaultScanCleanupSettingsFile, type IScanCleanupSettingsChange} from '@contracts/scan-cleanup/scanCleanupSettings';
import {useWorkspaceCommandLedger} from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';
import {workspaceCommandSinkKey} from '@app/types/workspaceCommand';
import {useScanCleanupSelection} from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import {useScanCleanupDocumentSettings} from '@app/modules/scan-cleanup/composables/useScanCleanupDocumentSettings';
import {
    scanCleanupSourceIdentityKey,
    type TScanCleanupSourceIdentityState,
} from '@app/modules/scan-cleanup/composables/useScanCleanupSourceSha256';
import {
    DEFAULT_SCAN_CLEANUP_DOCUMENT_OUTPUT_MODE,
    loadScanCleanupDocumentOutputMode,
    SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS,
} from '@app/utils/browserScanCleanupPreferences';
import {discardScanCleanupDocumentState} from '@app/modules/scan-cleanup/runtime/discardScanCleanupDocumentState';
import {
    flushScanCleanupDocumentPreferencesStore,
    flushScanCleanupPreferencesStore,
    getScanCleanupPreferencesStore,
    loadScanCleanupDocumentSettings,
    resetScanCleanupPreferencesStore,
    retryScanCleanupPreferences,
    saveScanCleanupDocumentPreferencesInStore,
    scheduleScanCleanupDocumentPreferencesInStore,
    whenScanCleanupPreferencesReady,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';

const capability = vi.hoisted(() => ({
    value: {
        getSettings: vi.fn(),
        updateSettings: vi.fn(),
        onSettingsChanged: vi.fn(),
    },
}));
const temporaryDirectories: string[] = [];
// Store operations still running when a test ends would write into a
// directory that teardown is deleting; teardown waits for them first.
const pendingStoreOperations = new Set<Promise<unknown>>();

function trackStoreOperation<T>(operation: Promise<T>) {
    // Callers get the tracked promise, so a rejection nobody observes still
    // surfaces as unhandled instead of being consumed here.
    const tracked: Promise<T> = operation.then(
        (value) => {
            pendingStoreOperations.delete(tracked);
            return value;
        },
        (error: unknown) => {
            pendingStoreOperations.delete(tracked);
            throw error;
        },
    );
    pendingStoreOperations.add(tracked);
    return tracked;
}
const settingsSubscribers = new Set<(settings: IScanCleanupSettingsChange) => void>();

function broadcastSettings(settings: IScanCleanupSettingsChange) {
    for (const subscriber of settingsSubscribers) {
        subscriber(settings);
    }
}

async function createDurableSettingsStore(onSettingsChanged = broadcastSettings, replace = rename) {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    const directory = await mkdtemp(join(process.cwd(), '.devkit', 'p8-settings-'));
    temporaryDirectories.push(directory);
    const filePath = join(directory, 'scan-cleanup-settings.json');
    const store = createScanCleanupSettingsStore({
        filePath,
        onSettingsChanged,
        replace,
    });
    return {
        filePath,
        store: {
            get: (...args: Parameters<typeof store.get>) => trackStoreOperation(store.get(...args)),
            update: (...args: Parameters<typeof store.update>) => trackStoreOperation(store.update(...args)),
        },
    };
}

// Binds the main-process IPC handlers; the store's callback delivers events.
function connectMainProcessSettings(store: ReturnType<typeof createScanCleanupSettingsStore>) {
    capability.value.getSettings.mockImplementation(store.get);
    capability.value.updateSettings.mockImplementation(store.update);
}

const platform = vi.hoisted(() => ({desktop: true}));
vi.mock('@app/utils/platform', () => ({isDesktopPlatformActive: () => platform.desktop}));
vi.mock('@app/utils/getScanCleanupCapability', () => ({getScanCleanupCapability: () => capability.value}));

describe('scan cleanup renderer preference store', () => {
    beforeEach(() => {
        resetScanCleanupPreferencesStore();
        localStorage.clear();
        vi.clearAllMocks();
        capability.value.getSettings.mockResolvedValue(createDefaultScanCleanupSettingsFile());
        capability.value.updateSettings.mockImplementation(async (request) => {
            const result = createDefaultScanCleanupSettingsFile();
            Object.assign(result.settings, request.settingsPatch);
            if (request.settingsPatch !== undefined) {
                broadcastSettings({
                    settings: result.settings,
                    requestId: request.requestId,
                });
            }
            return result;
        });
        settingsSubscribers.clear();
        capability.value.onSettingsChanged.mockImplementation((subscriber: (settings: IScanCleanupSettingsChange) => void) => {
            settingsSubscribers.add(subscriber);
            return () => {
                settingsSubscribers.delete(subscriber);
            };
        });
    });

    afterEach(async () => {
        vi.useRealTimers();
        vi.restoreAllMocks();
        platform.desktop = true;
        resetScanCleanupPreferencesStore();
        // A settling operation can start another (a read that leads to a write).
        while (pendingStoreOperations.size > 0) {
            await Promise.allSettled([...pendingStoreOperations]);
        }
        await Promise.all(
            temporaryDirectories.splice(0).map((directory) =>
                rm(directory, {
                    recursive: true,
                    force: true,
                }),
            ),
        );
    });

    it('keeps a browser document edit whose debounced write hit a full storage, and writes it once there is room', async () => {
        platform.desktop = false;
        vi.useFakeTimers();
        const sourceSha256 = 'd'.repeat(64);
        getScanCleanupPreferencesStore();
        const setItem = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
            throw new DOMException('Storage is full', 'QuotaExceededError');
        });
        await scheduleScanCleanupDocumentPreferencesInStore(sourceSha256, 'browser://quota.pdf', {outputMode: 'color'});
        await vi.advanceTimersByTimeAsync(SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS + 1);
        expect(setItem).toHaveBeenCalled();
        expect(loadScanCleanupDocumentOutputMode(sourceSha256)).not.toBe('color');

        setItem.mockRestore();
        await flushScanCleanupDocumentPreferencesStore();
        expect(loadScanCleanupDocumentOutputMode(sourceSha256)).toBe('color');
    });

    it('keeps another window reading-order commit when an older local save reply arrives late', async () => {
        const {store, filePath} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const shown = getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        let release!: (value: Awaited<ReturnType<typeof store.update>>) => void;
        let committed!: (value: Awaited<ReturnType<typeof store.update>>) => void;
        const started = new Promise<Awaited<ReturnType<typeof store.update>>>((done) => {
            committed = done;
        });
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            const value = await store.update(request);
            committed(value);
            return new Promise((done) => {
                release = done;
            });
        });
        shown.binarization = 'sauvola';
        const saving = flushScanCleanupPreferencesStore();
        const older = await started;
        await store.update({settingsPatch: {readingOrder: 'rtl'}});
        expect(shown.readingOrder).toBe('rtl');
        release(older);
        await saving;
        expect(JSON.parse(await readFile(filePath, 'utf8')).settings).toMatchObject({
            readingOrder: 'rtl',
            binarization: 'sauvola',
        });
        expect({
            readingOrder: shown.readingOrder,
            binarization: shown.binarization,
        }).toEqual({
            readingOrder: 'rtl',
            binarization: 'sauvola',
        });
    });

    it('rereads a cached document changed by another window', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const hash = 'd'.repeat(64);
        await store.update({
            document: {
                sourceSha256: hash,
                patch: {outputMode: 'grayscale'},
            },
        });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        expect((await loadScanCleanupDocumentSettings(hash, '/documents/shared.pdf')).outputMode).toBe('grayscale');

        await store.update({
            document: {
                sourceSha256: hash,
                patch: {outputMode: 'color'},
            },
        });
        expect((await loadScanCleanupDocumentSettings(hash, '/documents/shared.pdf')).outputMode).toBe('color');
    });

    it.each([true, false])('loads retired browser guidance value %s and drops it on the next edit', async (dismissed) => {
        platform.desktop = false;
        const key = 'evb.scanCleanup.settings.v1';
        localStorage.setItem(key, JSON.stringify({readingOrder: 'rtl', firstRunGuidanceDismissed: dismissed}));
        const preferences = getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        expect(preferences.readingOrder).toBe('rtl');
        expect(preferences).not.toHaveProperty('firstRunGuidanceDismissed');
        preferences.skipBlankPages = true;
        await flushScanCleanupPreferencesStore();
        expect(JSON.parse(localStorage.getItem(key) ?? '{}')).toMatchObject({readingOrder: 'rtl', skipBlankPages: true});
        expect(JSON.parse(localStorage.getItem(key) ?? '{}')).not.toHaveProperty('firstRunGuidanceDismissed');
    });

    it('persists later global and document edits when settings events are dropped', async () => {
        const {filePath, store} = await createDurableSettingsStore(() => undefined);
        connectMainProcessSettings(store);
        const preferences = getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        preferences.readingOrder = 'rtl';
        await flushScanCleanupPreferencesStore();
        preferences.binarization = 'sauvola';
        await flushScanCleanupPreferencesStore();
        await saveScanCleanupDocumentPreferencesInStore('A'.repeat(64), '/documents/book.pdf', {outputMode: 'grayscale'});
        const saved = JSON.parse(await readFile(filePath, 'utf8'));
        expect(saved.settings).toMatchObject({
            readingOrder: 'rtl',
            binarization: 'sauvola',
        });
        expect(saved.documentOverrides['a'.repeat(64)]?.outputMode).toBe('grayscale');
        resetScanCleanupPreferencesStore();
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        expect(getScanCleanupPreferencesStore().readingOrder).toBe('rtl');
    });

    it('rebases independently hydrated renderer stores through a second edit', async () => {
        vi.resetModules();
        const firstStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const {filePath, store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);

        const firstPreferences = firstStoreModule.getScanCleanupPreferencesStore();
        await firstStoreModule.whenScanCleanupPreferencesReady();

        vi.resetModules();
        const secondStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const secondPreferences = secondStoreModule.getScanCleanupPreferencesStore();
        await secondStoreModule.whenScanCleanupPreferencesReady();

        firstPreferences.readingOrder = 'rtl';
        await nextTick();
        await firstStoreModule.flushScanCleanupPreferencesStore();

        secondPreferences.binarization = 'sauvola';
        await nextTick();
        await secondStoreModule.flushScanCleanupPreferencesStore();
        expect(secondPreferences.readingOrder).toBe('rtl');

        secondPreferences.normalizeIllumination = false;
        await nextTick();
        await secondStoreModule.flushScanCleanupPreferencesStore();

        const durable = await createScanCleanupSettingsStore({filePath}).get();
        expect(durable.settings.readingOrder).toBe('rtl');
        expect(durable.settings.binarization).toBe('sauvola');
        expect(durable.settings.normalizeIllumination).toBe(false);
        firstStoreModule.resetScanCleanupPreferencesStore();
        secondStoreModule.resetScanCleanupPreferencesStore();

        vi.resetModules();
        const reloadedStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const reloadedPreferences = reloadedStoreModule.getScanCleanupPreferencesStore();
        await reloadedStoreModule.whenScanCleanupPreferencesReady();
        expect(reloadedPreferences.readingOrder).toBe('rtl');
        expect(reloadedPreferences.binarization).toBe('sauvola');
        expect(reloadedPreferences.normalizeIllumination).toBe(false);
        reloadedStoreModule.resetScanCleanupPreferencesStore();
    });

    it('shows a committed global edit in another renderer and in a reopened surface', async () => {
        vi.resetModules();
        const firstStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const firstPreferences = firstStoreModule.getScanCleanupPreferencesStore();
        await firstStoreModule.whenScanCleanupPreferencesReady();

        vi.resetModules();
        const secondStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const secondPreferences = secondStoreModule.getScanCleanupPreferencesStore();
        await secondStoreModule.whenScanCleanupPreferencesReady();
        const secondSettingsModule = await import('@app/modules/scan-cleanup/composables/useScanCleanupDocumentSettings');

        async function openSettingsSession(name: string, sourceSha256: string) {
            const host = document.createElement('div');
            document.body.append(host);
            let session!: ReturnType<typeof secondSettingsModule.useScanCleanupDocumentSettings>;
            const app = createApp(
                defineComponent({
                    setup() {
                        session = secondSettingsModule.useScanCleanupDocumentSettings({
                            documentLifecycleKey: computed(() => name),
                            sourceSha256: computed(() => sourceSha256),
                            legacyDocumentKey: computed(() => `/documents/${name}.pdf`),
                        });
                        return () => h('div');
                    },
                }),
            );
            app.mount(host);
            await vi.waitFor(() => expect(session.documentSettingsReady.value).toBe(true));
            return {
                session,
                close: () => {
                    app.unmount();
                    host.remove();
                },
            };
        }

        const open = await openSettingsSession('second-window', 'e'.repeat(64));
        firstPreferences.readingOrder = 'rtl';
        await nextTick();
        await firstStoreModule.flushScanCleanupPreferencesStore();

        expect(secondPreferences.readingOrder).toBe('rtl');
        expect(open.session.values.readingOrder).toBe('rtl');
        open.close();
        const reopened = await openSettingsSession('reopened', 'f'.repeat(64));
        expect(reopened.session.values.readingOrder).toBe('rtl');
        reopened.close();
        expect((await store.get()).settings.readingOrder).toBe('rtl');

        firstStoreModule.resetScanCleanupPreferencesStore();
        secondStoreModule.resetScanCleanupPreferencesStore();
    });

    it('keeps a pending global edit in one renderer when another renderer commits a different field', async () => {
        vi.resetModules();
        const firstStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const firstPreferences = firstStoreModule.getScanCleanupPreferencesStore();
        await firstStoreModule.whenScanCleanupPreferencesReady();

        vi.resetModules();
        const secondStoreModule = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const secondPreferences = secondStoreModule.getScanCleanupPreferencesStore();
        await secondStoreModule.whenScanCleanupPreferencesReady();

        firstPreferences.readingOrder = 'rtl';
        await nextTick();
        await firstStoreModule.flushScanCleanupPreferencesStore();
        expect(secondPreferences.readingOrder).toBe('rtl');

        secondPreferences.readingOrder = 'ltr';
        await nextTick();
        firstPreferences.thickness = 2;
        await nextTick();
        await firstStoreModule.flushScanCleanupPreferencesStore();
        expect(secondPreferences.readingOrder).toBe('ltr');
        expect(secondPreferences.thickness).toBe(2);

        await secondStoreModule.flushScanCleanupPreferencesStore();
        expect(firstPreferences.readingOrder).toBe('ltr');
        expect((await store.get()).settings.readingOrder).toBe('ltr');

        firstStoreModule.resetScanCleanupPreferencesStore();
        secondStoreModule.resetScanCleanupPreferencesStore();
    });

    it('keeps a revert made while an earlier global write is in flight', async () => {
        const {filePath, store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const writeSettings = capability.value.updateSettings.getMockImplementation()!;
        let releaseWrite!: () => void;
        let writeStarted!: () => void;
        const started = new Promise<void>((resolve) => {
            writeStarted = resolve;
        });
        const gate = new Promise<void>((resolve) => {
            releaseWrite = resolve;
        });
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            writeStarted();
            await gate;
            return writeSettings(request);
        });
        const preferences = getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = flushScanCleanupPreferencesStore();
        await started;
        preferences.readingOrder = 'ltr';
        await nextTick();
        releaseWrite();
        await flush;
        await flushScanCleanupPreferencesStore();

        expect(preferences.readingOrder).toBe('ltr');
        expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('ltr');
        resetScanCleanupPreferencesStore();
        expect(getScanCleanupPreferencesStore().readingOrder).toBe('ltr');
        await whenScanCleanupPreferencesReady();
        expect(getScanCleanupPreferencesStore().readingOrder).toBe('ltr');
    });

    it('keeps a newer broadcast when an older hydration reply arrives', async () => {
        vi.resetModules();
        const first = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const {store, filePath} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const firstPreferences = first.getScanCleanupPreferencesStore();
        await first.whenScanCleanupPreferencesReady();
        const older = await store.get();
        let releaseRead!: () => void;
        const gate = new Promise<void>((resolve) => {
            releaseRead = resolve;
        });
        capability.value.getSettings.mockImplementationOnce(async () => {
            await gate;
            return older;
        });
        vi.resetModules();
        const second = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const secondPreferences = second.getScanCleanupPreferencesStore();
        try {
            firstPreferences.readingOrder = 'rtl';
            await nextTick();
            await first.flushScanCleanupPreferencesStore();
            expect(secondPreferences.readingOrder).toBe('rtl');
            releaseRead();
            await second.whenScanCleanupPreferencesReady();

            expect(secondPreferences.readingOrder).toBe('rtl');
            expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('rtl');
        } finally {
            releaseRead();
            await second.whenScanCleanupPreferencesReady();
            first.resetScanCleanupPreferencesStore();
            second.resetScanCleanupPreferencesStore();
        }
    });

    it('keeps a later window commit when an older writer reply arrives', async () => {
        vi.resetModules();
        const first = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const {store, filePath} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const firstPreferences = first.getScanCleanupPreferencesStore();
        await first.whenScanCleanupPreferencesReady();
        vi.resetModules();
        const second = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        const secondPreferences = second.getScanCleanupPreferencesStore();
        await second.whenScanCleanupPreferencesReady();
        const writeSettings = capability.value.updateSettings.getMockImplementation()!;
        let releaseReply!: () => void;
        let commitStarted!: () => void;
        const committed = new Promise<void>((resolve) => {
            commitStarted = resolve;
        });
        const gate = new Promise<void>((resolve) => {
            releaseReply = resolve;
        });
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            const result = await writeSettings(request);
            commitStarted();
            await gate;
            return result;
        });
        firstPreferences.readingOrder = 'rtl';
        await nextTick();
        const flush = first.flushScanCleanupPreferencesStore();
        try {
            await committed;
            await nextTick();
            secondPreferences.readingOrder = 'ltr';
            await nextTick();
            await second.flushScanCleanupPreferencesStore();
            releaseReply();
            await flush;
            await nextTick();

            expect(firstPreferences.readingOrder).toBe('ltr');
            expect(secondPreferences.readingOrder).toBe('ltr');
            expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('ltr');
        } finally {
            releaseReply();
            await flush;
            first.resetScanCleanupPreferencesStore();
            second.resetScanCleanupPreferencesStore();
        }
    });

    it('warns when a desktop document patch has no authoritative source hash', async () => {
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const warning = vi.spyOn(BrowserLogger, 'warn');

        await saveScanCleanupDocumentPreferencesInStore(null, '/documents/book.pdf', {outputMode: 'color'});
        await Promise.resolve();

        expect(capability.value.updateSettings).not.toHaveBeenCalled();
        const message = 'Cannot access document preferences without the authoritative source SHA-256';
        expect(warning).toHaveBeenCalledWith('scan-cleanup', message, expect.any(Function));
        const payload = warning.mock.calls.find(([section, loggedMessage]) => section === 'scan-cleanup' && loggedMessage === message)?.[2];
        expect(typeof payload === 'function' ? payload() : payload).toEqual({
            action: 'persist',
            reason: 'missing-authoritative-source-sha256',
            hasLegacyDocumentKey: true,
        });
        warning.mockRestore();
    });

    it.each([
        {defaults: 'absent', pageOverrideDefaults: undefined},
        {defaults: 'explicit', pageOverrideDefaults: createScanCleanupPageOverride()},
    ])('keeps loaded document settings isolated without echoing writes with $defaults page defaults', async ({pageOverrideDefaults}) => {
        vi.useFakeTimers();
        const sourceSha256 = 'b'.repeat(64);
        const documentKey = '/documents/stored-margins.pdf';
        const stored = createDefaultScanCleanupSettingsFile();
        stored.settings.readingOrder = 'rtl';
        stored.documentOverrides[sourceSha256] = {
            ...(pageOverrideDefaults === undefined ? {} : {pageOverrideDefaults}),
            marginsMm: {
                leftMm: 12,
                topMm: 12,
                rightMm: 12,
                bottomMm: 12,
            },
            outputMode: 'color',
            overrides: {
                '1': {
                    rotationDegrees: 90,
                    layoutOverride: 'spread',
                    excluded: false,
                    manualSplit: null,
                },
            },
            lastUsedAtMs: 1,
        };
        capability.value.getSettings.mockResolvedValue(stored);
        capability.value.updateSettings.mockResolvedValue(stored);
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${documentKey}\0revision-1`),
                        legacyDocumentKey: computed(() => documentKey),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);

        await vi.advanceTimersByTimeAsync(0);
        await vi.waitFor(() => expect(settings!.values.marginsMm.topMm).toBe(12));
        await vi.advanceTimersByTimeAsync(350);

        expect(settings!.values.pageOverrideDefaults).toEqual(createScanCleanupPageOverride());
        expect(getScanCleanupPageOverrideDefaults(settings!.values.pageOverrides)).toEqual(createScanCleanupPageOverride());
        expect(getScanCleanupPreferencesStore().marginsMm).toEqual({
            leftMm: 5,
            topMm: 5,
            rightMm: 5,
            bottomMm: 5,
        });
        const updates = capability.value.updateSettings.mock.calls.map(([request]) => request);
        expect(updates.filter((request) => request.settings?.marginsMm !== undefined)).toEqual([]);
        expect(updates.filter((request) => request.document !== undefined)).toEqual([]);
        app.unmount();
        host.remove();
    });

    it.each([
        {scenario: 'loading a document writes nothing after hydration and debounce', edit: false, switchDocument: false},
        {scenario: 'one document edit writes once with the saved field', edit: true, switchDocument: false},
        {
            scenario: 'switching documents before debounce saves the pending edit under its original document',
            edit: true,
            switchDocument: true,
        },
    ])('$scenario', async ({edit, switchDocument}) => {
        const {filePath, store} = await createDurableSettingsStore();
        const hashA = 'a'.repeat(64);
        const hashB = 'b'.repeat(64);
        await store.update({document: {sourceSha256: hashA, patch: {outputMode: 'bw'}}});
        const original = await store.update({document: {sourceSha256: hashB, patch: {outputMode: 'grayscale'}}});
        connectMainProcessSettings(store);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const hydration = Promise.withResolvers<typeof original>();
        capability.value.getSettings.mockImplementationOnce(() => hydration.promise);
        const source = ref(hashA);
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => source.value),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => `/documents/${source.value}.pdf`),
                    });
                    return () => h('output', settings.values.outputMode);
                },
            }),
        );
        app.mount(host);
        try {
            expect(settings.documentSettingsReady.value).toBe(false);
            hydration.resolve(original);
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            expect(host.textContent).toBe('bw');
            vi.useFakeTimers();
            if (edit) {
                settings.editDocumentSettings([], () => {
                    settings.values.outputMode = 'color';
                });
                await nextTick();
                expect(host.textContent).toBe('color');
                expect(capability.value.updateSettings.mock.calls.filter(([request]) => request.document)).toEqual([]);
            }
            if (switchDocument) {
                source.value = hashB;
                await nextTick();
            }
            await vi.advanceTimersByTimeAsync(SCAN_CLEANUP_PREFERENCES_PERSISTENCE_DEBOUNCE_MS + 1);
            await flushScanCleanupDocumentPreferencesStore();
            vi.useRealTimers();
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            await nextTick();

            const documents = capability.value.updateSettings.mock.calls.flatMap(([request]) =>
                request.document ? [request.document] : [],
            );
            expect(documents).toEqual(
                edit
                    ? [
                          expect.objectContaining({
                              sourceSha256: hashA,
                              patch: expect.objectContaining({outputMode: 'color'}),
                          }),
                      ]
                    : [],
            );
            const saved = JSON.parse(await readFile(filePath, 'utf8')) as typeof original;
            expect(saved.documentOverrides[hashA]).toEqual(
                edit
                    ? {...original.documentOverrides[hashA], outputMode: 'color', lastUsedAtMs: expect.any(Number)}
                    : original.documentOverrides[hashA],
            );
            expect(saved.documentOverrides[hashB]).toEqual(original.documentOverrides[hashB]);
            expect(settings.documentSettingsReady.value).toBe(true);
            expect(host.textContent).toBe(switchDocument ? 'grayscale' : edit ? 'color' : 'bw');
        } finally {
            vi.useRealTimers();
            app.unmount();
            host.remove();
            await flushScanCleanupDocumentPreferencesStore();
        }
    });

    it('retains binding edits made while document hydration is pending', async () => {
        const {filePath, store} = await createDurableSettingsStore();
        const sourceSha256 = 'e'.repeat(64);
        const stored = await store.update({
            document: {
                sourceSha256,
                patch: {
                    outputMode: 'grayscale',
                    marginsMm: {
                        leftMm: 11,
                        topMm: 12,
                        rightMm: 13,
                        bottomMm: 14,
                    },
                    overrides: {
                        '1': createScanCleanupPageOverride({layoutOverride: 'spread'}),
                        '2': createScanCleanupPageOverride({rotationDegrees: 180}),
                        '3': createScanCleanupPageOverride({rotationDegrees: 270}),
                    },
                    pageOverrideDefaults: createScanCleanupPageOverride({manualSkewDegrees: 1}),
                },
            },
        });
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        let resolveSettings!: (value: ReturnType<typeof createDefaultScanCleanupSettingsFile>) => void;
        capability.value.getSettings.mockImplementationOnce(
            () =>
                new Promise((resolve) => {
                    resolveSettings = resolve;
                }),
        );
        getScanCleanupPreferencesStore();
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => 'hydration-race'),
                        sourceSha256: computed(() => sourceSha256),
                        legacyDocumentKey: computed(() => '/documents/hydration-race.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        settings!.editDocumentSettings([], () => {
            settings!.values.outputMode = 'color';
        });
        settings!.setMarginsLinked(false);
        settings!.updateMargin('topMm', 19);
        settings!.editDocumentSettings(['1', '3'], () => {
            settings!.values.pageOverrides = {'1': createScanCleanupPageOverride({rotationDegrees: 90})};
        });
        settings!.editDocumentSettings(['3'], () => {
            settings!.values.pageOverrides['3'] = createScanCleanupPageOverride({rotationDegrees: 90});
        });
        settings!.editDocumentSettings([], () => {
            settings!.values.pageOverrideDefaults!.excluded = true;
        });
        await nextTick();
        settings!.editDocumentSettings(['3'], () => {
            delete settings!.values.pageOverrides['3'];
        });
        await nextTick();
        await flushScanCleanupDocumentPreferencesStore();
        expect(capability.value.updateSettings).not.toHaveBeenCalled();
        expect(settings!.documentSettingsReady.value).toBe(false);
        resolveSettings(stored);
        await whenScanCleanupPreferencesReady();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));
        await flushScanCleanupDocumentPreferencesStore();

        expect(settings!.values.outputMode).toBe('color');
        expect(settings!.values.marginsMm).toEqual({
            leftMm: 11,
            topMm: 19,
            rightMm: 13,
            bottomMm: 14,
        });
        expect(settings!.values.pageOverrides['1']?.rotationDegrees).toBe(90);
        expect(settings!.values.pageOverrides['1']?.layoutOverride).toBe('spread');
        expect(settings!.values.pageOverrides['2']?.rotationDegrees).toBe(180);
        expect(settings!.values.pageOverrides['3']).toBeUndefined();
        expect(settings!.values.pageOverrideDefaults).toMatchObject({
            manualSkewDegrees: 1,
            excluded: true,
        });
        expect(settings!.documentSettingsReady.value).toBe(true);
        const persisted = await createScanCleanupSettingsStore({filePath}).get();
        expect(persisted.documentOverrides[sourceSha256]).toMatchObject({
            outputMode: 'color',
            marginsMm: {
                leftMm: 11,
                topMm: 19,
                rightMm: 13,
                bottomMm: 14,
            },
            overrides: {
                '1': {
                    rotationDegrees: 90,
                    layoutOverride: 'spread',
                },
                '2': {rotationDegrees: 180},
            },
            pageOverrideDefaults: {
                manualSkewDegrees: 1,
                excluded: true,
            },
        });
        expect(persisted.documentOverrides[sourceSha256]?.overrides?.['3']).toBeUndefined();
        expect(capability.value.updateSettings).toHaveBeenCalledOnce();
        app.unmount();
        host.remove();
    });

    it('shows saved global preferences in a session that opened before hydration finished', async () => {
        const {store} = await createDurableSettingsStore();
        await store.update({
            settingsPatch: {
                readingOrder: 'rtl',
                thickness: 1,
            },
        });
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        let resolveSettings!: (value: ReturnType<typeof createDefaultScanCleanupSettingsFile>) => void;
        capability.value.getSettings.mockImplementationOnce(
            () =>
                new Promise((resolve) => {
                    resolveSettings = resolve;
                }),
        );
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => 'cold-hydration'),
                        sourceSha256: computed(() => 'c'.repeat(64)),
                        legacyDocumentKey: computed(() => '/documents/cold-hydration.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        resolveSettings(await store.get());
        await whenScanCleanupPreferencesReady();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));

        expect(settings!.values.readingOrder).toBe('rtl');
        expect(settings!.values.thickness).toBe(1);
        app.unmount();
        host.remove();
    });

    it('persists a global control edited while document settings are still loading', async () => {
        const {filePath, store} = await createDurableSettingsStore();
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        let resolveSettings!: (value: ReturnType<typeof createDefaultScanCleanupSettingsFile>) => void;
        capability.value.getSettings.mockImplementationOnce(
            () =>
                new Promise((resolve) => {
                    resolveSettings = resolve;
                }),
        );
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => 'pending-global-edit'),
                        sourceSha256: computed(() => 'd'.repeat(64)),
                        legacyDocumentKey: computed(() => '/documents/pending-global-edit.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        settings!.values.thickness = 2;
        await nextTick();
        resolveSettings(await store.get());
        await whenScanCleanupPreferencesReady();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));
        await flushScanCleanupPreferencesStore();

        expect(settings!.values.thickness).toBe(2);
        expect((await createScanCleanupSettingsStore({filePath}).get()).settings.thickness).toBe(2);
        app.unmount();
        host.remove();
    });

    it('promotes edits made before source hashing to the same document record', async () => {
        const legacyDocumentKey = '/documents/source-promotion.pdf';
        const sourceSha256 = 'd'.repeat(64);
        const {filePath, store} = await createDurableSettingsStore();
        await store.update({
            document: {
                sourceSha256,
                patch: {outputMode: 'grayscale'},
            },
        });
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();

        const source = ref<string | null>(null);
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${source.value ?? legacyDocumentKey}\0revision-1`),
                        documentRevision: computed(() => 'revision-1'),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => legacyDocumentKey),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));

        settings!.editDocumentSettings([], () => {
            settings!.values.outputMode = 'color';
        });
        await nextTick();
        vi.useFakeTimers();
        await vi.advanceTimersByTimeAsync(350);
        expect(capability.value.updateSettings).not.toHaveBeenCalled();
        vi.useRealTimers();
        source.value = sourceSha256;
        await nextTick();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));
        await flushScanCleanupDocumentPreferencesStore();

        expect(settings!.values.outputMode).toBe('color');
        expect((await createScanCleanupSettingsStore({filePath}).get()).documentOverrides[sourceSha256]?.outputMode).toBe('color');
        expect(capability.value.updateSettings).toHaveBeenCalledOnce();
        app.unmount();
        host.remove();

        resetScanCleanupPreferencesStore();
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const reloaded = await loadScanCleanupDocumentSettings(sourceSha256, legacyDocumentKey);
        expect(reloaded.outputMode).toBe('color');
    });

    it('does not promote a discarded unresolved document edit after source hashing', async () => {
        const legacyDocumentKey = '/documents/discarded-before-hash.pdf';
        const sourceSha256 = 'c'.repeat(64);
        const durable = createDefaultScanCleanupSettingsFile();
        capability.value.getSettings.mockResolvedValue(structuredClone(durable));
        capability.value.updateSettings.mockResolvedValue(structuredClone(durable));
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();

        scheduleScanCleanupDocumentPreferencesInStore(null, legacyDocumentKey, {outputMode: 'color'});
        await discardScanCleanupDocumentState(legacyDocumentKey);
        await loadScanCleanupDocumentSettings(sourceSha256, legacyDocumentKey);
        await flushScanCleanupDocumentPreferencesStore();

        expect(capability.value.updateSettings).not.toHaveBeenCalledWith(expect.objectContaining({document: expect.anything()}));
    });

    it('retains unresolved queued patches through the debounce until source promotion', async () => {
        const {filePath, store} = await createDurableSettingsStore();
        const legacyDocumentKey = '/documents/queued-before-hash.pdf';
        const sourceSha256 = 'c'.repeat(64);
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        vi.useFakeTimers();
        await scheduleScanCleanupDocumentPreferencesInStore(null, legacyDocumentKey, {outputMode: 'color'});
        await vi.advanceTimersByTimeAsync(350);
        expect(capability.value.updateSettings).not.toHaveBeenCalled();
        vi.useRealTimers();
        await loadScanCleanupDocumentSettings(sourceSha256, legacyDocumentKey);
        await flushScanCleanupDocumentPreferencesStore();
        expect((await createScanCleanupSettingsStore({filePath}).get()).documentOverrides[sourceSha256]?.outputMode).toBe('color');
        expect(capability.value.updateSettings).toHaveBeenCalledOnce();
    });

    it('does not carry unresolved edits into a different document revision', async () => {
        const legacyDocumentKey = '/documents/reused-path.pdf';
        const sourceSha256 = 'e'.repeat(64);
        const durable = createDefaultScanCleanupSettingsFile();
        durable.documentOverrides[sourceSha256] = {
            outputMode: 'grayscale',
            lastUsedAtMs: 1,
        };
        capability.value.getSettings.mockResolvedValue(structuredClone(durable));
        capability.value.updateSettings.mockResolvedValue(structuredClone(durable));
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();

        const source = ref<string | null>(null);
        const revision = ref('revision-1');
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${source.value ?? legacyDocumentKey}\0${revision.value}`),
                        documentRevision: computed(() => revision.value),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => legacyDocumentKey),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));

        settings!.values.outputMode = 'color';
        await nextTick();
        revision.value = 'revision-2';
        source.value = sourceSha256;
        await nextTick();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));
        await flushScanCleanupDocumentPreferencesStore();

        expect(settings!.values.outputMode).toBe('grayscale');
        expect(capability.value.updateSettings).not.toHaveBeenCalledWith(expect.objectContaining({document: expect.anything()}));
        app.unmount();
        host.remove();
    });

    it.each(['switch', 'dispose', 'discard'] as const)('rejects stale document hydration after %s', async (action) => {
        const {filePath, store} = await createDurableSettingsStore();
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const firstHash = 'a'.repeat(64);
        const secondHash = 'b'.repeat(64);
        await store.update({
            document: {
                sourceSha256: firstHash,
                patch: {outputMode: 'grayscale'},
            },
        });
        const stored = await store.update({
            document: {
                sourceSha256: secondHash,
                patch: {outputMode: 'bw'},
            },
        });
        let resolveRead!: (value: typeof stored) => void;
        const delayedRead = new Promise<typeof stored>((resolve) => {
            resolveRead = resolve;
        });
        capability.value.getSettings.mockImplementationOnce(() => delayedRead);
        const source = ref(firstHash);
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => source.value),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => source.value),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        await nextTick();
        settings.values.outputMode = 'color';
        settings.updateMargin('topMm', 18);
        await nextTick();
        if (action === 'switch') {
            source.value = secondHash;
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
        } else if (action === 'dispose') {
            app.unmount();
        } else {
            await discardScanCleanupDocumentState(firstHash, firstHash);
        }
        vi.useFakeTimers();
        resolveRead(stored);
        await vi.advanceTimersByTimeAsync(0);
        await flushScanCleanupDocumentPreferencesStore();
        vi.useRealTimers();
        expect(settings.values.outputMode).toBe(action === 'switch' ? 'bw' : 'color');
        expect((await createScanCleanupSettingsStore({filePath}).get()).documentOverrides[firstHash]?.outputMode).toBe('grayscale');
        expect(capability.value.updateSettings).toHaveBeenCalledTimes(action === 'discard' ? 1 : 0);
        if (action !== 'dispose') {
            app.unmount();
        }
    });

    it.each(['reset', 'another view', 'an unchanged selected page edited in another view'] as const)(
        'undo preserves page overrides after %s',
        async (action) => {
            const {store} = await createDurableSettingsStore();
            connectMainProcessSettings(store);
            const sourceSha256 = 'a'.repeat(64);
            const unchangedPage = action === 'an unchanged selected page edited in another view';
            if (unchangedPage) {
                await store.update({
                    document: {
                        sourceSha256,
                        patch: {overrideEdits: {'1': createScanCleanupPageOverride({rotationDegrees: 90})}},
                    },
                });
            }
            const ledger = useWorkspaceCommandLedger();
            const active = ref(false);
            let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
            let selection!: ReturnType<typeof useScanCleanupSelection>;
            const host = document.createElement('div');
            const app = createApp(
                defineComponent({
                    setup() {
                        settings = useScanCleanupDocumentSettings({
                            documentLifecycleKey: computed(() => sourceSha256),
                            sourceSha256: computed(() => sourceSha256),
                            active: () => active.value,
                        });
                        selection = useScanCleanupSelection({
                            initialPage: 1,
                            previewTotalPages: () => 3,
                            marginsLinked: ref(true),
                            settings: settings.values,
                            editDocumentSettings: settings.editDocumentSettings,
                        });
                        return () => h('output', JSON.stringify(settings.values.pageOverrides));
                    },
                }),
            );
            app.provide(workspaceCommandSinkKey, {
                register: ledger.registerCommand,
                reset: ledger.resetSource,
                forget: ledger.forgetSourceEntries,
            });
            app.mount(host);
            try {
                await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
                if (unchangedPage) {
                    expect(settings.values.pageOverrides['1']?.rotationDegrees).toBe(90);
                }
                if (action === 'reset') {
                    selection.updatePageOverride(2, createScanCleanupPageOverride({rotationDegrees: 90}));
                }
                // Page 1 is already turned: the bulk turn changes only page 2.
                if (unchangedPage) {
                    selection.selectPage(2, 'toggle', [1, 2, 3]);
                    selection.updateScopeOverrides((current) => ({
                        ...current,
                        rotationDegrees: 90,
                    }));
                } else {
                    selection.updatePageOverride(1, createScanCleanupPageOverride({rotationDegrees: 180}));
                }
                await nextTick();
                await flushScanCleanupDocumentPreferencesStore();
                if (action === 'reset') {
                    settings.resetPageOverrides();
                } else {
                    const otherPage = unchangedPage ? '1' : '3';
                    await store.update({
                        document: {
                            sourceSha256,
                            patch: {
                                overrideEdits: {
                                    [otherPage]: createScanCleanupPageOverride(
                                        unchangedPage
                                            ? {
                                                  rotationDegrees: 90,
                                                  excluded: true,
                                              }
                                            : {rotationDegrees: 270},
                                    ),
                                },
                            },
                        },
                    });
                    active.value = true;
                    await vi.waitFor(() =>
                        expect(settings.values.pageOverrides[otherPage]?.[unchangedPage ? 'excluded' : 'rotationDegrees']).toBe(
                            unchangedPage ? true : 270,
                        ),
                    );
                }

                await ledger.undoTimeline();
                await nextTick();

                const displayed = JSON.parse(host.textContent ?? '{}');
                if (action === 'reset') {
                    expect(displayed).toEqual({});
                    expect(ledger.canUndoTimeline.value).toBe(false);
                } else if (unchangedPage) {
                    expect(displayed['1']).toMatchObject({
                        rotationDegrees: 90,
                        excluded: true,
                    });
                    expect(displayed['2']).toBeUndefined();
                } else {
                    expect(displayed['1']).toBeUndefined();
                    expect(displayed['3']?.rotationDegrees).toBe(270);
                }
            } finally {
                app.unmount();
                await flushScanCleanupDocumentPreferencesStore();
                await store.get();
            }
        },
    );

    it('undoes Apply this page to All and an All-scope edit as one step each', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const sourceSha256 = 'c'.repeat(64);
        const ledger = useWorkspaceCommandLedger();
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        let selection!: ReturnType<typeof useScanCleanupSelection>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => sourceSha256),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    selection = useScanCleanupSelection({
                        initialPage: 1,
                        previewTotalPages: () => 3,
                        marginsLinked: ref(true),
                        settings: settings.values,
                        editDocumentSettings: settings.editDocumentSettings,
                    });
                    return () =>
                        h(
                            'output',
                            JSON.stringify({
                                defaults: settings.values.pageOverrideDefaults?.rotationDegrees ?? 0,
                                pages: Object.fromEntries(
                                    Object.entries(settings.values.pageOverrides).map(([page, override]) => [
                                        page,
                                        override.rotationDegrees,
                                    ]),
                                ),
                            }),
                        );
                },
            }),
        );
        app.provide(workspaceCommandSinkKey, {
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        app.mount(host);
        const shown = async () => {
            await nextTick();
            return JSON.parse(host.textContent ?? '{}');
        };
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            selection.updatePageOverride(2, createScanCleanupPageOverride({rotationDegrees: 90}));
            selection.updatePageOverride(1, createScanCleanupPageOverride({rotationDegrees: 180}));
            const pagesEdited = {
                defaults: 0,
                pages: {
                    1: 180,
                    2: 90,
                },
            };
            expect(await shown()).toEqual(pagesEdited);

            selection.applyLeaderOverrides('all');
            const appliedToAll = {
                defaults: 180,
                pages: {},
            };
            expect(await shown()).toEqual(appliedToAll);
            await ledger.undoTimeline();
            expect(await shown(), 'undo restores the defaults and the page entries together').toEqual(pagesEdited);
            await ledger.redoTimeline();
            expect(await shown()).toEqual(appliedToAll);

            // An All-scope rotation: the defaults and the pages that have their own entry.
            selection.updatePageOverride(3, createScanCleanupPageOverride({rotationDegrees: 90}));
            selection.updateScopeOverrides((current) => ({
                ...current,
                rotationDegrees: 270,
            }));
            // Page 3 now matches the defaults, so it keeps no entry of its own.
            expect(await shown()).toEqual({
                defaults: 270,
                pages: {},
            });
            await ledger.undoTimeline();
            expect(await shown(), 'one undo restores the defaults and the page together').toEqual({
                defaults: 180,
                pages: {3: 90},
            });
        } finally {
            app.unmount();
            await flushScanCleanupDocumentPreferencesStore();
            await store.get();
        }
    });

    it('restores global placement and inherited placement in the same undo step', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const sourceSha256 = 'c'.repeat(64);
        const ledger = useWorkspaceCommandLedger();
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        let selection!: ReturnType<typeof useScanCleanupSelection>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => sourceSha256),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    selection = useScanCleanupSelection({
                        initialPage: 1,
                        previewTotalPages: () => 3,
                        marginsLinked: ref(true),
                        settings: settings.values,
                        editDocumentSettings: settings.editDocumentSettings,
                    });
                    return () =>
                        h(
                            'output',
                            JSON.stringify({
                                alignment: settings.values.pageAlignment,
                                defaults: settings.values.pageOverrideDefaults,
                                margins: settings.values.marginsMm,
                                pages: settings.values.pageOverrides,
                                effectivePlacement: resolveScanCleanupOutputPlacement(
                                    settings.values.pageAlignment,
                                    selection.currentPageOverride.value,
                                    'full',
                                ),
                            }),
                        );
                },
            }),
        );
        app.provide(workspaceCommandSinkKey, {
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        app.mount(host);
        const shown = async () => {
            await nextTick();
            return JSON.parse(host.textContent ?? '{}');
        };
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            settings.values.pageAlignment = 'center';
            const inheritedMargins = {
                leftMm: 13,
                topMm: 13,
                rightMm: 13,
                bottomMm: 13,
            };
            settings.editDocumentSettings([], () => {
                settings.values.pageOverrideDefaults = createScanCleanupPageOverride({
                    marginsMm: inheritedMargins,
                    placementOverrides: {full: 'top-left'},
                });
            });
            const original = await shown();
            selection.updateScopePlacement('top-left');
            expect((await shown()).alignment).toBe('top-left');
            await ledger.undoTimeline();
            expect(await shown()).toEqual(original);
            await ledger.redoTimeline();
            expect((await shown()).alignment).toBe('top-left');
            await ledger.undoTimeline();
            selection.updatePageOverride(2, createScanCleanupPageOverride({rotationDegrees: 90}));
            const beforeSparseEdit = await shown();
            selection.updateScopePlacement('top-left');
            settings.values.pageOverrides['3'] = createScanCleanupPageOverride({rotationDegrees: 270});
            await ledger.undoTimeline();
            const undone = await shown();
            expect(undone.alignment).toBe(beforeSparseEdit.alignment);
            expect(undone.defaults).toEqual(beforeSparseEdit.defaults);
            expect(undone.effectivePlacement).toBe('top-left');
            expect(undone.pages['2'].rotationDegrees).toBe(90);
            expect(undone.pages['3'].rotationDegrees).toBe(270);
            await ledger.redoTimeline();
            expect((await shown()).alignment).toBe('top-left');
            expect((await shown()).pages['3'].rotationDegrees).toBe(270);
        } finally {
            await nextTick();
            app.unmount();
            await flushScanCleanupPreferencesStore();
            await flushScanCleanupDocumentPreferencesStore();
            await store.get();
        }
    });

    it('undoes All-scope layout changes and margin relinking as one step each', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const sourceSha256 = 'd'.repeat(64);
        const ledger = useWorkspaceCommandLedger();
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        let selection!: ReturnType<typeof useScanCleanupSelection>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => sourceSha256),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    selection = useScanCleanupSelection({
                        initialPage: 1,
                        previewTotalPages: () => 3,
                        marginsLinked: settings.marginsLinked,
                        settings: settings.values,
                        editDocumentSettings: settings.editDocumentSettings,
                        updateDocumentMargin: settings.updateMargin,
                        setDocumentMarginsLinked: settings.setMarginsLinked,
                    });
                    return () =>
                        h(
                            'output',
                            JSON.stringify({
                                layoutMode: settings.values.layoutMode,
                                margins: settings.values.marginsMm,
                                marginsLinked: settings.marginsLinked.value,
                                defaults: settings.values.pageOverrideDefaults,
                                pages: settings.values.pageOverrides,
                            }),
                        );
                },
            }),
        );
        app.provide(workspaceCommandSinkKey, {
            register: ledger.registerCommand,
            reset: ledger.resetSource,
            forget: ledger.forgetSourceEntries,
        });
        app.mount(host);
        const shown = async () => {
            await nextTick();
            return JSON.parse(host.textContent ?? '{}');
        };
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            selection.updatePageOverride(1, createScanCleanupPageOverride({layoutOverride: 'single'}));
            const beforeLayout = await shown();
            selection.updateScopeLayout('force-single');
            expect((await shown()).layoutMode).toBe('force-single');
            expect((await shown()).pages['1']).toBeUndefined();
            selection.updateScopeLayout('force-two-page');
            expect((await shown()).layoutMode).toBe('force-two-page');
            await ledger.undoTimeline();
            expect((await shown()).layoutMode).toBe('force-single');
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforeLayout);
            await ledger.redoTimeline();
            expect((await shown()).layoutMode).toBe('force-single');
            await ledger.redoTimeline();
            expect((await shown()).layoutMode).toBe('force-two-page');
            await ledger.undoTimeline();
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforeLayout);

            // If another document changes the shared layoutMode after this
            // command (even back to the prior value), undo and redo here must
            // restore this document's overrides without clobbering it.
            selection.updateScopeLayout('force-single');
            settings.values.layoutMode = 'auto';
            await ledger.undoTimeline();
            expect((await shown()).layoutMode).toBe('auto');
            expect((await shown()).pages['1']?.layoutOverride).toBe('single');
            await ledger.redoTimeline();
            expect((await shown()).layoutMode).toBe('auto');
            expect((await shown()).pages['1']).toBeUndefined();
            await ledger.undoTimeline();

            // Unlinking equal margins and editing one side keeps linking off on
            // undo; relinking with inherited defaults restores both defaults
            // and the unlinked state on undo.
            const inheritedMargins = {
                leftMm: 11,
                topMm: 11,
                rightMm: 11,
                bottomMm: 11,
            };
            settings.editDocumentSettings([], () => {
                settings.values.pageOverrideDefaults = createScanCleanupPageOverride({marginsMm: inheritedMargins});
            });
            selection.setMarginsLinked(false);
            expect((await shown()).defaults.marginsMm).toEqual(inheritedMargins);
            const beforeRelinkEqual = await shown();
            selection.setMarginsLinked(true);
            expect((await shown()).marginsLinked).toBe(true);
            expect((await shown()).defaults.marginsMm).toBeUndefined();
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforeRelinkEqual);

            selection.updateScopeMargins('topMm', 9);
            const beforeLeftEdit = await shown();
            selection.updateScopeMargins('leftMm', 4);
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforeLeftEdit);
            expect((await shown()).marginsLinked).toBe(false);

            selection.updateScopeMargins('leftMm', 4);
            const beforeRelink = await shown();
            selection.setMarginsLinked(true);
            expect((await shown()).margins).toEqual({
                leftMm: 9,
                topMm: 9,
                rightMm: 9,
                bottomMm: 9,
            });
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforeRelink);

            // Page-scope relinking restores both unequal margins and the
            // unlinked switch on undo.
            selection.setSettingsTab('pages');
            selection.setMarginsLinked(false);
            selection.updateScopeMargins('topMm', 12);
            selection.updateScopeMargins('leftMm', 6);
            const beforePageRelink = await shown();
            selection.setMarginsLinked(true);
            expect((await shown()).marginsLinked).toBe(true);
            expect((await shown()).pages['1']?.marginsMm).toEqual({
                leftMm: 12,
                topMm: 12,
                rightMm: 12,
                bottomMm: 12,
            });
            await ledger.undoTimeline();
            expect(await shown()).toEqual(beforePageRelink);
        } finally {
            await nextTick();
            app.unmount();
            await flushScanCleanupPreferencesStore();
            await flushScanCleanupDocumentPreferencesStore();
            await store.get();
        }
    });

    it('refreshes another view’s saved settings after a durable reset', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const sourceSha256 = 'b'.repeat(64);
        const active = ref(false);
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => sourceSha256),
                        sourceSha256: computed(() => sourceSha256),
                        active: () => active.value,
                    });
                    return () => h('output', JSON.stringify(settings.values.pageOverrides));
                },
            }),
        );
        app.mount(host);
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            settings.resetPageOverrides();
            await flushScanCleanupDocumentPreferencesStore();
            settings.values.pageOverrides['3'] = createScanCleanupPageOverride({rotationDegrees: 180});
            await nextTick();
            await store.update({
                document: {
                    sourceSha256,
                    patch: {
                        overrideEdits: {'2': createScanCleanupPageOverride({rotationDegrees: 90})},
                        outputMode: 'bw',
                    },
                },
            });
            active.value = true;
            await vi.waitFor(() =>
                expect(JSON.parse(host.textContent ?? '{}')).toMatchObject({
                    '2': {rotationDegrees: 90},
                    '3': {rotationDegrees: 180},
                }),
            );
            expect(settings.values.outputMode).toBe('bw');
        } finally {
            app.unmount();
            await flushScanCleanupDocumentPreferencesStore();
        }
    });

    it('takes the document-wide settings another view saved when it comes on screen, keeping its own edit', async () => {
        const {store} = await createDurableSettingsStore();
        connectMainProcessSettings(store);
        const sourceSha256 = 'b'.repeat(64);
        const active = ref(false);
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => sourceSha256),
                        sourceSha256: computed(() => sourceSha256),
                        active: () => active.value,
                    });
                    return () =>
                        h(
                            'output',
                            JSON.stringify({
                                outputMode: settings.values.outputMode,
                                marginsMm: settings.values.marginsMm,
                                defaultRotation: settings.values.pageOverrideDefaults?.rotationDegrees,
                            }),
                        );
                },
            }),
        );
        app.mount(host);
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            settings.editDocumentSettings([], () => {
                settings.values.outputMode = 'grayscale';
            });
            const savedMargins = {
                leftMm: 11,
                topMm: 12,
                rightMm: 13,
                bottomMm: 14,
            };
            await store.update({
                document: {
                    sourceSha256,
                    patch: {
                        outputMode: 'bw',
                        marginsMm: savedMargins,
                        pageOverrideDefaults: createScanCleanupPageOverride({rotationDegrees: 90}),
                    },
                },
            });

            active.value = true;

            await vi.waitFor(() =>
                expect(JSON.parse(host.textContent ?? '{}')).toEqual({
                    outputMode: 'grayscale',
                    marginsMm: savedMargins,
                    defaultRotation: 90,
                }),
            );
            await flushScanCleanupDocumentPreferencesStore();
            expect((await store.get()).documentOverrides[sourceSha256]).toMatchObject({
                outputMode: 'grayscale',
                marginsMm: savedMargins,
                pageOverrideDefaults: {rotationDegrees: 90},
            });
        } finally {
            app.unmount();
            await flushScanCleanupDocumentPreferencesStore();
            await store.get();
        }
    });

    it('keeps cleanup settings unavailable when document hydration fails', async () => {
        const failure = new Error('document settings unavailable');
        capability.value.getSettings.mockResolvedValueOnce(createDefaultScanCleanupSettingsFile()).mockRejectedValueOnce(failure);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();

        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => 'failed-hydration'),
                        sourceSha256: computed(() => 'f'.repeat(64)),
                        legacyDocumentKey: computed(() => '/documents/failed-hydration.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);

        await vi.waitFor(() => expect(settings!.loadingDocument.value).toBe(false));

        expect(settings!.documentSettingsReady.value).toBe(false);
        expect(settings!.values.outputMode).toBe(DEFAULT_SCAN_CLEANUP_DOCUMENT_OUTPUT_MODE);
        app.unmount();
        host.remove();
    });

    it.each(['initial', 'document'] as const)(
        'retries failed %s hydration without persisting defaults and retains edits during the recovered write',
        async (stage) => {
            const {filePath, store} = await createDurableSettingsStore();
            const sourceSha256 = 'f'.repeat(64);
            if (stage === 'document') {
                capability.value.getSettings.mockImplementation(store.get);
                getScanCleanupPreferencesStore();
                await whenScanCleanupPreferencesReady();
            }
            await store.update({
                document: {
                    sourceSha256,
                    patch: {
                        marginsMm: {
                            leftMm: 21,
                            topMm: 22,
                            rightMm: 23,
                            bottomMm: 24,
                        },
                        outputMode: 'grayscale',
                        overrides: {'2': createScanCleanupPageOverride({rotationDegrees: 180})},
                    },
                },
            });
            const originalBytes = await readFile(filePath, 'utf8');
            let rejectRead!: (error: Error) => void;
            capability.value.getSettings.mockImplementationOnce(
                () =>
                    new Promise((_resolve, reject) => {
                        rejectRead = reject;
                    }),
            );
            let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
            const host = document.createElement('div');
            const app = createApp(
                defineComponent({
                    setup() {
                        settings = useScanCleanupDocumentSettings({
                            documentLifecycleKey: computed(() => 'retry-hydration'),
                            sourceSha256: computed(() => sourceSha256),
                        });
                        return () => h('div');
                    },
                }),
            );
            app.mount(host);
            await vi.waitFor(() => expect(capability.value.getSettings).toHaveBeenCalledTimes(stage === 'initial' ? 1 : 2));
            settings.setMarginsLinked(true);
            settings.updateMargin('topMm', 17);
            settings.editDocumentSettings([], () => {
                settings.values.outputMode = 'color';
            });
            settings.resetPageOverrides();
            rejectRead(new Error('read failed'));
            await vi.waitFor(() => expect(settings.documentSettingsLoadFailure.value).not.toBeNull());
            await flushScanCleanupDocumentPreferencesStore();
            expect(settings.documentSettingsReady.value).toBe(false);
            expect(settings.values.marginsMm.topMm).toBe(17);
            expect(capability.value.updateSettings).not.toHaveBeenCalled();
            expect(await readFile(filePath, 'utf8')).toBe(originalBytes);

            capability.value.getSettings.mockImplementation(store.get);
            let releaseWrite!: () => void;
            const writeGate = new Promise<void>((resolve) => {
                releaseWrite = resolve;
            });
            capability.value.updateSettings
                .mockImplementationOnce(async (request) => {
                    await writeGate;
                    return store.update(request);
                })
                .mockImplementation(store.update);
            settings.documentSettingsLoadFailure.value?.actions?.[0]?.onClick();
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            expect(settings.documentSettingsLoadFailure.value).toBeNull();
            const firstFlush = flushScanCleanupDocumentPreferencesStore();
            await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledOnce());
            settings.editDocumentSettings([], () => {
                settings.values.outputMode = 'bw';
            });
            settings.editDocumentSettings(['3'], () => {
                settings.values.pageOverrides['3'] = createScanCleanupPageOverride({manualSkewDegrees: 2});
            });
            settings.editDocumentSettings(['3'], () => {
                delete settings.values.pageOverrides['3'];
            });
            releaseWrite();
            await firstFlush;
            await flushScanCleanupDocumentPreferencesStore();
            const reloaded = await createScanCleanupSettingsStore({filePath}).get();
            expect(reloaded.documentOverrides[sourceSha256]).toMatchObject({
                outputMode: 'bw',
                marginsMm: {
                    leftMm: 17,
                    topMm: 17,
                    rightMm: 17,
                    bottomMm: 17,
                },
            });
            expect(reloaded.documentOverrides[sourceSha256]?.overrides ?? {}).toEqual({});
            expect(settings.values.outputMode).toBe('bw');
            app.unmount();
        },
    );

    it('clears the legacy storage the file-backed store adopted at hydration', async () => {
        const {store} = await createDurableSettingsStore();
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        const legacyOverrides = JSON.stringify({
            '/documents/legacy.pdf': {
                updatedAt: Date.now(),
                outputMode: 'color',
            },
        });
        localStorage.setItem('evb.scanCleanup.settings.v1', JSON.stringify({readingOrder: 'rtl'}));
        localStorage.setItem('evb.scanCleanup.documentOverrides.v1', legacyOverrides);
        getScanCleanupPreferencesStore({
            sourceSha256: 'd'.repeat(64),
            legacyDocumentKey: '/documents/legacy.pdf',
        });

        await whenScanCleanupPreferencesReady();

        expect(capability.value.getSettings.mock.calls[0]?.[0]).toMatchObject({
            legacyStorage: {
                settingsRaw: JSON.stringify({readingOrder: 'rtl'}),
                documentOverridesRaw: legacyOverrides,
            },
        });
        expect(localStorage.getItem('evb.scanCleanup.settings.v1')).toBeNull();
        expect(localStorage.getItem('evb.scanCleanup.documentOverrides.v1')).toBeNull();
        expect((await store.get()).documentOverrides['d'.repeat(64)]?.outputMode).toBe('color');

        await loadScanCleanupDocumentSettings('e'.repeat(64), '/documents/next.pdf');

        expect(capability.value.getSettings).toHaveBeenCalledTimes(2);
        expect(capability.value.getSettings.mock.calls[1]?.[0]).not.toHaveProperty('legacyStorage');
    });

    // Settings saved before the file-backed store are keyed by document path.
    // Scan cleanup opens before the document's hash is known, and hydrating
    // then used to delete every legacy entry the file could not yet map.
    it('keeps a path-keyed legacy entry until its document hash is known', async () => {
        const {store} = await createDurableSettingsStore();
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        const legacyDocumentKey = '/documents/legacy-before-hash.pdf';
        const sourceSha256 = 'a'.repeat(64);
        localStorage.setItem(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                [legacyDocumentKey]: {
                    updatedAt: Date.now(),
                    outputMode: 'color',
                    marginsMm: {
                        leftMm: 12,
                        topMm: 12,
                        rightMm: 12,
                        bottomMm: 12,
                    },
                    overrides: {'1': createScanCleanupPageOverride({layoutOverride: 'spread'})},
                },
            }),
        );
        getScanCleanupPreferencesStore({
            sourceSha256: null,
            legacyDocumentKey,
        });
        await whenScanCleanupPreferencesReady();

        expect(localStorage.getItem('evb.scanCleanup.documentOverrides.v1')).not.toBeNull();

        const restored = await loadScanCleanupDocumentSettings(sourceSha256, legacyDocumentKey);

        expect(restored.marginsMm?.topMm).toBe(12);
        expect(restored.outputMode).toBe('color');
        expect(restored.overrides['1']?.layoutOverride).toBe('spread');
        expect((await store.get()).documentOverrides[sourceSha256]?.marginsMm?.topMm).toBe(12);
        expect(localStorage.getItem('evb.scanCleanup.documentOverrides.v1')).toBeNull();
    });

    // Desktop document settings are keyed by the source hash, which Scan
    // cleanup acquires as it opens. Loading before it arrives used to present
    // defaults as the document's settings and log a missing-hash warning.
    it('waits for the document hash instead of presenting defaults as loaded', async () => {
        const {store} = await createDurableSettingsStore();
        const sourceSha256 = 'b'.repeat(64);
        const legacyDocumentKey = '/documents/hash-pending.pdf';
        await store.update({
            document: {
                sourceSha256,
                patch: {
                    marginsMm: {
                        leftMm: 12,
                        topMm: 12,
                        rightMm: 12,
                        bottomMm: 12,
                    },
                },
            },
        });
        capability.value.getSettings.mockImplementation(store.get);
        capability.value.updateSettings.mockImplementation(store.update);
        const warn = vi.spyOn(BrowserLogger, 'warn');
        const identityState = ref<TScanCleanupSourceIdentityState>('pending');
        const source = ref<string | null>(null);
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${source.value ?? legacyDocumentKey}\u0000revision-1`),
                        documentRevision: computed(() => 'revision-1'),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => legacyDocumentKey),
                    });
                    return () => h('div');
                },
            }),
        );
        app.provide(scanCleanupSourceIdentityKey, {
            state: identityState,
            retry: () => undefined,
        });
        app.mount(host);
        try {
            await whenScanCleanupPreferencesReady();
            await nextTick();

            expect(settings.documentSettingsReady.value).toBe(false);
            expect(warn).not.toHaveBeenCalledWith(
                'scan-cleanup',
                expect.stringContaining('authoritative source SHA-256'),
                expect.anything(),
            );

            source.value = sourceSha256;
            identityState.value = 'ready';

            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            expect(settings.values.marginsMm.topMm).toBe(12);
        } finally {
            app.unmount();
            host.remove();
        }
    });

    // A revision change resets the hash to pending. An edit made while the
    // new hash is read must survive it, not be overwritten by stored settings.
    it('keeps an edit made while a revised document is re-hashed', async () => {
        const firstSha256 = 'a'.repeat(64);
        const revisedSha256 = 'b'.repeat(64);
        const remote = createDefaultScanCleanupSettingsFile();
        remote.documentOverrides[firstSha256] = {
            outputMode: 'bw',
            lastUsedAtMs: Date.now(),
        };
        remote.documentOverrides[revisedSha256] = {
            outputMode: 'grayscale',
            lastUsedAtMs: Date.now(),
        };
        capability.value.getSettings.mockResolvedValue(remote);
        const source = ref<string | null>(firstSha256);
        const revision = ref('revision-1');
        const identityState = ref<TScanCleanupSourceIdentityState>('ready');
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${source.value ?? '/documents/book.pdf'}\u0000${revision.value}`),
                        documentRevision: computed(() => revision.value),
                        sourceSha256: computed(() => source.value),
                        legacyDocumentKey: computed(() => '/documents/book.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.provide(scanCleanupSourceIdentityKey, {
            state: identityState,
            retry: () => undefined,
        });
        app.mount(host);
        try {
            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            revision.value = 'revision-2';
            source.value = null;
            identityState.value = 'pending';
            await nextTick();
            expect(settings.documentSettingsReady.value).toBe(false);

            settings.editDocumentSettings([], () => {
                settings.values.outputMode = 'color';
            });
            await nextTick();
            source.value = revisedSha256;
            identityState.value = 'ready';

            await vi.waitFor(() => expect(settings.documentSettingsReady.value).toBe(true));
            expect(settings.values.outputMode).toBe('color');
        } finally {
            app.unmount();
            host.remove();
        }
    });

    // Opening a second document while the first hydration is in flight must not
    // make the first read decide what the second document's entry migrated to.
    it("keeps another document's legacy entry when a hydration in flight did not adopt it", async () => {
        const {store} = await createDurableSettingsStore();
        const otherSha256 = 'b'.repeat(64);
        await store.update({
            document: {
                sourceSha256: otherSha256,
                patch: {outputMode: 'grayscale'},
            },
        });
        localStorage.setItem(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                '/documents/other.pdf': {
                    updatedAt: Date.now() + 1_000,
                    outputMode: 'color',
                },
            }),
        );
        let releaseRead!: () => void;
        capability.value.getSettings.mockImplementation(async (request) => {
            const result = await store.get(request);
            await new Promise<void>((resolve) => {
                releaseRead = resolve;
            });
            return result;
        });
        getScanCleanupPreferencesStore({
            sourceSha256: 'a'.repeat(64),
            legacyDocumentKey: '/documents/first.pdf',
        });
        await vi.waitFor(() => expect(releaseRead).toBeDefined());
        getScanCleanupPreferencesStore({
            sourceSha256: otherSha256,
            legacyDocumentKey: '/documents/other.pdf',
        });
        releaseRead();
        await whenScanCleanupPreferencesReady();

        expect(localStorage.getItem('evb.scanCleanup.documentOverrides.v1')).toContain('/documents/other.pdf');
    });

    it('reports a document hash that could not be read, with a retry', async () => {
        const identityState = ref<TScanCleanupSourceIdentityState>('pending');
        const retry = vi.fn(() => {
            identityState.value = 'pending';
        });
        let settings!: ReturnType<typeof useScanCleanupDocumentSettings>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => '/documents/unreadable.pdf\u0000revision-1'),
                        documentRevision: computed(() => 'revision-1'),
                        sourceSha256: computed(() => null),
                        legacyDocumentKey: computed(() => '/documents/unreadable.pdf'),
                    });
                    return () => h('div');
                },
            }),
        );
        app.provide(scanCleanupSourceIdentityKey, {
            state: identityState,
            retry,
        });
        app.mount(host);
        try {
            identityState.value = 'failed';
            await vi.waitFor(() => expect(settings.documentSettingsLoadFailure.value).not.toBeNull());
            expect(settings.documentSettingsReady.value).toBe(false);

            settings.documentSettingsLoadFailure.value?.actions?.[0]?.onClick();

            expect(retry).toHaveBeenCalledOnce();
            await vi.waitFor(() => expect(settings.documentSettingsLoadFailure.value).toBeNull());
        } finally {
            app.unmount();
            host.remove();
        }
    });

    it('rebases a later global edit without replaying an acknowledged field', async () => {
        const durable = createDefaultScanCleanupSettingsFile();
        capability.value.getSettings.mockImplementation(async () => structuredClone(durable));
        capability.value.updateSettings.mockImplementation(async (request) => {
            if ('settingsPatch' in request) {
                Object.assign(durable.settings, request.settingsPatch);
                broadcastSettings({
                    settings: structuredClone(durable.settings),
                    requestId: request.requestId,
                });
            }
            return structuredClone(durable);
        });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const preferences = getScanCleanupPreferencesStore();
        preferences.readingOrder = 'rtl';
        await nextTick();
        await flushScanCleanupPreferencesStore();
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(1));

        await loadScanCleanupDocumentSettings('a'.repeat(64), '/documents/rebased.pdf');
        preferences.binarization = 'sauvola';
        await nextTick();
        await flushScanCleanupPreferencesStore();

        expect(capability.value.updateSettings.mock.calls.map(([request]) => request)).toEqual([
            {
                settingsPatch: {readingOrder: 'rtl'},
                requestId: expect.any(String),
            },
            {
                settingsPatch: {binarization: 'sauvola'},
                requestId: expect.any(String),
            },
        ]);
        expect(durable.settings.readingOrder).toBe('rtl');
        expect(durable.settings.binarization).toBe('sauvola');
    });

    it('waits for a global edit admitted during the close flush', async () => {
        const durable = createDefaultScanCleanupSettingsFile();
        capability.value.getSettings.mockImplementation(async () => structuredClone(durable));
        let releaseFirst!: () => void;
        const firstWrite = new Promise<void>((resolve) => {
            releaseFirst = resolve;
        });
        capability.value.updateSettings.mockImplementation(async (request) => {
            if ('settingsPatch' in request) {
                if (capability.value.updateSettings.mock.calls.length === 1) {
                    await firstWrite;
                }
                Object.assign(durable.settings, request.settingsPatch);
                broadcastSettings({
                    settings: structuredClone(durable.settings),
                    requestId: request.requestId,
                });
            }
            return structuredClone(durable);
        });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const preferences = getScanCleanupPreferencesStore();
        preferences.readingOrder = 'rtl';
        await nextTick();
        const firstFlush = flushScanCleanupPreferencesStore();
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(1));

        const closeFlush = flushScanCleanupPreferencesStore();
        preferences.binarization = 'sauvola';
        await nextTick();
        releaseFirst();

        await closeFlush;

        expect(capability.value.updateSettings).toHaveBeenCalledTimes(2);
        expect(durable.settings.readingOrder).toBe('rtl');
        expect(durable.settings.binarization).toBe('sauvola');
        await firstFlush;
    });

    it('waits for global settings hydration before the close flush', async () => {
        const durable = createDefaultScanCleanupSettingsFile();
        let resolveHydration!: (value: ReturnType<typeof createDefaultScanCleanupSettingsFile>) => void;
        capability.value.getSettings.mockImplementationOnce(
            () =>
                new Promise((resolve) => {
                    resolveHydration = resolve;
                }),
        );
        capability.value.updateSettings.mockImplementation(async (request) => {
            if ('settingsPatch' in request) {
                Object.assign(durable.settings, request.settingsPatch);
                broadcastSettings({
                    settings: structuredClone(durable.settings),
                    requestId: request.requestId,
                });
            }
            return structuredClone(durable);
        });
        getScanCleanupPreferencesStore();
        const preferences = getScanCleanupPreferencesStore();
        preferences.binarization = 'sauvola';
        await nextTick();

        const closeFlush = flushScanCleanupPreferencesStore();
        await Promise.resolve();
        expect(capability.value.updateSettings).not.toHaveBeenCalled();

        resolveHydration(structuredClone(durable));
        await closeFlush;

        expect(capability.value.updateSettings).toHaveBeenCalledWith({
            settingsPatch: {binarization: 'sauvola'},
            requestId: expect.any(String),
        });
        expect(durable.settings.binarization).toBe('sauvola');
    });

    it('waits for a document edit admitted during the close flush', async () => {
        const durable = createDefaultScanCleanupSettingsFile();
        const sourceSha256 = 'a'.repeat(64);
        const legacyDocumentKey = '/documents/close-flush.pdf';
        let releaseFirst!: () => void;
        const firstWrite = new Promise<void>((resolve) => {
            releaseFirst = resolve;
        });
        capability.value.updateSettings.mockImplementation(async (request) => {
            if ('document' in request) {
                if (capability.value.updateSettings.mock.calls.length === 1) {
                    await firstWrite;
                }
                const document = request.document;
                const entry = durable.documentOverrides[document.sourceSha256] ?? {lastUsedAtMs: 0};
                Object.assign(entry, document.patch);
                durable.documentOverrides[document.sourceSha256] = entry;
            }
            return structuredClone(durable);
        });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();

        const firstWritePromise = saveScanCleanupDocumentPreferencesInStore(sourceSha256, legacyDocumentKey, {outputMode: 'color'});
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(1));
        const closeFlush = flushScanCleanupDocumentPreferencesStore();
        const finalWritePromise = saveScanCleanupDocumentPreferencesInStore(sourceSha256, legacyDocumentKey, {
            marginsMm: {
                topMm: 12,
                rightMm: 12,
                bottomMm: 12,
                leftMm: 12,
            },
        });
        releaseFirst();

        await closeFlush;

        expect(capability.value.updateSettings).toHaveBeenCalledTimes(2);
        expect(durable.documentOverrides[sourceSha256]?.outputMode).toBe('color');
        expect(durable.documentOverrides[sourceSha256]?.marginsMm).toEqual({
            topMm: 12,
            rightMm: 12,
            bottomMm: 12,
            leftMm: 12,
        });
        await Promise.all([firstWritePromise, finalWritePromise]);
    });

    it('keeps a failed global write pending and retries it without another edit', async () => {
        vi.useFakeTimers();
        const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
        const failure = new Error('quota exceeded');
        capability.value.updateSettings.mockRejectedValueOnce(failure);
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const preferences = getScanCleanupPreferencesStore();
        preferences.readingOrder = 'rtl';
        await nextTick();
        await expect(flushScanCleanupPreferencesStore()).rejects.toThrow('quota exceeded');
        await Promise.resolve();
        expect(capability.value.updateSettings).toHaveBeenCalledTimes(1);

        await vi.advanceTimersByTimeAsync(1_000);
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(2));
        consoleError.mockRestore();
    });

    it('explicitly retries a settled global failure with a fresh write promise', async () => {
        capability.value.updateSettings.mockRejectedValueOnce(new Error('temporary failure'));
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const preferences = getScanCleanupPreferencesStore();
        preferences.readingOrder = 'rtl';
        await nextTick();
        await expect(flushScanCleanupPreferencesStore()).rejects.toThrow('temporary failure');
        await retryScanCleanupPreferences();
        expect(capability.value.updateSettings).toHaveBeenCalledTimes(2);
        expect(capability.value.updateSettings).toHaveBeenLastCalledWith({
            settingsPatch: {readingOrder: 'rtl'},
            requestId: expect.any(String),
        });
    });

    it('drains failed document A after document B succeeds', async () => {
        vi.useFakeTimers();
        const sourceA = 'a'.repeat(64);
        const sourceB = 'b'.repeat(64);
        const durable = createDefaultScanCleanupSettingsFile();
        capability.value.updateSettings.mockRejectedValueOnce(new Error('temporary A failure')).mockImplementation(async (request) => {
            const document = request.document;
            const entry = durable.documentOverrides[document.sourceSha256] ?? {lastUsedAtMs: 0};
            Object.assign(entry, document.patch);
            durable.documentOverrides[document.sourceSha256] = entry;
            return structuredClone(durable);
        });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        await expect(saveScanCleanupDocumentPreferencesInStore(sourceA, '/a.pdf', {outputMode: 'color'})).rejects.toThrow(
            'temporary A failure',
        );
        await saveScanCleanupDocumentPreferencesInStore(sourceB, '/b.pdf', {outputMode: 'grayscale'});
        await vi.advanceTimersByTimeAsync(1_000);
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(3));

        expect(durable.documentOverrides[sourceA]?.outputMode).toBe('color');
        expect(durable.documentOverrides[sourceB]?.outputMode).toBe('grayscale');
    });

    it('does not retry a document that is already waiting in the write queue', async () => {
        vi.useFakeTimers();
        const sourceA = 'a'.repeat(64);
        const sourceB = 'b'.repeat(64);
        const durable = createDefaultScanCleanupSettingsFile();
        let releaseB!: (value: ReturnType<typeof createDefaultScanCleanupSettingsFile>) => void;
        capability.value.updateSettings
            .mockRejectedValueOnce(new Error('temporary A failure'))
            .mockImplementationOnce(
                (request) =>
                    new Promise((resolve) => {
                        releaseB = () => {
                            if (request.document) {
                                const entry = durable.documentOverrides[request.document.sourceSha256] ?? {lastUsedAtMs: 0};
                                Object.assign(entry, request.document.patch);
                                durable.documentOverrides[request.document.sourceSha256] = entry;
                            }
                            resolve(structuredClone(durable));
                        };
                    }),
            )
            .mockImplementation(async (request) => {
                if (request.document) {
                    const entry = durable.documentOverrides[request.document.sourceSha256] ?? {lastUsedAtMs: 0};
                    Object.assign(entry, request.document.patch);
                    durable.documentOverrides[request.document.sourceSha256] = entry;
                }
                return structuredClone(durable);
            });
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        await expect(saveScanCleanupDocumentPreferencesInStore(sourceA, '/a.pdf', {outputMode: 'color'})).rejects.toThrow(
            'temporary A failure',
        );
        const bWrite = saveScanCleanupDocumentPreferencesInStore(sourceB, '/b.pdf', {outputMode: 'grayscale'});
        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalledTimes(2));

        await vi.advanceTimersByTimeAsync(1_000);
        expect(capability.value.updateSettings.mock.calls.filter(([request]) => request.document?.sourceSha256 === sourceB)).toHaveLength(
            1,
        );

        releaseB(structuredClone(durable));
        await bWrite;
        await vi.runAllTimersAsync();
        await vi.waitFor(() =>
            expect(
                capability.value.updateSettings.mock.calls.filter(([request]) => request.document?.sourceSha256 === sourceA),
            ).toHaveLength(2),
        );
        expect(capability.value.updateSettings.mock.calls.filter(([request]) => request.document?.sourceSha256 === sourceB)).toHaveLength(
            1,
        );
    });

    it('does not reset a failed document retry budget when another document saves', async () => {
        vi.useFakeTimers();
        getScanCleanupPreferencesStore();
        await whenScanCleanupPreferencesReady();
        const firstHash = 'a'.repeat(64);
        const secondHash = 'b'.repeat(64);
        let fail = true;
        let attempts = 0;
        capability.value.updateSettings.mockImplementation(async (request) => {
            if (request.document?.sourceSha256 === firstHash) {
                attempts += 1;
                if (fail) {
                    throw new Error('storage unavailable');
                }
            }
            return createDefaultScanCleanupSettingsFile();
        });
        await expect(saveScanCleanupDocumentPreferencesInStore(firstHash, 'A', {outputMode: 'color'})).rejects.toThrow(
            'storage unavailable',
        );
        for (const delay of [1000, 2000, 4000, 8000, 16000]) {
            await saveScanCleanupDocumentPreferencesInStore(secondHash, 'B', {outputMode: 'bw'});
            await vi.advanceTimersByTimeAsync(delay);
        }
        expect(attempts).toBe(6);
        await vi.advanceTimersByTimeAsync(30000);
        expect(attempts).toBe(6);
        fail = false;
        await flushScanCleanupDocumentPreferencesStore();
        expect(attempts).toBe(7);
    });

    it('retains an edit made while initial file-backed hydration is unavailable', async () => {
        const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
        const remote = createDefaultScanCleanupSettingsFile();
        remote.settings.readingOrder = 'ltr';
        capability.value.getSettings.mockRejectedValueOnce(new Error('temporary read failure')).mockResolvedValueOnce(remote);
        getScanCleanupPreferencesStore();
        await expect(whenScanCleanupPreferencesReady()).rejects.toThrow('temporary read failure');

        const preferences = getScanCleanupPreferencesStore();
        preferences.readingOrder = 'rtl';
        await retryScanCleanupPreferences();

        await vi.waitFor(() =>
            expect(capability.value.updateSettings).toHaveBeenCalledWith({
                settingsPatch: {readingOrder: 'rtl'},
                requestId: expect.any(String),
            }),
        );
        consoleError.mockRestore();
    });

    it('does not flush a debounced override patch after document discard', async () => {
        const sourceSha256 = 'c'.repeat(64);
        const documentKey = '/documents/discard-after-edit.pdf';
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${documentKey}\0revision-1`),
                        legacyDocumentKey: computed(() => documentKey),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        await whenScanCleanupPreferencesReady();
        await nextTick();
        vi.clearAllMocks();
        capability.value.updateSettings.mockResolvedValue(createDefaultScanCleanupSettingsFile());

        settings!.values.pageOverrides = {
            '1': {
                rotationDegrees: 90,
                layoutOverride: 'spread',
                excluded: false,
                manualSplit: null,
            },
        };
        await nextTick();
        await discardScanCleanupDocumentState(documentKey, sourceSha256);
        app.unmount();
        host.remove();

        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalled());
        const documentUpdates = capability.value.updateSettings.mock.calls
            .map(([request]) => request)
            .filter((request) => 'document' in request);
        expect(documentUpdates).toEqual([
            {
                document: {
                    sourceSha256,
                    legacyDocumentKey: documentKey,
                    patch: {resetOverrides: true},
                },
            },
        ]);
    });

    it('does not resurrect a page edit when the overrides are reset before it is saved', async () => {
        const sourceSha256 = 'd'.repeat(64);
        const documentKey = '/documents/reset-after-edit.pdf';
        let settings: ReturnType<typeof useScanCleanupDocumentSettings> | null = null;
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup() {
                    settings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => `${documentKey}\0revision-1`),
                        legacyDocumentKey: computed(() => documentKey),
                        sourceSha256: computed(() => sourceSha256),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);
        await whenScanCleanupPreferencesReady();
        await nextTick();
        await vi.waitFor(() => expect(settings!.documentSettingsReady.value).toBe(true));
        vi.clearAllMocks();
        capability.value.updateSettings.mockResolvedValue(createDefaultScanCleanupSettingsFile());

        settings!.values.pageOverrides = {
            '1': {
                rotationDegrees: 90,
                layoutOverride: 'spread',
                excluded: false,
                manualSplit: null,
            },
        };
        await nextTick();
        settings!.resetPageOverrides();
        app.unmount();
        host.remove();

        await vi.waitFor(() => expect(capability.value.updateSettings).toHaveBeenCalled());
        const documentPatches = capability.value.updateSettings.mock.calls
            .map(([request]) => request)
            .flatMap((request) => ('document' in request && request.document ? [request.document.patch] : []));
        expect(documentPatches).toHaveLength(1);
        expect(documentPatches[0]).toMatchObject({
            overrides: {},
            resetOverrides: true,
        });
        expect(documentPatches[0]).not.toHaveProperty('overrideEdits');
    });
});

// The owner commits real JSON; only the two independent IPC delivery paths are held.
describe.each(['event-before-reply', 'reply-before-event'] as const)('ordered owner delivery: %s', (order) => {
    const renderers: Array<typeof preferencesStoreModule> = [];
    let held: Array<Parameters<typeof broadcastSettings>[0]>;

    async function renderer(wait = true) {
        vi.resetModules();
        const module = await import('@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore');
        renderers.push(module);
        const preferences = module.getScanCleanupPreferencesStore();
        if (wait) {
            await module.whenScanCleanupPreferencesReady();
        }
        return {
            module,
            preferences,
        };
    }

    function gate() {
        let release!: () => void;
        const promise = new Promise<void>((resolve) => {
            release = resolve;
        });
        return {
            promise,
            release,
        };
    }

    async function owner(replace = rename) {
        const main = await createDurableSettingsStore((event) => {
            if (order === 'reply-before-event') {
                held.push(event);
            } else {
                broadcastSettings(event);
            }
        }, replace);
        connectMainProcessSettings(main.store);
        return main;
    }

    async function settle(flush: Promise<unknown>) {
        if (order === 'event-before-reply') {
            return flush;
        }
        let settled = false;
        void flush
            .finally(() => {
                settled = true;
            })
            .catch(() => undefined);
        while (!settled || held.length > 0) {
            await vi.waitFor(() => expect(settled || held.length > 0).toBe(true));
            for (const event of held.splice(0)) {
                broadcastSettings(event);
            }
            await nextTick();
        }
        return flush;
    }

    async function beforeEvent(flush: Promise<unknown>) {
        if (order === 'event-before-reply') {
            await flush;
        } else {
            await vi.waitFor(() => expect(held.length).toBeGreaterThan(0));
        }
    }

    beforeEach(() => {
        held = [];
        settingsSubscribers.clear();
        capability.value.onSettingsChanged.mockImplementation((subscriber) => {
            settingsSubscribers.add(subscriber);
            return () => {
                settingsSubscribers.delete(subscriber);
            };
        });
    });

    afterEach(async () => {
        for (const module of renderers.splice(0)) {
            module.resetScanCleanupPreferencesStore();
        }
        settingsSubscribers.clear();
        await Promise.all(
            temporaryDirectories.splice(0).map((directory) =>
                rm(directory, {
                    recursive: true,
                    force: true,
                }),
            ),
        );
        vi.restoreAllMocks();
        vi.clearAllMocks();
        localStorage.clear();
    });

    it('keeps accepted controls until and after the owner event', async () => {
        const main = await owner();
        const a = await renderer();
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await beforeEvent(flush);
        const before = a.preferences.readingOrder;
        await settle(flush);
        expect({
            beforeEvent: before,
            afterEvent: a.preferences.readingOrder,
            durable: (await main.store.get()).settings.readingOrder,
        }).toEqual({
            beforeEvent: 'rtl',
            afterEvent: 'rtl',
            durable: 'rtl',
        });
    });

    it('keeps an in-flight revert through the owner event', async () => {
        const main = await owner();
        const baseUpdate = capability.value.updateSettings.getMockImplementation()!;
        const started = gate();
        const release = gate();
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            started.release();
            await release.promise;
            return baseUpdate(request);
        });
        const a = await renderer();
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await started.promise;
        a.preferences.readingOrder = 'ltr';
        await nextTick();
        release.release();
        await beforeEvent(flush);
        const before = a.preferences.readingOrder;
        await settle(flush);
        await a.module.flushScanCleanupPreferencesStore();
        expect({
            beforeEvent: before,
            rendered: a.preferences.readingOrder,
            durable: (await main.store.get()).settings.readingOrder,
        }).toEqual({
            beforeEvent: 'ltr',
            rendered: 'ltr',
            durable: 'ltr',
        });
    });

    it('hydrates a new renderer after another renderer commits', async () => {
        const main = await owner();
        const a = await renderer();
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await beforeEvent(flush);
        const b = await renderer();
        await settle(flush);
        expect([a.preferences.readingOrder, b.preferences.readingOrder, (await main.store.get()).settings.readingOrder]).toEqual([
            'rtl',
            'rtl',
            'rtl',
        ]);
    });

    it('hydrates a replacement renderer behind an outstanding durable write', async () => {
        const started = gate();
        const release = gate();
        let hold = false;
        const main = await owner(async (source, target) => {
            if (hold) {
                started.release();
                await release.promise;
            }
            await rename(source, target);
        });
        const a = await renderer();
        hold = true;
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await started.promise;
        settingsSubscribers.clear();
        a.module.resetScanCleanupPreferencesStore();
        const b = await renderer(false);
        release.release();
        await flush;
        await b.module.whenScanCleanupPreferencesReady();
        await settle(Promise.resolve());
        expect([b.preferences.readingOrder, (await main.store.get()).settings.readingOrder]).toEqual(['rtl', 'rtl']);
    });

    it('merges simultaneous sparse edits from two windows', async () => {
        const main = await owner();
        const a = await renderer();
        const b = await renderer();
        a.preferences.readingOrder = 'rtl';
        b.preferences.thickness = 3;
        await nextTick();
        const flush = Promise.all([a.module.flushScanCleanupPreferencesStore(), b.module.flushScanCleanupPreferencesStore()]);
        await beforeEvent(flush);
        const before = [a.preferences.readingOrder, b.preferences.thickness];
        await settle(flush);
        const disk = JSON.parse(await readFile(main.filePath, 'utf8')).settings;
        expect(before).toEqual(['rtl', 3]);
        expect([
            a.preferences.readingOrder,
            a.preferences.thickness,
            b.preferences.readingOrder,
            b.preferences.thickness,
            disk.readingOrder,
            disk.thickness,
        ]).toEqual(['rtl', 3, 'rtl', 3, 'rtl', 3]);
    });

    it('keeps a revert when another window publishes matching values first', async () => {
        const main = await owner();
        const a = await renderer();
        const b = await renderer();
        const baseUpdate = capability.value.updateSettings.getMockImplementation()!;
        const started = gate();
        const release = gate();
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            started.release();
            await release.promise;
            return baseUpdate(request);
        });
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await started.promise;
        a.preferences.readingOrder = 'ltr';
        b.preferences.readingOrder = 'rtl';
        await nextTick();
        await settle(b.module.flushScanCleanupPreferencesStore());
        b.preferences.readingOrder = 'ltr';
        await nextTick();
        await settle(b.module.flushScanCleanupPreferencesStore());
        release.release();
        await settle(flush);
        await a.module.flushScanCleanupPreferencesStore();
        expect([a.preferences.readingOrder, b.preferences.readingOrder, (await main.store.get()).settings.readingOrder]).toEqual([
            'ltr',
            'ltr',
            'ltr',
        ]);
    });

    it('keeps a later window commit when an older writer reply arrives', async () => {
        const main = await owner();
        const a = await renderer();
        const b = await renderer();
        const baseUpdate = capability.value.updateSettings.getMockImplementation()!;
        const committed = gate();
        const release = gate();
        capability.value.updateSettings.mockImplementationOnce(async (request) => {
            const result = await baseUpdate(request);
            committed.release();
            await release.promise;
            return result;
        });
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        const flush = a.module.flushScanCleanupPreferencesStore();
        await committed.promise;
        if (held.length > 0) {
            broadcastSettings(held.shift()!);
        }
        await nextTick();
        b.preferences.readingOrder = 'ltr';
        await nextTick();
        const newerFlush = b.module.flushScanCleanupPreferencesStore();
        await beforeEvent(newerFlush);
        release.release();
        await settle(Promise.all([flush, newerFlush]));
        expect([a.preferences.readingOrder, b.preferences.readingOrder, (await main.store.get()).settings.readingOrder]).toEqual([
            'ltr',
            'ltr',
            'ltr',
        ]);
    });

    it('retains a failed write and accepts an explicit retry', async () => {
        let fail = false;
        const main = await owner(async (source, target) => {
            if (fail) {
                throw new Error('simulated disk replacement failure');
            }
            await rename(source, target);
        });
        const a = await renderer();
        fail = true;
        vi.spyOn(console, 'error').mockImplementation(() => {});
        a.preferences.readingOrder = 'rtl';
        await nextTick();
        await expect(a.module.flushScanCleanupPreferencesStore()).rejects.toThrow('disk replacement failure');
        expect(a.preferences.readingOrder).toBe('rtl');
        expect(JSON.parse(await readFile(main.filePath, 'utf8')).settings.readingOrder).toBe('ltr');
        fail = false;
        const flush = a.module.retryScanCleanupPreferences();
        await beforeEvent(flush);
        const before = a.preferences.readingOrder;
        await settle(flush);
        expect([before, a.preferences.readingOrder, (await main.store.get()).settings.readingOrder]).toEqual(['rtl', 'rtl', 'rtl']);
    });
});
