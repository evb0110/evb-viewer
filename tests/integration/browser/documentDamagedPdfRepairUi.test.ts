import { randomFillSync } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { readEngineEvent } from '@contracts/engine';
import type { Request } from '@contracts/engine.generated';
import { PDF_APPEND_ADMISSION_SCHEMA } from '@contracts/pdfAppendAdmission';
import { PDFDocument } from 'pdf-lib';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { addNote, lifecycle, noteTexts, openPdfFromChooser, readDownloadBytes } from './documentLifecycleTestHelpers';

let engineModule: WebAssembly.Module | undefined;

/** Desktop's verdict for a PDF, from the shared document engine (the same Rust function). */
async function readAppendAdmission(bytes: Uint8Array) {
    engineModule ??= new WebAssembly.Module(await readFile(join(process.cwd(), 'public/wasm/evb-engine.wasm')));
    const state: { memory?: WebAssembly.Memory } = {};
    const view = (ptr: number, len: number) => new Uint8Array(state.memory!.buffer, ptr >>> 0, len >>> 0);
    const exports = new WebAssembly.Instance(engineModule, {
        env: { evb_now_ms: () => performance.now() },
        evb_host: {
            evb_host_random_fill(ptr: number, len: number) {
                randomFillSync(view(ptr, len));
                return 0;
            },
            evb_host_source_len: (index: number) => (index === 0 ? bytes.byteLength : -1),
            evb_host_source_read(index: number, offset: number, ptr: number, len: number) {
                if (index !== 0 || offset < 0 || offset + len > bytes.byteLength) {
                    return -1;
                }
                view(ptr, len).set(bytes.subarray(offset, offset + len));
                return 0;
            },
            evb_host_open: () => -1,
            evb_host_write: () => -1,
            evb_host_move: (_from: number, _fromLen: number, _to: number, toLen: number) => (toLen === 0 ? 0 : -1),
            evb_host_progress: () => undefined,
        },
    }).exports;
    const {
        memory: exportedMemory,
        evb_engine_alloc: alloc,
        evb_engine_free: free,
        evb_engine_run: run,
        evb_engine_output_ptr: outputPtr,
        evb_engine_output_len: outputLen,
    } = exports;
    if (
        !(exportedMemory instanceof WebAssembly.Memory) ||
        typeof alloc !== 'function' ||
        typeof free !== 'function' ||
        typeof run !== 'function' ||
        typeof outputPtr !== 'function' ||
        typeof outputLen !== 'function'
    ) {
        throw new Error('The document engine is missing required exports');
    }
    state.memory = exportedMemory;
    const request: Request = {
        inputs: ['0'],
        scratch: '',
        job: { kind: 'pdf-operation', options: { operation: 'appendAdmission', afterPage: 0 } },
        cores: 1,
    };
    const encoded = new TextEncoder().encode(JSON.stringify(request));
    const pointer = Number(alloc(encoded.byteLength));
    let status: number;
    try {
        view(pointer, encoded.byteLength).set(encoded);
        status = Number(run(pointer, encoded.byteLength));
    } finally {
        free(pointer, encoded.byteLength);
    }
    if (status !== 0) {
        return `failed (${status})`;
    }
    const event = readEngineEvent(new TextDecoder().decode(view(Number(outputPtr()), Number(outputLen())).slice()));
    if (event.type !== 'result' || event.result.kind !== 'pdf-operation') {
        throw new Error(`Unexpected engine reply for appendAdmission: ${JSON.stringify(event)}`);
    }
    return v.parse(PDF_APPEND_ADMISSION_SCHEMA, event.result.report.data, { abortEarly: true }).verdict;
}

const browserPdfRecoveryTimeoutMs = 120_000;

describe('browser PDF open recovery', () => {
    // Behavior contract: a PDF desktop opens and edits after the engine rebuilds its
    // cross-reference table opens and takes edits in the browser too.
    it(
        'rewrites a PDF with a broken startxref on open, so a note saves into it',
        async () => {
            const evidence = process.env.EVB_QPDF_REPAIR_EVIDENCE_DIR;
            if (evidence) {
                await mkdir(evidence, { recursive: true });
            }
            const source = (await readFile(join(process.cwd(), 'tests/fixtures/electron/generated-text.pdf'))).toString('latin1');
            // startxref points into the header line, not at the cross-reference stream.
            const damaged = Buffer.from(`${source.slice(0, source.lastIndexOf('startxref'))}startxref\n9\n%%EOF\n`, 'latin1');
            expect(await readAppendAdmission(damaged)).toBe('repairable');
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1440,
                    height: 900,
                },
            });
            try {
                await openPdfFromChooser(page, {
                    name: 'damaged-startxref.pdf',
                    mimeType: 'application/pdf',
                    buffer: damaged,
                });
                await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30_000 });
                const text = 'Note saved into a repaired PDF';
                await addNote(page, text, {
                    x: 200,
                    y: 200,
                });
                if (evidence) {
                    await page.screenshot({ path: join(evidence, 'annotated.png') });
                }
                const download = page.waitForEvent('download', { timeout: 60_000 });
                await page
                    .getByRole('button', {
                        name: 'Save',
                        exact: true,
                    })
                    .click();
                const saved = new Uint8Array(await readDownloadBytes(await download));
                if (evidence) {
                    await writeFile(join(evidence, 'saved.pdf'), saved);
                }
                // The note was appended to a base whose chain an edit can extend:
                // the saved file takes the next edit, as desktop's would.
                expect(noteTexts(await PDFDocument.load(saved), '/Text')).toContain(text);
                expect(await readAppendAdmission(saved)).toBe('appendable');
                expect(Buffer.from(saved).includes(damaged.subarray(-64))).toBe(false);
            } finally {
                if (evidence) {
                    await page.screenshot({ path: join(evidence, 'terminal.png') });
                }
                if (evidence) {
                    await writeFile(join(evidence, 'terminal.txt'), await page.locator('body').innerText());
                }
                await page.context().close();
            }
        },
        browserPdfRecoveryTimeoutMs,
    );
});
