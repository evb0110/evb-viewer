import { randomUUID } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';

const root = vi.hoisted(() => ({ path: '' }));
vi.mock('electron', () => {
    const electron = { app: { getPath: () => root.path }, BrowserWindow: { getAllWindows: () => [], fromWebContents: () => null } };
    return { ...electron, default: electron };
});
vi.mock('@electron/engine', () => ({ runDesktopEngine: vi.fn() }));
vi.mock('@electron/file-access/documentStore', () => ({
    onOpenDocumentClosed: () => () => {},
    assertWorkingCopyRevisionCurrent: async () => undefined,
    getWorkingCopyBackingEntry: () => ({ originalPath: '/scans/book.pdf' }),
    isPinnedDocumentRevisionRef: () => false,
    runWithWorkingCopyReadBacking: (ref: string, use: (input: string, unchanged: () => Promise<void>) => unknown) =>
        use(ref, async () => undefined),
}));
/** Holds the move of a finished output into place while a window closes. */
const publication = vi.hoisted(() => ({ reached: undefined as undefined | (() => Promise<void>) }));
vi.mock('node:fs/promises', async (importOriginal) => {
    const fs = await importOriginal<typeof import('node:fs/promises')>();
    const rename: typeof fs.rename = async (from, to) => {
        await fs.rename(from, to);
        if (String(from).includes('scan-job-')) {
            await publication.reached?.();
        }
    };
    return { ...fs, rename, default: { ...fs, rename } };
});
vi.mock('@electron/file-access/openPathCapabilities', () => ({ allowOpenPath: vi.fn() }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => ({ debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn() }) }));

root.path = mkdtempSync(join(tmpdir(), 'evb-scan-windows-'));
const { scanCleanupMainBindings } = await import('@electron/features/scan-cleanup/scanCleanupMainBindings');
const { getPendingScanCleanupCompletedOutputs, getScanCleanupOutputRoot, recordScanCleanupCompletedOutput } =
    await import('@electron/features/scan-cleanup/public/generatedOutputs');

const { runDesktopEngine } = await import('@electron/engine');

type TContext = Parameters<typeof scanCleanupMainBindings.getPendingCompletedOutputs>[0];

function openWindow(id: number) {
    let destroyed = false;
    const sender = Object.assign(new EventEmitter(), { id, isDestroyed: () => destroyed });
    const context = { sender, senderId: id } as unknown as TContext;
    return {
        pending: () => scanCleanupMainBindings.getPendingCompletedOutputs(context),
        clean: (request: Parameters<typeof scanCleanupMainBindings.start>[1]) => scanCleanupMainBindings.start(context, request),
        close() {
            destroyed = true;
            sender.emit('destroyed');
        },
    };
}

async function completeOutput() {
    const directory = join(getScanCleanupOutputRoot(), randomUUID());
    await mkdir(directory, { recursive: true });
    const path = join(directory, 'finished.pdf');
    await writeFile(path, '%PDF-');
    await recordScanCleanupCompletedOutput(path);
    return path;
}

describe('completed scan outputs with several windows', () => {
    afterAll(() => rmSync(root.path, { recursive: true, force: true }));

    it('gives a finished output to one window, again after its reload, and to another once it closes', async () => {
        const path = await completeOutput();
        const first = openWindow(1);
        const second = openWindow(2);

        const restored = await Promise.all([first.pending(), second.pending()]);
        expect(restored.flat()).toEqual([path]);

        const [owner, other] = restored[0].length ? [first, second] : [second, first];
        expect(await owner.pending()).toEqual([path]);
        expect(await other.pending()).toEqual([]);

        owner.close();
        expect(await other.pending()).toEqual([path]);
        await scanCleanupMainBindings.acknowledgeCompletedOutputs([restored.flat()[0]!]);
        expect(await other.pending()).toEqual([]);
    });

    it('offers an output to the next window when its own closes while the file moves into place', async () => {
        const source = join(root.path, 'book.pdf');
        await writeFile(source, '%PDF-');
        vi.mocked(runDesktopEngine).mockImplementationOnce(async (_job, _inputs, options) => {
            await writeFile(options!.outputPath!, '%PDF-cleaned');
            return {
                output: options!.outputPath!,
                report: {
                    pageCount: 1,
                    summary: {
                        inputPages: 1,
                        outputPages: 1,
                        spreadsSplit: 0,
                        offcutsDiscarded: 0,
                        deskewSkipped: 0,
                        cropSkipped: 0,
                        excludedPages: 0,
                        blankPagesSkipped: 0,
                        warnings: [],
                        warningEvents: [],
                    },
                },
            } as Awaited<ReturnType<typeof runDesktopEngine>>;
        });
        const closing = openWindow(3);
        const next = openWindow(4);
        const moved = Promise.withResolvers<void>();
        const resume = Promise.withResolvers<void>();
        publication.reached = () => {
            moved.resolve();
            return resume.promise;
        };

        expect(
            await closing.clean({
                sourcePdfPath: requireDocumentRef(source),
                ownerId: 'owner',
                documentRevision: 'rev-1',
                options: {
                    preserveOriginalQuality: false,
                    layoutMode: 'auto',
                    outputMode: 'auto',
                    thickness: 0,
                    crop: true,
                    matchPageSize: true,
                    pageAlignment: 'ink',
                    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
                    readingOrder: 'ltr',
                    skipBlankPages: false,
                    pageOverrides: {},
                },
            }),
        ).toMatchObject({ started: true });
        await moved.promise;
        closing.close();
        resume.resolve();

        await vi.waitFor(async () => expect(await getPendingScanCleanupCompletedOutputs()).toHaveLength(1));
        const [path] = await next.pending();
        expect(path && (await readFile(path, 'utf8'))).toBe('%PDF-cleaned');
    });
});
