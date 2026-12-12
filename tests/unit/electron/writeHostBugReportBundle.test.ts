import fs from 'node:fs';
import { access, mkdir, mkdtemp, open, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { BrowserWindow } from 'electron';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HOST_PLATFORM_FEATURE } from '@contracts/hostPlatformFeature';
import { hostMainBindings } from '@electron/hostEnvironment';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';
import {
    pdfCanaryBytes,
    privacyCanaries,
    privacyPaths,
    privatePayload,
    privateText,
    viewerBugReportFixture,
} from '@tests/helpers/diagnosticsPrivacyFixture';
import { createHarnessEvent, createValidatedRegistrarHarness, getCapturedIpcHandler } from './helpers/validatedIpcRegistrarHarness';

const electron = vi.hoisted(() => ({
    app: { getPath: vi.fn(), getVersion: () => '1.2.3', isPackaged: false },
    BrowserWindow: { fromWebContents: vi.fn() },
    net: { request: vi.fn(), fetch: vi.fn() },
}));
vi.mock('electron', () => electron);
vi.mock('@electron/platform-ipc/trustedIpcSender', () => ({ isTrustedIpcInvokeSender: () => true }));
vi.mock('@electron/runtimeConfig', () => ({ runtimeConfig: { buildGitSha: '1234abc' } }));
// Inject one real filesystem failure after the writer has created its stage.
vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    return { ...actual, open: vi.fn(actual.open), readFile: vi.fn(actual.readFile), writeFile: vi.fn(actual.writeFile) };
});

const REFUSED = { directoryName: '', written: false, screenshotWritten: false };

function contaminatedReport(sourcePath: string) {
    const report = viewerBugReportFixture();
    const [pointer, key] = report.recentActions;
    const hostileState = { continuousScroll: true, viewMode: privateText, zoomMode: privateText };
    return {
        ...report,
        appVersion: privateText,
        build: privatePayload,
        [privacyPaths[0]!]: privatePayload,
        document: {
            ...report.document,
            ...privatePayload,
            sourcePath,
            nested: Object.fromEntries([['__proto__', { pageCount: 'pw02c-inherited-text', ...privatePayload }]]),
        },
        invariantReport: {
            ...report.invariantReport,
            observed: {
                ...report.invariantReport.observed,
                annotationIds: [privateText],
                noteWindowAnnotationIds: [privateText],
            },
            skipped: [{ ...report.invariantReport.skipped[0], reason: privateText }],
            violations: [{ ...report.invariantReport.violations[0], message: privateText, evidence: privatePayload }],
        },
        recentActions: [
            { ...pointer, target: privateText, viewerState: hostileState, pointInTarget: { x: 12, y: 34, data: privatePayload } },
            { ...key, target: 'input', code: privateText, viewerState: hostileState },
            key,
        ],
        toolbar: { ...report.toolbar, zoomMode: privateText, viewMode: privateText },
    };
}

async function readExportTree(directory: string): Promise<Buffer[]> {
    const entries = await readdir(directory, { withFileTypes: true });
    const tree: Buffer[] = [];
    for (const entry of entries) {
        const path = join(directory, entry.name);
        tree.push(Buffer.from(entry.name));
        if (entry.isDirectory()) {
            tree.push(...(await readExportTree(path)));
        } else {
            expect(entry.isFile()).toBe(true);
            tree.push(await readFile(path));
        }
    }
    return tree;
}

describe('development bug report IPC export', () => {
    let profile: string;
    let root: string;
    const capturePage = vi.fn(async () => ({
        isEmpty: () => false,
        toPNG: () => Buffer.from('pw02c-fake-screenshot-pixels'),
    }));
    const window = {
        isDestroyed: () => false,
        getContentBounds: () => ({ width: 1200, height: 800 }),
        webContents: { capturePage },
    } as unknown as BrowserWindow;
    const { channel } = HOST_PLATFORM_FEATURE.methods.writeBugReportBundle;
    const handlers = createValidatedRegistrarHarness({
        channels: HOST_PLATFORM_FEATURE.invokeChannels,
        codecs: HOST_PLATFORM_FEATURE.ipcCodecs,
        register: (registrar, service) =>
            registerPlatformFeatureHandlers(
                {
                    handle: (channel, handler) => {
                        Reflect.apply(registrar.handle, registrar, [channel, handler]);
                    },
                },
                HOST_PLATFORM_FEATURE,
                service,
            ),
        service: hostMainBindings,
    });
    const invoke = (bundle: unknown) => getCapturedIpcHandler(handlers, channel)(createHarnessEvent(), bundle);
    const submit = (report: unknown = viewerBugReportFixture()) => invoke({ reportJson: JSON.stringify(report) });

    beforeEach(async () => {
        profile = await mkdtemp(join(tmpdir(), 'evb-bug-report-'));
        root = join(profile, 'bug-reports');
        electron.app.getPath.mockReturnValue(profile);
        electron.app.isPackaged = false;
        electron.BrowserWindow.fromWebContents.mockReturnValue(window);
        capturePage.mockClear();
    });

    afterEach(async () => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        vi.useRealTimers();
        await rm(profile, { recursive: true, force: true });
    });

    it('projects hostile renderer data to safe JSON with no document reads, screenshots or network', async () => {
        const sourcePath = join(profile, 'pw02c-existing-private-source.pdf');
        await writeFile(sourcePath, pdfCanaryBytes);
        const report = contaminatedReport(sourcePath);
        const denyNetwork = () => {
            throw new Error('Unexpected network access');
        };
        const fetch = vi.fn(denyNetwork);
        vi.stubGlobal('fetch', fetch);
        const network = [
            fetch,
            electron.net.fetch,
            electron.net.request,
            vi.spyOn(net.Socket.prototype, 'connect').mockImplementation(denyNetwork),
            vi.spyOn(http, 'request').mockImplementation(denyNetwork),
            vi.spyOn(https, 'request').mockImplementation(denyNetwork),
        ];
        const reads = [
            vi.mocked(readFile).mockClear(),
            vi.mocked(open).mockClear(),
            vi.spyOn(fs, 'readFile'),
            vi.spyOn(fs, 'readFileSync'),
            vi.spyOn(fs, 'createReadStream'),
        ];

        // IPC structured cloning removes inherited keys. A literal "__proto__" in reportJson survives it.
        const bundle = Object.assign(Object.create({ sourcePath: 'pw02c-inherited-text' }), { reportJson: JSON.stringify(report) });
        const result = await invoke(structuredClone(bundle));
        expect(result).toMatchObject({ written: true, screenshotWritten: false });
        for (const read of reads) {
            const pathsRead = read.mock.calls.map(([path]) => String(path));
            for (const path of [...privacyPaths, sourcePath]) {
                expect(pathsRead).not.toContain(path);
            }
        }
        for (const attempt of network) {
            expect(attempt).not.toHaveBeenCalled();
        }
        expect(capturePage).not.toHaveBeenCalled();

        const directories = await readdir(root);
        expect(directories).toEqual([(result as { directoryName: string }).directoryName]);
        const directory = join(root, directories[0]!);
        expect(await readdir(directory)).toEqual(['report.json']);
        for (const value of await readExportTree(root)) {
            const compact = value.toString('utf8').replace(/\s+/gu, '');
            for (const canary of [...privacyCanaries, sourcePath]) {
                expect(value.includes(canary), `raw bytes contain ${canary}`).toBe(false);
                expect(compact).not.toContain(canary.replace(/\s+/gu, ''));
            }
        }
        const reportPath = join(directory, 'report.json');
        const safeReport = JSON.parse(await readFile(reportPath, 'utf8'));
        expect(safeReport.document).toEqual({ pageCount: 7 });
        expect(safeReport).toMatchObject({
            appVersion: '1.2.3',
            build: { dirty: false, gitSha: '1234abc' },
            schemaVersion: 2,
            capturedAt: report.capturedAt,
            checkpointShape: report.checkpointShape,
            invariantReport: {
                observed: {
                    annotationCount: 1,
                    noteWindowCount: 1,
                    mountedPageCount: 3,
                    mountedPageRange: { first: 2, last: 4 },
                    pageIndicator: 3,
                },
                skipped: [{ id: 'A2-note-window-follows-anchor' }],
                unresolved: [{ id: 'A2-anchor-offscreen' }],
                violations: [{ id: 'R1-toolbar-page-visible' }],
            },
            recentActions: [
                { type: 'pointerdown', target: null, pointInTarget: { x: 12, y: 34 } },
                { type: 'key', target: 'input', code: 'other' },
                { type: 'key', target: 'input', code: 'KeyP' },
            ],
            toolbar: { currentPage: 3, totalPages: 7, zoomMode: null, viewMode: null },
        });
        if (process.platform !== 'win32') {
            expect((await stat(directory)).mode & 0o777).toBe(0o700);
            expect((await stat(reportPath)).mode & 0o777).toBe(0o600);
        }
    });

    it('rejects removed IPC fields before touching the profile', async () => {
        const reportJson = JSON.stringify(viewerBugReportFixture());
        for (const field of ['sourcePath', 'screenshot', '__proto__']) {
            const bundle = Object.fromEntries([
                ['reportJson', reportJson],
                [field, privacyPaths[0]],
            ]);
            await expect(invoke(bundle)).rejects.toThrow(/invalid host bug report bundle/u);
        }
        await expect(access(root)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(capturePage).not.toHaveBeenCalled();
    });

    it('refuses malformed and out-of-bounds report JSON before making a directory', async () => {
        await expect(invoke({ reportJson: `{"document":"${privateText}` })).resolves.toEqual(REFUSED);
        await expect(submit({ ...viewerBugReportFixture(), devicePixelRatio: 17 })).resolves.toEqual(REFUSED);
        await expect(access(root)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('writes nothing in a packaged build', async () => {
        electron.app.isPackaged = true;
        await expect(submit()).resolves.toEqual(REFUSED);
        await expect(access(root)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(capturePage).not.toHaveBeenCalled();
    });

    it('removes a failed stage and returns written false', async () => {
        const fs = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises');
        vi.mocked(writeFile).mockImplementationOnce(async (path, _data, options) => {
            await fs.writeFile(path, '{"schemaVersion":', options);
            throw Object.assign(new Error('Synthetic disk failure'), { code: 'ENOSPC' });
        });
        await expect(submit()).resolves.toEqual(REFUSED);
        expect(await readdir(root)).toEqual([]);
    });

    it('publishes simultaneous exports separately and counts suffixes toward retention', async () => {
        const now = new Date('2026-12-05T19:30:00.000Z');
        vi.useFakeTimers({ toFake: ['Date'] });
        vi.setSystemTime(now);
        const old = Array.from({ length: 20 }, (_, index) => `2026-12-04T19-30-${String(index).padStart(2, '0')}.000Z-2`);
        for (const name of [...old, 'manually-saved']) {
            await mkdir(join(root, name), { recursive: true });
        }
        const result = await Promise.all([
            submit({ ...viewerBugReportFixture(), document: { pageCount: 7 } }),
            submit({ ...viewerBugReportFixture(), document: { pageCount: 8 } }),
        ]);
        const names = ['2026-12-05T19-30-00.000Z', '2026-12-05T19-30-00.000Z-2'];
        expect(result).toEqual(
            expect.arrayContaining(names.map((directoryName) => ({ directoryName, written: true, screenshotWritten: false }))),
        );
        expect((await readdir(root)).sort()).toEqual([...old.slice(2), ...names, 'manually-saved'].sort());
        const reports = await Promise.all(names.map(async (name) => JSON.parse(await readFile(join(root, name, 'report.json'), 'utf8'))));
        expect(reports).toEqual(expect.arrayContaining([7, 8].map((pageCount) => expect.objectContaining({ document: { pageCount } }))));
    });
});
