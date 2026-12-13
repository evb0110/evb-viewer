import { mkdtemp, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createDefaultScanCleanupSettingsFile,
    decodeScanCleanupSettingsUpdateRequest,
    SCAN_CLEANUP_DOCUMENT_OVERRIDE_MAX_AGE_MS,
} from '@contracts/scan-cleanup/scanCleanupSettings';
import { createRequestId } from '@contracts/shared';
import type { IScanCleanupSettingsChange } from '@contracts/scan-cleanup/scanCleanupSettings';
import { createScanCleanupSettingsStore } from '@electron/features/scan-cleanup/createScanCleanupSettingsStore';

const temporaryDirectories: string[] = [];

async function createStoreFile() {
    const directory = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-settings-'));
    temporaryDirectories.push(directory);
    return join(directory, 'scan-cleanup-settings.json');
}

afterEach(async () => {
    await Promise.all(
        temporaryDirectories.splice(0).map((directory) =>
            rm(directory, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

describe('file-backed scan-cleanup settings store', () => {
    it('keeps the previous file intact when replacement is interrupted', async () => {
        const filePath = await createStoreFile();
        const initial = createDefaultScanCleanupSettingsFile();
        await writeFile(filePath, `${JSON.stringify(initial)}\n`, 'utf8');
        const store = createScanCleanupSettingsStore({
            filePath,
            replace: async () => {
                throw new Error('simulated interrupted promotion');
            },
        });

        await expect(
            store.update({
                settings: {
                    ...initial.settings,
                    readingOrder: 'rtl',
                },
            }),
        ).rejects.toThrow('simulated interrupted promotion');
        expect(JSON.parse(await readFile(filePath, 'utf8'))).toEqual(initial);
    });

    it('merges a global patch with fields written by another settings client', async () => {
        const filePath = await createStoreFile();
        const initial = createDefaultScanCleanupSettingsFile();
        initial.settings.readingOrder = 'rtl';
        await writeFile(filePath, `${JSON.stringify(initial)}\n`, 'utf8');
        const store = createScanCleanupSettingsStore({ filePath });

        const updated = await store.update({ settingsPatch: { skipBlankPages: true } });

        expect(updated.settings).toMatchObject({
            readingOrder: 'rtl',
            skipBlankPages: true,
        });
    });

    it('publishes durable global commits in owner order while replies are delayed', async () => {
        const filePath = await createStoreFile();
        await writeFile(filePath, JSON.stringify(createDefaultScanCleanupSettingsFile()), 'utf8');
        const published: IScanCleanupSettingsChange[] = [];
        const firstId = createRequestId();
        const secondId = createRequestId();
        let replacementStarted!: () => void;
        let releaseReplacement!: () => void;
        let releaseReply!: () => void;
        const started = new Promise<void>((resolve) => {
            replacementStarted = resolve;
        });
        const replacement = new Promise<void>((resolve) => {
            releaseReplacement = resolve;
        });
        const reply = new Promise<void>((resolve) => {
            releaseReply = resolve;
        });
        const store = createScanCleanupSettingsStore({
            filePath,
            onSettingsChanged: (change) => {
                published.push(change);
            },
            replace: async (source, target) => {
                replacementStarted();
                await replacement;
                await rename(source, target);
            },
        });
        const olderReply = store
            .update(
                decodeScanCleanupSettingsUpdateRequest({
                    settingsPatch: { readingOrder: 'rtl' },
                    requestId: firstId,
                }),
            )
            .then(async (result) => {
                await reply;
                return result;
            });
        await started;
        const newerReply = store.update(
            decodeScanCleanupSettingsUpdateRequest({
                settingsPatch: { readingOrder: 'ltr' },
                requestId: secondId,
            }),
        );
        const latestRead = store.get();
        expect(published).toEqual([]);
        releaseReplacement();
        const newer = await newerReply;
        const latest = await latestRead;
        releaseReply();
        const older = await olderReply;

        expect(published.map((change) => [change.settings.readingOrder, change.requestId])).toEqual([
            ['rtl', firstId],
            ['ltr', secondId],
        ]);
        expect(older.settings.readingOrder).toBe('rtl');
        expect(newer.settings.readingOrder).toBe('ltr');
        expect(latest.settings.readingOrder).toBe('ltr');
        expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('ltr');
        expect(JSON.parse(await readFile(filePath, 'utf8'))).not.toHaveProperty('requestId');
    });

    it('publishes no acknowledgement for a failed write and acknowledges the successful retry', async () => {
        const filePath = await createStoreFile();
        await writeFile(filePath, JSON.stringify(createDefaultScanCleanupSettingsFile()), 'utf8');
        const published: IScanCleanupSettingsChange[] = [];
        let fail = true;
        const store = createScanCleanupSettingsStore({
            filePath,
            onSettingsChanged: (change) => {
                published.push(change);
            },
            replace: async (source, target) => {
                if (fail) {
                    throw new Error('disk replacement failure');
                }
                await rename(source, target);
            },
        });
        const failedId = createRequestId();
        await expect(
            store.update(
                decodeScanCleanupSettingsUpdateRequest({
                    settingsPatch: { readingOrder: 'rtl' },
                    requestId: failedId,
                }),
            ),
        ).rejects.toThrow('disk replacement failure');
        expect(published).toEqual([]);
        expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('ltr');
        fail = false;
        const retryId = createRequestId();
        await store.update(
            decodeScanCleanupSettingsUpdateRequest({
                settingsPatch: { readingOrder: 'rtl' },
                requestId: retryId,
            }),
        );
        expect(published.map((change) => [change.settings.readingOrder, change.requestId])).toEqual([['rtl', retryId]]);
        expect(JSON.parse(await readFile(filePath, 'utf8')).settings.readingOrder).toBe('rtl');
    });

    it('quarantines malformed JSON, preserves its bytes, and atomically writes defaults', async () => {
        const filePath = await createStoreFile();
        const corruptRaw = '{"schemaVersion":1,"settings":';
        await writeFile(filePath, corruptRaw, 'utf8');
        const logger = { warn: vi.fn() };
        const store = createScanCleanupSettingsStore({
            filePath,
            logger,
        });

        const loaded = await store.get();
        expect(loaded).toMatchObject({
            settings: createDefaultScanCleanupSettingsFile().settings,
            repaired: true,
        });
        expect(loaded.documentOverrides).toEqual({});
        expect(JSON.parse(await readFile(filePath, 'utf8'))).toEqual(createDefaultScanCleanupSettingsFile());
        const directory = join(filePath, '..');
        const quarantinedName = (await readdir(directory)).find((name) => /^scan-cleanup-settings\.json\.\d+\.corrupt$/u.test(name));
        expect(quarantinedName).toBeDefined();
        await expect(readFile(join(directory, quarantinedName!), 'utf8')).resolves.toBe(corruptRaw);
        expect(logger.warn).toHaveBeenCalledWith('Quarantined corrupt scan-cleanup settings', {
            path: join(directory, quarantinedName!),
        });
    });

    it('resets only page overrides while preserving document margins, layout mode, and output mode', async () => {
        const filePath = await createStoreFile();
        const sourceSha256 = 'd'.repeat(64);
        const initial = createDefaultScanCleanupSettingsFile();
        initial.documentOverrides[sourceSha256] = {
            overrides: {
                '1': {
                    rotationDegrees: 90,
                    layoutOverride: 'spread',
                    excluded: false,
                    manualSplit: null,
                },
            },
            marginsMm: {
                leftMm: 4,
                topMm: 5,
                rightMm: 6,
                bottomMm: 7,
            },
            layoutMode: 'force-two-page',
            outputMode: 'color',
            lastUsedAtMs: 1,
        };
        await writeFile(filePath, JSON.stringify(initial), 'utf8');
        const store = createScanCleanupSettingsStore({
            filePath,
            now: () => 2,
        });

        const updated = await store.update({
            document: {
                sourceSha256,
                patch: { resetOverrides: true },
            },
        });

        expect(updated.documentOverrides[sourceSha256]).toEqual({
            marginsMm: initial.documentOverrides[sourceSha256]!.marginsMm,
            layoutMode: 'force-two-page',
            outputMode: 'color',
            lastUsedAtMs: 2,
        });
    });

    it('keeps new page-override writes strict at the IPC boundary', () => {
        expect(() =>
            decodeScanCleanupSettingsUpdateRequest({
                document: {
                    sourceSha256: 'a'.repeat(64),
                    patch: {
                        overrides: {
                            '01': {
                                rotationDegrees: 0,
                                layoutOverride: 'auto',
                                excluded: false,
                                manualSplit: null,
                            },
                        },
                    },
                },
            }),
        ).toThrow('page override number');
    });

    it('expires old document overrides on load and keeps recent entries', async () => {
        const filePath = await createStoreFile();
        const now = SCAN_CLEANUP_DOCUMENT_OVERRIDE_MAX_AGE_MS * 2 + 1_000_000;
        const oldHash = 'b'.repeat(64);
        const freshHash = 'c'.repeat(64);
        const initial = createDefaultScanCleanupSettingsFile();
        initial.documentOverrides = {
            [oldHash]: { lastUsedAtMs: now - SCAN_CLEANUP_DOCUMENT_OVERRIDE_MAX_AGE_MS - 1 },
            [freshHash]: { lastUsedAtMs: now - SCAN_CLEANUP_DOCUMENT_OVERRIDE_MAX_AGE_MS },
        };
        await writeFile(filePath, JSON.stringify(initial), 'utf8');
        const store = createScanCleanupSettingsStore({
            filePath,
            now: () => now,
        });

        const loaded = await store.get();
        expect(Object.keys(loaded.documentOverrides)).toEqual([freshHash]);
        const persisted = JSON.parse(await readFile(filePath, 'utf8'));
        expect(Object.keys(persisted.documentOverrides)).toEqual([freshHash]);
    });
});
