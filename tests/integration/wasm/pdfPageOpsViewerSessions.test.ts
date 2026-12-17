import { renameSync, statSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { FILE_REQUEST_HEADER, OPERATION_CODES } from '@contracts/browserPageOpsWasm.generated';
import { PDF_PAGE_LABEL_STYLE_VALUES, type IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import { createPageLabelModel, findPageByPageLabelInput, normalizePageLabelRanges } from '@pdf-core/pdfPageLabels';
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

    it('reads compact labelRanges via evb-pdf-page-ops.wasm at 100,000 and 100,001 sparse pages and matches corner-case contracts', () => {
        function buildSparsePdfBytes(pageCount: number, pageLabelsDict?: string): Uint8Array {
            const objects = [
                `<< /Type /Catalog /Pages 2 0 R${pageLabelsDict ? ` /PageLabels ${pageLabelsDict}` : ''} >>`,
                `<< /Type /Pages /Count ${pageCount} /Kids [3 0 R] >>`,
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
            ];
            const parts: string[] = ['%PDF-1.7\n'];
            const offsets: number[] = [0];
            let byteOffset = Buffer.byteLength(parts[0]!, 'utf8');
            for (let i = 0; i < objects.length; i += 1) {
                offsets.push(byteOffset);
                const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
                parts.push(entry);
                byteOffset += Buffer.byteLength(entry, 'utf8');
            }
            const xrefOffset = byteOffset;
            parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
            for (let i = 1; i <= objects.length; i += 1) {
                parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
            }
            parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return new Uint8Array(Buffer.from(parts.join(''), 'utf8'));
        }

        for (const pageCount of [100_000, 100_001]) {
            const lastIndex = pageCount - 1;
            const inputPath = join(root, `sparse-${pageCount}.pdf`);
            writeFileSync(
                inputPath,
                buildSparsePdfBytes(pageCount, `<< /Nums [0 << /S /r >> ${lastIndex} << /S /D /P (Appendix ) /St 1 >>] >>`),
            );
            const docReply = executeDesktopPageOpsRequest(observed, {
                kind: 'readViewerData',
                inputPath,
                query: { kind: 'document' },
            }) as TPdfViewerData;
            expect(docReply).toEqual({ kind: 'document', pageCount, hasLabels: true, hasDestinations: false });

            const rangeReply = executeDesktopPageOpsRequest(observed, {
                kind: 'readViewerData',
                inputPath,
                query: { kind: 'labelRanges' },
            }) as TPdfViewerData;
            expect(rangeReply).toEqual({
                kind: 'labelRanges',
                ranges: [
                    { pageIndex: 0, style: 'r' },
                    { pageIndex: lastIndex, style: 'D', prefix: 'Appendix ', start: 1 },
                ],
            });
            expect(Buffer.byteLength(JSON.stringify(rangeReply), 'utf8')).toBeLessThan(256);
        }

        // Literal "i", "ii", explicit empty literal, late first range vs dense labels, absent vs empty, max u32 start.
        const literalsPath = join(root, 'literals.pdf');
        writeFileSync(literalsPath, buildSparsePdfBytes(2, '<< /Nums [0 << /P (i) >> 1 << /P (ii) >>] >>'));
        expect(
            executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: literalsPath, query: { kind: 'labelRanges' } }),
        ).toEqual({
            kind: 'labelRanges',
            ranges: [
                { pageIndex: 0, prefix: 'i' },
                { pageIndex: 1, prefix: 'ii' },
            ],
        });

        const latePath = join(root, 'late.pdf');
        writeFileSync(latePath, buildSparsePdfBytes(4, '<< /Nums [2 << /S /r >>] >>'));
        expect(
            executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: latePath, query: { kind: 'labelRanges' } }),
        ).toEqual({
            kind: 'labelRanges',
            ranges: [{ pageIndex: 2, style: 'r' }],
        });
        expect(executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: latePath, query: { kind: 'labels' } })).toEqual({
            kind: 'labels',
            labels: ['', '', 'i', 'ii'],
        });

        const absentPath = join(root, 'absent.pdf');
        writeFileSync(absentPath, buildSparsePdfBytes(2));
        expect(
            executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: absentPath, query: { kind: 'labelRanges' } }),
        ).toEqual({ kind: 'labelRanges', ranges: null });

        const emptyPath = join(root, 'empty.pdf');
        writeFileSync(emptyPath, buildSparsePdfBytes(2, '<< /Nums [] >>'));
        expect(
            executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: emptyPath, query: { kind: 'labelRanges' } }),
        ).toEqual({ kind: 'labelRanges', ranges: [] });

        const maxStartPath = join(root, 'max-start.pdf');
        writeFileSync(maxStartPath, buildSparsePdfBytes(2, '<< /Nums [0 << >> 1 << /S /D /P (Max-) /St 4294967295 >>] >>'));
        expect(
            executeDesktopPageOpsRequest(observed, { kind: 'readViewerData', inputPath: maxStartPath, query: { kind: 'labelRanges' } }),
        ).toEqual({
            kind: 'labelRanges',
            ranges: [{ pageIndex: 0 }, { pageIndex: 1, style: 'D', prefix: 'Max-', start: 4_294_967_295 }],
        });

        // Parity between working-copy readCatalog and viewer readViewerData(labelRanges),
        // including malformed surviving entries, Roman/alphabetic/decimal/Unicode, duplicates,
        // case folding, and truncated reverse lookup.
        const parityPdf = ((): Uint8Array => {
            const objects = [
                '<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [-1 << /S /D >> 0 << /P (Cover) >> 1 << /P (Cover) >> 2 << /S /r >> 3 << /S /a /P (Sec-) >> 4 << /S /D /P <FEFF0413043B043004320430002D> /St 4294967295 >> 5 << /S /R /St 4294967295 >> 99 << /S /D >>] >> >>',
                '<< /Type /Pages /Count 6 /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
            ];
            const parts: string[] = ['%PDF-1.7\n'];
            const offsets: number[] = [0];
            let byteOffset = Buffer.byteLength(parts[0]!, 'utf8');
            for (let i = 0; i < objects.length; i += 1) {
                offsets.push(byteOffset);
                const entry = `${i + 1} 0 obj\n${objects[i]}\nendobj\n`;
                parts.push(entry);
                byteOffset += Buffer.byteLength(entry, 'utf8');
            }
            const xrefOffset = byteOffset;
            parts.push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
            for (let i = 1; i <= objects.length; i += 1) {
                parts.push(`${String(offsets[i]).padStart(10, '0')} 00000 n \n`);
            }
            parts.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return new Uint8Array(Buffer.from(parts.join(''), 'utf8'));
        })();
        const parityPath = join(root, 'parity.pdf');
        writeFileSync(parityPath, parityPdf);

        const catalogReply = executeDesktopPageOpsRequest(observed, {
            kind: 'readCatalog',
            inputPath: parityPath,
        }) as { pageLabels?: Array<{ pageIndex: number; style?: string; prefix?: string; start?: number }> };
        const viewerReply = executeDesktopPageOpsRequest(observed, {
            kind: 'readViewerData',
            inputPath: parityPath,
            query: { kind: 'labelRanges' },
        }) as Extract<TPdfViewerData, { kind: 'labelRanges' }>;

        const toRanges = (
            items: ReadonlyArray<{ pageIndex: number; style?: string; prefix?: string; start?: number }>,
        ): IPdfPageLabelRange[] =>
            items.map((item) => ({
                startPage: item.pageIndex + 1,
                style:
                    item.style && (PDF_PAGE_LABEL_STYLE_VALUES as readonly string[]).includes(item.style)
                        ? (item.style as IPdfPageLabelRange['style'])
                        : null,
                prefix: item.prefix ?? '',
                startNumber: item.start ?? 1,
            }));

        const catalogNormalized = normalizePageLabelRanges(toRanges(catalogReply.pageLabels ?? []), 6);
        const viewerNormalized = normalizePageLabelRanges(toRanges(viewerReply.ranges ?? []), 6);
        expect(viewerNormalized).toEqual(catalogNormalized);

        const model = createPageLabelModel(6, viewerNormalized);
        expect(model.labelAt(1)).toBe('Cover');
        expect(model.labelAt(2)).toBe('Cover');
        expect(model.labelAt(3)).toBe('i');
        expect(model.labelAt(4)).toBe('Sec-a');
        expect(model.labelAt(5)).toBe('Глава-4294967295');
        // Duplicate literal resolves to first matching page; case-folded and Unicode lookups work.
        expect(findPageByPageLabelInput('Cover', 6, model)).toBe(1);
        expect(findPageByPageLabelInput('sec-A', 6, model)).toBe(4);
        expect(findPageByPageLabelInput('глава-4294967295', 6, model)).toBe(5);
        // Truncated huge Roman display string resolves safely without hanging.
        expect(findPageByPageLabelInput(`${'M'.repeat(64)}…`, 6, model)).toBe(6);
    });
});
