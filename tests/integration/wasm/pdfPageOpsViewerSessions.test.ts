import { renameSync, statSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { FILE_REQUEST_HEADER, OPERATION_CODES } from '@contracts/browserPageOpsWasm.generated';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsRequest,
    PAGE_OPS_VIEWER_SESSIONS,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import { loadStagedWasmFixture } from '../stagedWasmFixture';

/** A one-page PDF painting `word`; words of one length give files of one length. */
async function pdfWith(word: string, size: [number, number] = [612, 792]): Promise<Uint8Array> {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    document.addPage(size).drawText(word, { font, size: 18, x: 72, y: 700 });
    return document.save({ useObjectStreams: false });
}

interface IObservedFrame {
    operation: number;
    afterPage: number;
    sourceCount: number;
}

describe('page-ops viewer sessions', () => {
    let root: string;
    let runner: IPdfPageOpsWasmRunner;
    let frames: IObservedFrame[];
    let observed: IPdfPageOpsWasmRunner;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'viewer-sessions-'));
        const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
        runner = createPdfPageOpsWasmRunner(module);
        frames = [];
        observed = {
            ...runner,
            runFileRequest(frame, io, options) {
                const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
                frames.push({
                    operation: view.getUint32(FILE_REQUEST_HEADER.operation, true),
                    afterPage: view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                    sourceCount: view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                });
                return runner.runFileRequest(frame, io, options);
            },
        };
    });

    afterEach(async () => {
        runner.dispose();
        await rm(root, { recursive: true, force: true });
    });

    function readText(inputPath: string): string {
        const reply = executeDesktopPageOpsRequest(observed, {
            kind: 'readViewerData',
            inputPath,
            query: { kind: 'text', pageNumber: 1, options: {} },
        }) as TPdfViewerData;
        if (reply.kind !== 'text') {
            throw new Error(`Unexpected ${reply.kind} reply`);
        }
        return reply.content.items.map((item) => ('str' in item ? item.str : '')).join('');
    }

    function readView(inputPath: string): number[] {
        const reply = executeDesktopPageOpsRequest(observed, {
            kind: 'readViewerData',
            inputPath,
            query: { kind: 'page', pageNumber: 1 },
        }) as TPdfViewerData;
        if (reply.kind !== 'page') {
            throw new Error(`Unexpected ${reply.kind} reply`);
        }
        return [...reply.view];
    }

    /** The session each viewer read ran in, in order. */
    const sessionsUsed = () => frames.filter((frame) => frame.operation === OPERATION_CODES.readViewerData).map((frame) => frame.afterPage);

    it('reuses one session per file until the file changes, and never answers from a changed file', async () => {
        const inputPath = join(root, 'document.pdf');
        const alpha = await pdfWith('Alpha');
        const bravo = await pdfWith('Bravo');
        const charlie = await pdfWith('Charl', [500, 700]);
        // Equal lengths: the guest's own length check cannot tell these apart.
        expect(bravo.byteLength).toBe(alpha.byteLength);

        writeFileSync(inputPath, alpha);
        expect(readText(inputPath)).toBe('Alpha');
        expect(readView(inputPath)).toEqual([0, 0, 612, 792]);
        const [first, second] = sessionsUsed();
        expect(first).toBeGreaterThan(0);
        expect(second).toBe(first);

        // Rewritten in place: same inode and length, new content.
        const inode = statSync(inputPath).ino;
        writeFileSync(inputPath, bravo);
        expect(statSync(inputPath).ino).toBe(inode);
        expect(readText(inputPath)).toBe('Bravo');
        const rewritten = sessionsUsed().at(-1);
        expect(rewritten).not.toBe(first);

        // Atomically replaced: a new inode at the same path.
        const staged = join(root, 'staged.pdf');
        writeFileSync(staged, charlie);
        renameSync(staged, inputPath);
        expect(readView(inputPath)).toEqual([0, 0, 500, 700]);
        expect(readText(inputPath)).toBe('Charl');
        const replaced = sessionsUsed().slice(-2);
        expect(replaced[0]).not.toBe(rewritten);
        expect(replaced[1]).toBe(replaced[0]);
    });

    it('keeps at most PAGE_OPS_VIEWER_SESSIONS files open, replacing the least recently used', async () => {
        const paths: string[] = [];
        for (let index = 0; index <= PAGE_OPS_VIEWER_SESSIONS; index += 1) {
            const path = join(root, `document-${index}.pdf`);
            writeFileSync(path, await pdfWith(`Doc ${index}`));
            paths.push(path);
        }
        const sessionOf = (path: string, text: string) => {
            expect(readText(path)).toBe(text);
            return sessionsUsed().at(-1)!;
        };
        const opened = paths.slice(0, PAGE_OPS_VIEWER_SESSIONS).map((path, index) => sessionOf(path, `Doc ${index}`));
        expect(new Set(opened).size).toBe(PAGE_OPS_VIEWER_SESSIONS);
        // Touch the first file so the second becomes least recently used.
        expect(sessionOf(paths[0]!, 'Doc 0')).toBe(opened[0]);
        sessionOf(paths[PAGE_OPS_VIEWER_SESSIONS]!, `Doc ${PAGE_OPS_VIEWER_SESSIONS}`);
        // The first kept its session; the second was closed and reopens anew.
        expect(sessionOf(paths[0]!, 'Doc 0')).toBe(opened[0]);
        expect(sessionOf(paths[1]!, 'Doc 1')).not.toBe(opened[1]);
    });

    it('drops every session with the instance', async () => {
        const inputPath = join(root, 'document.pdf');
        writeFileSync(inputPath, await pdfWith('Alpha'));
        expect(readText(inputPath)).toBe('Alpha');
        const before = sessionsUsed().at(-1);
        runner.dispose();
        writeFileSync(inputPath, await pdfWith('Bravo'));
        expect(readText(inputPath)).toBe('Bravo');
        expect(sessionsUsed().at(-1)).not.toBe(before);
    });
});
