import { randomUUID } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, describe, expect, it, vi } from 'vitest';

const root = vi.hoisted(() => ({ path: '' }));
vi.mock('electron', () => {
    const electron = { app: { getPath: () => root.path }, BrowserWindow: { getAllWindows: () => [], fromWebContents: () => null } };
    return { ...electron, default: electron };
});
vi.mock('@electron/engine', () => ({ runDesktopEngine: vi.fn() }));
vi.mock('@electron/file-access/documentStore', () => ({ onOpenDocumentClosed: () => () => {} }));
vi.mock('@electron/file-access/openPathCapabilities', () => ({ allowOpenPath: vi.fn() }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => ({ debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn() }) }));

root.path = mkdtempSync(join(tmpdir(), 'evb-scan-windows-'));
const { scanCleanupMainBindings } = await import('@electron/features/scan-cleanup/scanCleanupMainBindings');
const { getScanCleanupOutputRoot, recordScanCleanupCompletedOutput } =
    await import('@electron/features/scan-cleanup/public/generatedOutputs');

type TContext = Parameters<typeof scanCleanupMainBindings.getPendingCompletedOutputs>[0];

function openWindow(id: number) {
    let destroyed = false;
    const sender = Object.assign(new EventEmitter(), { id, isDestroyed: () => destroyed });
    return {
        pending: () => scanCleanupMainBindings.getPendingCompletedOutputs({ sender, senderId: id } as unknown as TContext),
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
});
