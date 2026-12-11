import {copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {createCanvas, loadImage} from '@napi-rs/canvas';
import type {Page} from 'puppeteer-core';
import * as pdfjs from 'pdfjs-dist/legacy/build/pdf.mjs';
import {decodePDFRawStream, PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFRawStream, PDFRef, PDFString, rgb} from 'pdf-lib';
import type {PDFObject} from 'pdf-lib';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {describe, expect, it, onTestFinished} from 'vitest';
import {createBlankFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    clickAnnotationTool,
    clickVisibleAnnotationControl,
    selectAllFocusedAnnotationText,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    openAnnotationsTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {clickAsUser, revealForPointer} from '@tests/e2e/electron/helpers/userInput';
const STYLE_UPDATE_TIMEOUT_MS = 20_000;

interface IPoint {
    x: number;
    y: number;
}

async function resolveInkStrokePoints(page: Page): Promise<IPoint[]> {
    await page.evaluate(() => {
        document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host .page_container[data-page="1"]')?.scrollIntoView({
            block: 'center',
            inline: 'center',
        });
    });
    await page.evaluate(async () => {
        await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });

    return page.evaluate(() => {
        const layer = document.querySelector<HTMLElement>(
            '.editor-pane.is-active .workspace-host .page_container[data-page="1"] .pdf-annotation-editor-layer',
        );
        const rect = layer?.getBoundingClientRect();
        if (!rect || rect.width <= 0 || rect.height <= 0) {
            return [];
        }

        return [
            {
                x: rect.left + rect.width * 0.22,
                y: rect.top + rect.height * 0.54,
            },
            {
                x: rect.left + rect.width * 0.3,
                y: rect.top + rect.height * 0.58,
            },
            {
                x: rect.left + rect.width * 0.4,
                y: rect.top + rect.height * 0.55,
            },
        ];
    });
}

async function drawInkStroke(page: Page) {
    const points = await resolveInkStrokePoints(page);
    if (points.length < 2) {
        throw new Error('The annotation layer did not expose drawable client points');
    }

    const start = points[0]!;
    await page.mouse.move(start.x, start.y);
    await page.mouse.down();
    for (const point of points.slice(1)) {
        await page.mouse.move(point.x, point.y, {steps: 8});
    }
    await page.mouse.up();
}

describe('Electron E2E - annotation controls', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: true,
        sessionName: () => `e2e-annotation-controls-${Date.now()}`,
    });

    it('preserves the original normal appearance until a supported semantic edit', async () => {
        // Core61, A1/A5/T4: original r12 857-byte input, not the distinct repository fixture.
        const original = Buffer.from(
            'JVBERi0xLjcKJYGBgYEKCjUgMCBvYmoKPDwKL1R5cGUgL1hPYmplY3QKL1N1YnR5cGUgL0Zvcm0KL0JCb3ggWyAwIDAgMzAwIDQwIF0KL1Jlc291cmNlcyA8PAovRm9udCA8PAovSGVsdiA0IDAgUgo+Pgo+PgovRmlsdGVyIC9GbGF0ZURlY29kZQovTGVuZ3RoIDEwMwo+PgpzdHJlYW0KeJwlyr0OgjAYheFeyjvK1BYcmFv+uql8iTsKRlOjMHj9tDFvcs7yrFTGkDv+7/bGBfQVix7yuJOnRvsRfekdoUEpRRs44ySZOf6wJbIknNseidsKuXPonjHy3T7TXCAvWtkBE9YZMgplbmRzdHJlYW0KZW5kb2JqCgo3IDAgb2JqCjw8Ci9GaWx0ZXIgL0ZsYXRlRGVjb2RlCi9UeXBlIC9PYmpTdG0KL04gNQovRmlyc3QgMjYKL0xlbmd0aCAyNzkKPj4Kc3RyZWFtCnicVVDLasMwELzrK+aYnlZynMchBJy0plBaQmzIIfTg2KoRGCnYSkn/vis5oQ0rIbQzuzuzChIJ0hRTLJZIoRYKcySzKVYrQeXPWYN2VasHQW+mGXBkosQen4K27mI9lFivxR93W/mqc60Yi6AC+ZERgAD3OlRHnPZ6cJe+5gLmMZvedWOqjbvyPMkxlxJLvjw1s9b5oGN+0/HQPHfWCyouJx+/IakEbapBBwT0qrtv7U1dCXqxtWuMbUEHYzM7mHvisWOc969l3mtd6qsPomvPOpQc9aXhTeW4GevZ3YBJbroO596d9JOg5wyTqAAqQfnF5kP0LUObIu77gIRHgYq4hO3NfeyZI2Xzu0j7wOy+Vz6/FP12egplbmRzdHJlYW0KZW5kb2JqCgo4IDAgb2JqCjw8Ci9TaXplIDkKL1Jvb3QgMiAwIFIKL0ZpbHRlciAvRmxhdGVEZWNvZGUKL1R5cGUgL1hSZWYKL0xlbmd0aCA0MQovVyBbIDEgMiAyIF0KL0luZGV4IFsgMCA5IF0KPj4Kc3RyZWFtCnicY2Bg+P+fiYGdgQFEMIIIJhDBzMggABFjYWSUYQDKzGRgAABcagMBCmVuZHN0cmVhbQplbmRvYmoKCnN0YXJ0eHJlZgo2NjUKJSVFT0Y=',
            'base64',
        );
        const evidence = mkdtempSync(join(tmpdir(), 'evb-core61-'));
        const saved = join(evidence, 'original.pdf');
        writeFileSync(saved, original);
        let {page} = sessionFixture.getSession();
        await openPdfInApp(page, saved);
        await waitForViewerInteractive(page);
        const selector = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .pdf-annotation-editor-text-box';
        await page.waitForSelector(selector);
        const originalAnnotationId = await page.$eval(selector, (element) => element.getAttribute('data-annotation-id'));

        async function originalPaint(label: string, bytes = original, blank = false) {
            const box = await page.waitForSelector(selector);
            await revealForPointer(page, box!);
            // Selection grips are app chrome; keep selection mounted while comparing PDF paint.
            const gripPaint = await page.addStyleTag({
                content:
                    '.editor-pane.is-active .pdf-annotation-selection-handle[data-pdf-annotation-resize-handle] { opacity: 0 !important; }',
            });
            try {
                await page.evaluate(async () => {
                    await document.fonts.ready;
                    await new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())));
                });
                const layout = await box!.evaluate((element) => {
                    const container = element.closest('.page_container')!;
                    const viewer = container.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')!;
                    const bounds = viewer.getBoundingClientRect();
                    const selection = window.getSelection();
                    const caret =
                        element.classList.contains('is-editing') && selection?.isCollapsed && selection.rangeCount
                            ? selection.getRangeAt(0).getBoundingClientRect().toJSON()
                            : null;
                    const textColor = getComputedStyle(element).color;
                    return {
                        caret,
                        textColor,
                        box: element.getBoundingClientRect().toJSON(),
                        page: container.getBoundingClientRect().toJSON(),
                        viewport: new DOMRect(
                            bounds.left + viewer.clientLeft,
                            bounds.top + viewer.clientTop,
                            viewer.clientWidth,
                            viewer.clientHeight,
                        ).toJSON(),
                        dpr: devicePixelRatio,
                    };
                });
                expect(
                    layout.box.left >= layout.viewport.left &&
                        layout.box.right <= layout.viewport.right &&
                        layout.box.top >= layout.viewport.top &&
                        layout.box.bottom <= layout.viewport.bottom,
                    'Whole glyph ROI is visible',
                ).toBe(true);
                const screenshot = Buffer.from(await page.screenshot());
                writeFileSync(join(evidence, `${label}-viewport.png`), screenshot);
                const full = await loadImage(screenshot);
                const browserReference = await page.evaluate(
                    async ({data, pageWidth, pageHeight, dpr, expectedVersion, expectedBuild}) => {
                        // The existing vendored public API opens independent bytes, not the live document or raster.
                        const browserPdfjs = Object.getOwnPropertyDescriptor(globalThis, 'pdfjsLib')?.value as typeof pdfjs | undefined;
                        if (
                            !browserPdfjs ||
                            browserPdfjs.version !== expectedVersion ||
                            browserPdfjs.build !== expectedBuild ||
                            typeof browserPdfjs.getDocument !== 'function'
                        ) {
                            throw new Error('Independent Browser PDF.js reference runtime is unavailable or mismatched');
                        }
                        if (browserPdfjs.GlobalWorkerOptions.workerPort !== null) {
                            throw new Error('Independent reference cannot own a shared explicit worker port');
                        }
                        const workerSrc = browserPdfjs.GlobalWorkerOptions.workerSrc;
                        const options = {
                            verbosity: browserPdfjs.VerbosityLevel.ERRORS,
                            standardFontDataUrl: '/pdf/standard_fonts/',
                            cMapUrl: '/pdf/cmaps/',
                            cMapPacked: true,
                            wasmUrl: '/pdf/wasm/',
                            iccUrl: '/pdf/iccs/',
                            useSystemFonts: false,
                            canvasMaxAreaInBytes: 128 * 1024 * 1024,
                        };
                        const task = browserPdfjs.getDocument({
                            data: new Uint8Array(data),
                            ...options,
                        });
                        try {
                            const referencePage = await (await task.promise).getPage(1);
                            const scale = pageWidth / referencePage.getViewport({scale: 1}).width;
                            const viewport = referencePage.getViewport({scale: scale * dpr});
                            const reference = document.createElement('canvas');
                            // Match the opaque page surface and its independently snapped axes.
                            // The editor's CSS text color does not determine canvas antialiasing.
                            reference.width = Math.round(pageWidth * dpr);
                            reference.height = Math.round(pageHeight * dpr);
                            const context = reference.getContext('2d', {alpha: false});
                            if (!context) {
                                throw new Error('Independent Browser reference has no 2D canvas context');
                            }
                            if (typeof context.getContextAttributes !== 'function') {
                                throw new Error('Independent Browser reference context attributes are unavailable');
                            }
                            const contextAttributes = context.getContextAttributes();
                            if (contextAttributes.alpha) {
                                throw new Error('Independent Browser reference alpha does not match public text paint');
                            }
                            await referencePage.render({
                                canvas: reference,
                                transform: [reference.width / viewport.width, 0, 0, reference.height / viewport.height, 0, 0],
                                canvasContext: context,
                                viewport,
                                annotationMode: browserPdfjs.AnnotationMode.ENABLE_FORMS,
                            }).promise;
                            return {
                                png: reference.toDataURL('image/png'),
                                scale,
                                backend: {
                                    version: browserPdfjs.version,
                                    build: browserPdfjs.build,
                                    workerSrc,
                                    options,
                                    requestedAlpha: false,
                                    contextAttributes,
                                    canvasWidth: reference.width,
                                    canvasHeight: reference.height,
                                    viewportWidth: viewport.width,
                                    viewportHeight: viewport.height,
                                    viewportTransform: viewport.transform,
                                    canvasIsDOM: reference instanceof HTMLCanvasElement,
                                    ownerDocumentIsCurrent: reference.ownerDocument === document,
                                },
                            };
                        } finally {
                            await task.destroy();
                        }
                    },
                    {
                        data: Array.from(bytes),
                        pageWidth: layout.page.width,
                        pageHeight: layout.page.height,
                        dpr: layout.dpr,
                        expectedVersion: pdfjs.version,
                        expectedBuild: pdfjs.build,
                    },
                );
                {
                    const scale = browserReference.scale;
                    const referencePng = Buffer.from(browserReference.png.slice('data:image/png;base64,'.length), 'base64');
                    const reference = await loadImage(referencePng);
                    writeFileSync(join(evidence, `${label}-reference.png`), referencePng);
                    writeFileSync(join(evidence, `${label}-reference-backend.json`), JSON.stringify(browserReference.backend, null, 2));
                    // Exclude the original 2pt border and all selection chrome. Compare glyphs,
                    // including horizontal extent and silhouette, in the full-viewport pixels.
                    const inset = 4 * scale;
                    const width = Math.floor((layout.box.width - 2 * inset) * layout.dpr);
                    const height = Math.floor((layout.box.height - 2 * inset) * layout.dpr);
                    const sample = (image: typeof full | typeof reference, x: number, y: number) => {
                        const canvas = createCanvas(width, height);
                        canvas.getContext('2d').drawImage(image, x, y, width, height, 0, 0, width, height);
                        return canvas.getContext('2d').getImageData(0, 0, width, height).data;
                    };
                    const actual = sample(full, (layout.box.left + inset) * layout.dpr, (layout.box.top + inset) * layout.dpr);
                    const expected = sample(
                        reference,
                        (layout.box.left - layout.page.left + inset) * layout.dpr,
                        (layout.box.top - layout.page.top + inset) * layout.dpr,
                    );
                    const lightGlyphs = Math.max(expected[0]!, expected[1]!, expected[2]!) < 160;
                    const points = (pixels: Uint8ClampedArray) => {
                        const result: Array<{
                            x: number;
                            y: number;
                        }> = [];
                        for (let y = 0; y < height; y += 1) {
                            for (let x = 0; x < width; x += 1) {
                                // The collapsed editor caret is chrome, not a glyph. Exclude its exact column in both images.
                                const caretX = layout.caret ? (layout.caret.left - layout.box.left - inset) * layout.dpr : null;
                                if (caretX !== null && x >= Math.floor(caretX) && x <= Math.ceil(caretX)) {
                                    continue;
                                }
                                const offset = (y * width + x) * 4;
                                if (
                                    lightGlyphs
                                        ? Math.min(pixels[offset]!, pixels[offset + 1]!, pixels[offset + 2]!) > 200
                                        : Math.max(pixels[offset]!, pixels[offset + 1]!, pixels[offset + 2]!) < 160
                                ) {
                                    result.push({
                                        x,
                                        y,
                                    });
                                }
                            }
                        }
                        return result;
                    };
                    const liveInk = points(actual);
                    const originalInk = points(expected);
                    if (blank) {
                        expect(originalInk.length, `${label} independent normal appearance is blank`).toBe(0);
                        expect(liveInk.length, `${label} nonempty Contents must not invent glyphs`).toBe(0);
                        return;
                    }
                    expect(originalInk.length, 'Independent original appearance has glyph ink').toBeGreaterThan(0);
                    expect(liveInk.length, 'Live appearance has glyph ink').toBeGreaterThan(0);
                    const bounds = (ink: typeof liveInk) => [
                        Math.min(...ink.map((p) => p.x)),
                        Math.max(...ink.map((p) => p.x)),
                        Math.min(...ink.map((p) => p.y)),
                        Math.max(...ink.map((p) => p.y)),
                    ];
                    const liveBounds = bounds(liveInk);
                    const referenceBounds = bounds(originalInk);
                    writeFileSync(
                        join(evidence, `${label}-glyphs.json`),
                        JSON.stringify({
                            layout,
                            liveBounds,
                            referenceBounds,
                        }),
                    );
                    for (let i = 0; i < 4; i += 1) {
                        expect(
                            Math.abs(liveBounds[i]! - referenceBounds[i]!) / layout.dpr,
                            `${label} glyph extent ${i}, one CSS pixel rounding`,
                        ).toBeLessThanOrEqual(1);
                    }
                    const outside = (from: typeof liveInk, to: typeof liveInk) =>
                        from.filter((a) => !to.some((b) => Math.abs(a.x - b.x) <= layout.dpr && Math.abs(a.y - b.y) <= layout.dpr)).length;
                    expect(outside(liveInk, originalInk), `${label} live glyph silhouette matches original font`).toBe(0);
                    expect(outside(originalInk, liveInk), `${label} original glyph silhouette is complete`).toBe(0);
                }
            } finally {
                try {
                    await gripPaint.evaluate((element) => element.remove());
                } finally {
                    await gripPaint.dispose();
                }
            }
        }
        const normalAppearance = async (bytes: Uint8Array, resolveResources = false) => {
            const pdf = await PDFDocument.load(bytes);
            const annotation = (pdf.getPage(0).node.Annots()?.asArray() ?? [])
                .map((ref) => pdf.context.lookup(ref, PDFDict))
                .find((object) => object.get(PDFName.of('Subtype'))?.toString() === '/FreeText')!;
            const normal = annotation.lookup(PDFName.of('AP'), PDFDict).lookup(PDFName.of('N'));
            if (!(normal instanceof PDFRawStream)) {
                throw new Error('Saved normal appearance is not a stream');
            }
            // Recovery can remap object numbers. Compare the saved resource graph's
            // actual dictionaries and stream bytes, rather than those local numbers.
            const resource = (object: PDFObject | undefined, path = new Set<string>()): unknown => {
                if (!object) {
                    throw new Error('Saved appearance resource graph has a dangling reference');
                }
                if (object instanceof PDFRef) {
                    const key = object.toString();
                    if (path.has(key)) {
                        throw new Error('Saved appearance resource graph has a reference cycle');
                    }
                    return resource(pdf.context.lookup(object), new Set(path).add(key));
                }
                if (object instanceof PDFArray) {
                    return object.asArray().map((value) => resource(value, path));
                }
                if (object instanceof PDFRawStream) {
                    return {
                        dictionary: resource(object.dict, path),
                        bytes: Buffer.from(object.contents),
                    };
                }
                if (object instanceof PDFDict) {
                    return Object.fromEntries(
                        object
                            .entries()
                            .sort(([a], [b]) => a.toString().localeCompare(b.toString()))
                            .map(([key, value]) => [key.toString(), resource(value, path)]),
                    );
                }
                return object.toString();
            };
            const resources = normal.dict.lookup(PDFName.of('Resources'), PDFDict);
            return {
                stream: Buffer.from(normal.contents),
                resources: resolveResources ? resource(resources) : resources.toString(),
                rect: annotation.lookup(PDFName.of('Rect'), PDFArray).toString(),
                contents: annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).asBytes(),
            };
        };
        await originalPaint('untouched');
        await openAnnotationsTab(page);
        await clickAnnotationTool(page, 'Select');
        await clickAsUser(page, selector);
        const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
        await page.keyboard.down(modifier);
        try {
            await page.keyboard.press('c');
        } finally {
            await page.keyboard.up(modifier);
        }
        await originalPaint('selected-copy');
        await clickAsUser(page, selector, {count: 2});
        await page.waitForSelector(`${selector}.is-editing [contenteditable="true"]`);
        await originalPaint('no-op-entry');
        await page.keyboard.press('Escape');
        await originalPaint('escaped');
        expect(readFileSync(saved), 'No-op input leaves original file bytes untouched').toEqual(original);
        await clickAsUser(page, selector, {count: 2});
        await page.waitForSelector(`${selector}.is-editing [contenteditable="true"]`);
        await page.keyboard.down(modifier);
        try {
            await page.keyboard.press('Enter');
        } finally {
            await page.keyboard.up(modifier);
        }
        await originalPaint('unchanged-completion');
        for (const handleSelector of ['[data-pdf-annotation-move-handle]', '[data-pdf-annotation-resize-handle="se"]']) {
            if (handleSelector.includes('resize')) {
                await clickAsUser(page, selector);
            }
            const handle = await page.waitForSelector(handleSelector);
            const point = await revealForPointer(page, handle!);
            await page.mouse.move(point.x, point.y);
            await page.mouse.down();
            await page.mouse.move(point.x + 18, point.y + 8, {steps: 3});
            await page.keyboard.press('Escape');
            await page.mouse.up();
            await originalPaint(handleSelector.includes('resize') ? 'cancelled-resize' : 'cancelled-move');
        }
        const untouched = await normalAppearance(original);
        await clickAnnotationTool(page, 'Draw');
        await drawInkStroke(page);
        await saveViaVisibleToolbar(page, 12_000, saved);
        expect(
            await normalAppearance(readFileSync(saved)),
            'Unrelated ink save preserves untouched AP, Resources, Rect and Contents bytes',
        ).toEqual(untouched);
        await originalPaint('unrelated-ink-save');
        await clickAnnotationTool(page, 'Select');
        await clickAsUser(page, selector, {count: 2});
        await page.waitForSelector(`${selector}.is-editing [contenteditable="true"]`);
        await selectAllFocusedAnnotationText(page);
        await page.keyboard.type('Core61 edited text');
        await page.keyboard.down(modifier);
        try {
            await page.keyboard.press('Enter');
        } finally {
            await page.keyboard.up(modifier);
        }
        await clickVisibleAnnotationControl(page, '.toolbar button[aria-label="Undo"]');
        await page.waitForFunction(
            (boxSelector, annotationId) => {
                const box = document.querySelector(boxSelector);
                return (
                    box?.getAttribute('data-annotation-id') === annotationId &&
                    box.checkVisibility() &&
                    !box.classList.contains('is-editing') &&
                    box.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() === 'Fill probe'
                );
            },
            {},
            selector,
            originalAnnotationId,
        );
        await originalPaint('text-undo-before-save');
        await clickVisibleAnnotationControl(page, '.toolbar button[aria-label="Redo"]');
        await saveViaVisibleToolbar(page, 12_000, saved);
        const edited = await PDFDocument.load(readFileSync(saved));
        const annotation = edited.context.lookup(edited.getPage(0).node.Annots()!.get(0), PDFDict);
        expect(annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText()).toBe('Core61 edited text');
        await originalPaint('saved-edit-stale-proxy', readFileSync(saved));
        await clickVisibleAnnotationControl(page, '.toolbar button[aria-label="Undo"]');
        await page.waitForFunction(
            (boxSelector, annotationId) => {
                const box = document.querySelector(boxSelector);
                return (
                    box?.getAttribute('data-annotation-id') === annotationId &&
                    box.checkVisibility() &&
                    !box.classList.contains('is-editing') &&
                    box.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() === 'Fill probe'
                );
            },
            {},
            selector,
            originalAnnotationId,
        );
        await originalPaint('text-undo-after-save');
        await saveViaVisibleToolbar(page, 12_000, saved);
        const undoneBytes = readFileSync(saved);
        expect(
            await normalAppearance(undoneBytes, true),
            'Save while undone preserves the original AP, resource graph, Rect and Contents bytes',
        ).toEqual(await normalAppearance(original, true));
        await originalPaint('text-undo-saved-stale-proxy', undoneBytes);
        // Open the saved bytes as a distinct document so this actual reopen does
        // not discard the first document's Redo history.
        const historyTabId = await page.$eval('.editor-pane.is-active .tab.is-active[data-tab-id]', (element) =>
            element.getAttribute('data-tab-id'),
        );
        const undoneReopen = join(evidence, 'undone-reopen.pdf');
        writeFileSync(undoneReopen, undoneBytes);
        await openPdfInApp(page, undoneReopen);
        await waitForViewerInteractive(page);
        await openAnnotationsTab(page);
        await originalPaint('text-undo-saved-reopened', undoneBytes);
        await clickAsUser(page, `.tab[data-tab-id="${historyTabId}"]`);
        await waitForViewerInteractive(page);
        await clickVisibleAnnotationControl(page, '.toolbar button[aria-label="Redo"]');
        await saveViaVisibleToolbar(page, 12_000, saved);
        const redone = await PDFDocument.load(readFileSync(saved));
        const redoneAnnotation = redone.context.lookup(redone.getPage(0).node.Annots()!.get(0), PDFDict);
        expect(redoneAnnotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText()).toBe('Core61 edited text');
        await originalPaint('text-redo-after-save', readFileSync(saved));
        const restarted = await sessionFixture.restart({hard: true});
        page = restarted.page;
        await openPdfInApp(restarted.page, saved);
        await waitForViewerInteractive(restarted.page);
        await originalPaint('saved-edit-reopened', readFileSync(saved));
        // Local controls keep the same semantic text while changing only the selected normal appearance.
        for (const mode of ['selected-state', 'blank-state', 'missing-appearance', 'malformed-decode']) {
            const pdf = await PDFDocument.load(original);
            const annotation = pdf.context.lookup(pdf.getPage(0).node.Annots()!.get(0), PDFDict);
            const ap = annotation.lookup(PDFName.of('AP'), PDFDict);
            const normal = ap.get(PDFName.of('N'))!;
            if (mode === 'missing-appearance') {
                annotation.delete(PDFName.of('AP'));
                annotation.set(PDFName.of('DA'), PDFString.of('/Helv 12 Tf 0 0 0 rg'));
            } else {
                const blankStream = pdf.context.stream(mode === 'malformed-decode' ? 'invalid flate bytes' : '', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 300, 40],
                    ...(mode === 'malformed-decode' ? {Filter: 'FlateDecode'} : {}),
                });
                if (mode === 'malformed-decode') {
                    expect(
                        () => decodePDFRawStream(blankStream).decode(),
                        'Malformed normal appearance fixture contains invalid compressed data',
                    ).toThrow(/flate|decode|compression|FCHECK/iu);
                }
                const blankRef = pdf.context.register(blankStream);
                ap.set(
                    PDFName.of('N'),
                    mode === 'malformed-decode'
                        ? blankRef
                        : pdf.context.obj({
                              On: normal,
                              Off: blankRef,
                          }),
                );
                annotation.set(PDFName.of('AS'), PDFName.of(mode === 'selected-state' ? 'On' : 'Off'));
                if (mode !== 'selected-state') {
                    annotation.set(PDFName.of('DA'), PDFString.of('/Helv 12 Tf 0 0 0 rg'));
                }
            }
            const bytes = Buffer.from(await pdf.save());
            const path = join(evidence, `${mode}.pdf`);
            writeFileSync(path, bytes);
            await openPdfInApp(page, path);
            await waitForViewerInteractive(page);
            await originalPaint(mode, bytes, mode === 'blank-state' || mode === 'malformed-decode');
        }
        // Keep PDF annotation order and Multiply against the actual whole-page backdrop.
        for (const mode of ['shape-before-text', 'text-before-shape', 'multiply-stamp-overlap']) {
            const pdf = await PDFDocument.load(original);
            const pdfPage = pdf.getPage(0);
            if (mode === 'multiply-stamp-overlap') {
                pdfPage.drawRectangle({
                    x: 80,
                    y: 580,
                    width: 220,
                    height: 80,
                    color: rgb(1, 0.5, 0.25),
                });
            }
            const annotations = pdfPage.node.Annots()!;
            const text = annotations.get(0);
            const squareAppearance = pdf.context.register(
                pdf.context.stream('q /GS gs 0 0 1 rg 0 0 180 60 re f Q', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 180, 60],
                    Resources: {ExtGState: {GS: {BM: mode === 'multiply-stamp-overlap' ? 'Multiply' : 'Normal'}}},
                }),
            );
            const square = pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Subtype: 'Square',
                    Rect: [90, 590, 270, 650],
                    C: [0, 0, 1],
                    AP: {N: squareAppearance},
                    F: 4,
                }),
            );
            const stampPixels = createCanvas(1, 1);
            stampPixels.getContext('2d').fillStyle = '#00ff00';
            stampPixels.getContext('2d').fillRect(0, 0, 1, 1);
            const stampImage = await pdf.embedPng(stampPixels.toBuffer('image/png'));
            const stampAppearance = pdf.context.register(
                pdf.context.stream('q 40 0 0 40 0 0 cm /Im0 Do Q', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 40, 40],
                    Resources: {XObject: {Im0: stampImage.ref}},
                }),
            );
            const stamp = pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Subtype: 'Stamp',
                    Rect: [140, 600, 180, 640],
                    AP: {N: stampAppearance},
                    F: 4,
                }),
            );
            pdfPage.node.set(
                PDFName.of('Annots'),
                pdf.context.obj(mode === 'shape-before-text' ? [square, stamp, text] : [text, square, stamp]),
            );
            const bytes = Buffer.from(await pdf.save());
            const path = join(evidence, `${mode}.pdf`);
            writeFileSync(path, bytes);
            await openPdfInApp(page, path);
            await waitForViewerInteractive(page);
            const box = await page.waitForSelector(selector);
            await revealForPointer(page, box!);
            const bounds = await box!.evaluate((element) => element.closest('.page_container')!.getBoundingClientRect().toJSON());
            const dpr = await page.evaluate(() => devicePixelRatio);
            const full = await loadImage(Buffer.from(await page.screenshot()));
            const referenceTask = pdfjs.getDocument({
                data: new Uint8Array(bytes),
                ...createPdfjsNodeDocumentOptions(),
            });
            try {
                const referencePage = await (await referenceTask.promise).getPage(1);
                const viewport = referencePage.getViewport({scale: (bounds.width / 600) * dpr});
                const reference = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
                await Reflect.apply(referencePage.render, referencePage, [
                    {
                        canvas: reference,
                        canvasContext: reference.getContext('2d'),
                        viewport,
                        annotationMode: pdfjs.AnnotationMode.ENABLE_FORMS,
                    },
                ]).promise;
                const screenshot = createCanvas(full.width, full.height);
                screenshot.getContext('2d').drawImage(full, 0, 0);

                const rawCanvas = await page.evaluate(
                    ({positions, pageScale, pageBounds, dpr}) => {
                        const canvas = document.querySelector<HTMLCanvasElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container[data-page="1"] .page_canvas canvas',
                        );
                        if (!canvas?.isConnected || !canvas.width || !canvas.height) {
                            throw new Error('Current connected page canvas unavailable');
                        }
                        const bounds = canvas.getBoundingClientRect();
                        const ancestors = [];
                        for (let element: Element | null = canvas; element; element = element.parentElement) {
                            const style = getComputedStyle(element);
                            ancestors.push({
                                tag: element.tagName,
                                className: element.className,
                                opacity: style.opacity,
                                filter: style.filter,
                                mixBlendMode: style.mixBlendMode,
                            });
                        }
                        return {
                            ancestors,
                            samples: positions.map(([x, y]) => {
                                const screenX = pageBounds.left + (x! * pageScale) / dpr;
                                const screenY = pageBounds.top + ((800 - y!) * pageScale) / dpr;
                                const px = Math.round(((screenX - bounds.left) * canvas.width) / bounds.width);
                                const py = Math.round(((screenY - bounds.top) * canvas.height) / bounds.height);
                                return {
                                    x,
                                    y,
                                    rgba: [...canvas.getContext('2d')!.getImageData(px, py, 1, 1).data],
                                };
                            }),
                        };
                    },
                    {
                        positions: [
                            [120, 605],
                            [160, 605],
                            [250, 605],
                            [95, 645],
                        ],
                        pageScale: viewport.scale,
                        pageBounds: bounds,
                        dpr,
                    },
                );
                for (const sample of rawCanvas.samples) {
                    const [px, py] = viewport.convertToViewportPoint(sample.x!, sample.y!);
                    const expected = reference.getContext('2d').getImageData(Math.round(px!), Math.round(py!), 1, 1).data;
                    expect(sample.rgba, `${mode} raw canvas PDF order/backdrop at ${sample.x},${sample.y}`).toEqual([...expected]);
                }
                for (const ancestor of rawCanvas.ancestors) {
                    expect(ancestor.opacity, `${mode} canvas ancestor opacity`).toBe('1');
                    expect(ancestor.filter, `${mode} canvas ancestor filter`).toBe('none');
                    expect(ancestor.mixBlendMode, `${mode} canvas ancestor blend`).toBe('normal');
                }
                writeFileSync(join(evidence, `${mode}-raw-canvas-check.json`), JSON.stringify(rawCanvas, null, 2));
                // Compare two screenshots through the same compositor, at the same canvas position.
                // Direct raw Node pixels differ from Mac compositor output even on the baseline.
                // The reference never detaches or changes the product canvas.
                const referenceCanvas = await page.evaluateHandle(
                    async (png) => {
                        const canvas = document.querySelector<HTMLCanvasElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container[data-page="1"] .page_canvas canvas',
                        );
                        if (!canvas?.isConnected || !canvas.width || !canvas.height) {
                            throw new Error('Current connected page canvas unavailable');
                        }
                        const image = new Image();
                        image.src = png;
                        await image.decode();
                        const replacement = canvas.cloneNode(false) as HTMLCanvasElement;
                        const context = replacement.getContext('2d', canvas.getContext('2d')!.getContextAttributes())!;
                        context.drawImage(image, 0, 0);
                        const parent = canvas.parentNode!;
                        const state = {
                            canvas,
                            replacement,
                            parent,
                            outerHTML: canvas.outerHTML,
                            png: canvas.toDataURL(),
                            next: canvas.nextSibling,
                            rect: canvas.getBoundingClientRect().toJSON(),
                        };
                        const bounds = canvas.getBoundingClientRect();
                        replacement.style.cssText = `all:initial;position:fixed;left:${bounds.left}px;top:${bounds.top}px;width:${bounds.width}px;height:${bounds.height}px;z-index:2147483647;pointer-events:none;`;
                        document.body.appendChild(replacement);
                        return state;
                    },
                    `data:image/png;base64,${reference.toBuffer('image/png').toString('base64')}`,
                );
                let compositedReferenceBytes: Uint8Array;
                try {
                    await referenceCanvas.evaluate(
                        () => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
                    );
                    compositedReferenceBytes = await page.screenshot();
                } finally {
                    const restored = await referenceCanvas.evaluate((state) => {
                        state.replacement.remove();
                        const restored = {
                            sameNode: state.parent.contains(state.canvas),
                            sameOuterHTML: state.canvas.outerHTML === state.outerHTML,
                            samePixels: state.canvas.toDataURL() === state.png,
                            sameNextSibling: state.canvas.nextSibling === state.next,
                            sameRect: JSON.stringify(state.canvas.getBoundingClientRect().toJSON()) === JSON.stringify(state.rect),
                        };
                        return restored;
                    });
                    await referenceCanvas.dispose();
                    expect(restored).toEqual({
                        sameNode: true,
                        sameOuterHTML: true,
                        samePixels: true,
                        sameNextSibling: true,
                        sameRect: true,
                    });
                }
                writeFileSync(join(evidence, `${mode}-composited-reference.png`), compositedReferenceBytes);
                const expectedImage = await loadImage(Buffer.from(compositedReferenceBytes));
                const expectedViewport = createCanvas(expectedImage.width, expectedImage.height);
                expectedViewport.getContext('2d').drawImage(expectedImage, 0, 0);

                for (const [x, y] of [
                    [120, 605],
                    [160, 605],
                    [250, 605],
                    [95, 645],
                ]) {
                    const [px, py] = viewport.convertToViewportPoint(x!, y!);
                    const expected = expectedViewport
                        .getContext('2d')
                        .getImageData(Math.round(bounds.left * dpr + px!), Math.round(bounds.top * dpr + py!), 1, 1).data;
                    const actual = screenshot
                        .getContext('2d')
                        .getImageData(Math.round(bounds.left * dpr + px!), Math.round(bounds.top * dpr + py!), 1, 1).data;
                    expect([...actual], `${mode} PDF order/backdrop at ${x},${y}`).toEqual([...expected]);
                }
                writeFileSync(join(evidence, `${mode}-viewport.png`), screenshot.toBuffer('image/png'));
                writeFileSync(join(evidence, `${mode}-reference.png`), reference.toBuffer('image/png'));
            } finally {
                await referenceTask.destroy();
            }
        }
        // The original fixture and every recorded viewport remain under task TMP for paired proof.
    });

    it('places one text box through sequential keyboard activation and reopens it', async () => {
        const session = sessionFixture.getSession();
        const {page} = session;
        const fixturePath = await createBlankFixturePdf(`annotation-controls-${Date.now()}-keyboard-text.pdf`);
        onTestFinished(() => rmSync(fixturePath, {force: true}));

        await openPdfInApp(page, fixturePath);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await openAnnotationsTab(page);

        let textToolFocused = false;
        for (let attempt = 0; attempt < 32; attempt += 1) {
            const active = await page.evaluate(() => {
                const element = document.activeElement;
                return element instanceof HTMLButtonElement && element.getAttribute('aria-label') === 'Text';
            });
            if (active) {
                textToolFocused = true;
                break;
            }
            await page.keyboard.press('Tab');
        }
        expect(textToolFocused).toBe(true);
        await page.keyboard.press('Enter');
        await page.waitForFunction(
            () => document.querySelector('.editor-pane.is-active .notes-panel .tool-button[data-tool="text"].is-active') !== null,
            {timeout: STYLE_UPDATE_TIMEOUT_MS},
        );

        let layerFocused = false;
        for (let attempt = 0; attempt < 48; attempt += 1) {
            const active = await page.evaluate(
                () => document.activeElement?.matches('.editor-pane.is-active .pdf-annotation-editor-layer') ?? false,
            );
            if (active) {
                layerFocused = true;
                break;
            }
            await page.keyboard.press('Tab');
        }
        expect(layerFocused).toBe(true);
        await page.keyboard.press('Enter');

        const editorSelector = '.editor-pane.is-active .pdf-annotation-editor-text-box.is-editing [contenteditable="true"]';
        await page.waitForSelector(editorSelector, {
            visible: true,
            timeout: STYLE_UPDATE_TIMEOUT_MS,
        });
        await page.keyboard.type('Keyboard text box', {delay: 4});
        const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
        await page.keyboard.down(modifier);
        try {
            await page.keyboard.press('Enter');
        } finally {
            await page.keyboard.up(modifier);
        }
        await page.waitForFunction(
            () => document.querySelector('.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-box"]') !== null,
            {timeout: STYLE_UPDATE_TIMEOUT_MS},
        );
        await saveViaVisibleToolbar(page, 30_000);

        const reopenDirectory = mkdtempSync(join(tmpdir(), 'evb-annotation-keyboard-reopen-'));
        const reopenPath = join(reopenDirectory, 'saved.pdf');
        onTestFinished(() =>
            rmSync(reopenDirectory, {
                recursive: true,
                force: true,
            }),
        );
        copyFileSync(fixturePath, reopenPath);
        const restarted = await sessionFixture.restart({hard: true});
        await openPdfInApp(restarted.page, reopenPath);
        await waitForPdfLoaded(restarted.page);
        await waitForViewerInteractive(restarted.page);
        await openAnnotationsTab(restarted.page);
        await restarted.page.waitForFunction(
            () =>
                Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-box"]',
                    ),
                ).some((element) => element.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() === 'Keyboard text box'),
            {timeout: STYLE_UPDATE_TIMEOUT_MS},
        );
    });

    it('commits completed IME text without a following ordinary input through Save and reopen', async () => {
        const evidence = mkdtempSync(join(tmpdir(), 'evb-completed-composition-'));
        onTestFinished(() =>
            rmSync(evidence, {
                force: true,
                recursive: true,
            }),
        );
        const saved = join(evidence, 'saved.pdf');
        copyFileSync(resolve('tests/fixtures/electron/semtext/asymmetric-frame.pdf'), saved);
        const box = '.editor-pane.is-active .pdf-annotation-editor-text-box';
        const {page} = sessionFixture.getSession();
        await openPdfInApp(page, saved);
        await waitForViewerInteractive(page);
        await openAnnotationsTab(page);
        await clickAnnotationTool(page, 'Select');
        await clickAsUser(page, box, {count: 2});
        await page.waitForSelector(`${box}.is-editing [contenteditable="true"]`, {visible: true});
        await selectAllFocusedAnnotationText(page);
        const cdp = await page.createCDPSession();
        try {
            // Chromium's final input is composing; compositionend has no later input.
            await cdp.send('Input.imeSetComposition', {
                text: 'café',
                selectionStart: 4,
                selectionEnd: 4,
            });
            await cdp.send('Input.insertText', {text: 'café'});
        } finally {
            await cdp.detach();
        }
        await expect.poll(() => page.$eval(`${box} [contenteditable]`, (element) => element.textContent)).toBe('café');
        const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
        await page.keyboard.down(modifier);
        try {
            await page.keyboard.press('Enter');
        } finally {
            await page.keyboard.up(modifier);
        }
        await page.waitForFunction((selector) => !document.querySelector(selector)?.classList.contains('is-editing'), {}, box);
        expect(await page.$eval(box, (element) => element.getAttribute('aria-label'))).toBe('café');
        await saveViaVisibleToolbar(page, 12_000, saved);
        const pdf = await PDFDocument.load(readFileSync(saved));
        const annotation = pdf
            .getPage(0)
            .node.Annots()!
            .asArray()
            .map((ref) => pdf.context.lookup(ref, PDFDict))
            .find((value) => value.get(PDFName.of('Subtype'))?.toString() === '/FreeText')!;
        expect(annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText()).toBe('café');
        const restarted = await sessionFixture.restart({hard: true});
        await openPdfInApp(restarted.page, saved);
        await waitForViewerInteractive(restarted.page);
        await expect.poll(() => restarted.page.$eval(box, (element) => element.getAttribute('aria-label'))).toBe('café');
    });
});
