// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { compileWasmBinary, openDocument } from 'evb-pdf-rs';
import { ensurePdfPageIdentityScope, formatPdfMarkedContentDomId } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfTextContent, IPdfViewport } from '@app/types/pdfDocument';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import {
    clearTextLayerTextMapping,
    createTextLayerRangeForSearchOccurrence,
    getCachedTextLayerIndex,
    registerTextLayerTextMapping,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import { buildTextLineBoxesFromTextContent } from '@app/modules/pdf-viewer/engine/annotation-highlight-geometry/buildTextLineBoxesFromTextContent';
import {
    createPdfTextLayer,
    syncPdfTextLayerTransform,
    syncPdfTextLayerTransformFromPageContainer,
    type ICreatePdfTextLayerOptions,
} from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import * as pdfMetricsFontModule from '@app/modules/pdf-viewer/runtime/rendering/pdfMetricsFont';
import { coalescePdfTextLayerContent } from '@pdf-core/pdfTextItems';
import { PDF_SELECTABLE_TEXT_OPTIONS } from '@pdf-core/pdfPageText';
import { isAbortError } from '@contracts/isAbortError';

function createViewport(
    overrides: {
        viewBox?: readonly number[];
        scale?: number;
        userUnit?: number;
        rotation?: number;
        dontFlip?: boolean;
    } = {},
): IPdfViewport {
    return createPdfPageViewport({
        viewBox: overrides.viewBox ?? [0, 0, 612, 792],
        scale: overrides.scale ?? 1.5,
        userUnit: overrides.userUnit ?? 1,
        rotation: overrides.rotation ?? 0,
        dontFlip: overrides.dontFlip ?? false,
    });
}

function createTextLayerContainer(withInheritedScale = false): {
    host: HTMLDivElement;
    container: HTMLDivElement;
} {
    const host = document.createElement('div');
    host.className = 'page_container';
    if (withInheritedScale) {
        host.style.setProperty('--scale-factor', '1.5');
        host.style.setProperty('--user-unit', '1');
        host.style.setProperty('--total-scale-factor', '1.5');
    }
    const container = document.createElement('div');
    container.className = 'text-layer';
    host.append(container);
    document.body.append(host);
    return { host, container };
}

function installCanvasMeasureStub(charWidthAt30Px = 15) {
    const mockCtx = {
        font: '',
        measureText(text: string) {
            return {
                width: text.length * charWidthAt30Px,
                fontBoundingBoxAscent: 24,
                fontBoundingBoxDescent: 6,
            };
        },
    } as unknown as CanvasRenderingContext2D;

    return vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation((contextId: string) => {
        if (contextId === '2d') {
            return mockCtx;
        }
        return null;
    });
}

describe('createPdfTextLayer', () => {
    afterEach(() => {
        document.body.replaceChildren();
        vi.restoreAllMocks();
    });

    it('keeps span text, language, line endings and rotation on the page container', async () => {
        const { container } = createTextLayerContainer();
        const options: ICreatePdfTextLayerOptions = {
            textContentSource: {
                lang: 'en-US',
                styles: {
                    f1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2, vertical: false },
                },
                items: [
                    {
                        str: 'Hello world',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 72, 720],
                        width: 60,
                        height: 12,
                        fontName: 'f1',
                        hasEOL: true,
                    },
                ],
            },
            container,
            viewport: createViewport(),
        };

        const layer = createPdfTextLayer(options);
        await layer.render();

        expect(layer.textDivs).toHaveLength(1);
        expect(layer.textContentItemsStr).toEqual(['Hello world']);
        expect(container.lang).toBe('en-US');
        expect(container.getAttribute('data-main-rotation')).toBe('0');
        expect(container.querySelectorAll('span')).toHaveLength(1);
        expect(container.querySelectorAll('br')).toHaveLength(1);
    });

    it('positions horizontal, rotated, vertical, and non-zero viewBox text items accurately', async () => {
        installCanvasMeasureStub(15);
        const { container } = createTextLayerContainer();
        const viewport = createViewport({ viewBox: [50, 100, 650, 900], scale: 2, rotation: 0 });
        // pageWidth = 600, pageHeight = 800, pageX = 50, pageY = 100, y1 = 900
        const textContent: IPdfTextContent = {
            lang: null,
            styles: {
                horiz: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2, vertical: false },
                vert: { fontFamily: 'serif', ascent: 0.75, descent: -0.25, vertical: true },
                descentOnly: { fontFamily: 'monospace', descent: -0.25, vertical: false },
            },
            items: [
                // Horizontal: x=110 -> (110-50)=60 (10%), y=820 -> (900-820)-10*0.8=72 (9%)
                {
                    str: 'ABCD',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 110, 820],
                    width: 40,
                    height: 10,
                    fontName: 'horiz',
                    hasEOL: false,
                },
                // Rotated 90deg CCW in PDF (reading bottom-to-top -> CSS -90deg)
                // m4 = 200-50 = 150, m5 = 900-500 = 400; fontHeight=10, ascent=8
                // angle = -90deg -> left = 150 + 8*(-1) = 142 (23.67%), top = 400 - 8*0 = 400 (50%)
                {
                    str: 'UP',
                    dir: 'ltr',
                    transform: [0, 10, -10, 0, 200, 500],
                    width: 20,
                    height: 10,
                    fontName: 'horiz',
                    hasEOL: false,
                },
                // Vertical writing mode: angle = 0 + 90deg = +90deg
                // m4 = 350-50 = 300, m5 = 900-700 = 200; fontHeight=20, canvas ascent=0.8 -> fontAscent=16
                // left = 300 + 16*1 = 316 (52.67%), top = 200 - 16*0 = 200 (25%)
                // target advance is item.height = 80; measured at 20px for 4 chars = 4*15*(20/30) = 40 -> scaleX = 2
                {
                    str: 'VERT',
                    dir: 'ttb',
                    transform: [20, 0, 0, 20, 350, 700],
                    width: 20,
                    height: 80,
                    fontName: 'vert',
                    hasEOL: false,
                },
                // Whitespace-only gap item must not be stretched across column gutters
                {
                    str: ' ',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 250, 820],
                    width: 120,
                    height: 10,
                    fontName: 'horiz',
                    hasEOL: false,
                },
                // Single non-whitespace glyph SHOULD still scale to its target advance
                {
                    str: 'X',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 370, 820],
                    width: 10,
                    height: 10,
                    fontName: 'horiz',
                    hasEOL: false,
                },
            ],
        };

        const layer = createPdfTextLayer({ textContentSource: textContent, container, viewport });
        await layer.render();

        const [horizSpan, upSpan, vertSpan, spaceSpan, singleGlyphSpan] = layer.textDivs;
        expect(horizSpan!.style.left).toBe('10%');
        expect(horizSpan!.style.top).toBe('9%');
        expect(horizSpan!.style.getPropertyValue('--font-height')).toBe('10px');
        expect(horizSpan!.style.fontFamily).toBe('sans-serif');
        // measured width = 4 * 15 * (10 / 30) = 20, target = 40 -> scaleX = 2
        expect(horizSpan!.style.getPropertyValue('--scale-x')).toBe('2');
        expect(horizSpan!.style.getPropertyValue('--rotate')).toBe('');
        expect(horizSpan!.getAttribute('role')).toBe('presentation');
        expect(horizSpan!.dir).toBe('ltr');

        expect(upSpan!.style.left).toBe('23.67%');
        expect(upSpan!.style.top).toBe('50%');
        expect(upSpan!.style.getPropertyValue('--rotate')).toBe('-90deg');

        expect(vertSpan!.style.left).toBe('52.67%');
        expect(vertSpan!.style.top).toBe('25%');
        expect(vertSpan!.style.getPropertyValue('--rotate')).toBe('90deg');
        expect(vertSpan!.style.getPropertyValue('--scale-x')).toBe('2');
        expect(vertSpan!.dir).toBe('ttb');

        expect(spaceSpan!.style.getPropertyValue('--scale-x')).toBe('');
        // single 'X': measured = 1 * 15 * (10/30) = 5, target = 10 -> scaleX = 2
        expect(singleGlyphSpan!.style.getPropertyValue('--scale-x')).toBe('2');
    });

    it('falls back to style ascent, style descent, and default 0.8 when Canvas 2D is unavailable', async () => {
        const { container } = createTextLayerContainer();
        const viewport = createViewport({ viewBox: [0, 0, 600, 800], scale: 1, rotation: 0 });
        const textContent: IPdfTextContent = {
            lang: null,
            styles: {
                explicitAscent: { fontFamily: 'sans-serif', ascent: 0.9 },
                descentOnly: { fontFamily: 'monospace', descent: -0.25 },
                bare: { fontFamily: 'serif' },
            },
            items: [
                // y=700 -> m5=100; 10*0.9=9 -> top=91/800 = 11.38%
                {
                    str: 'A',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 60, 700],
                    width: 10,
                    height: 10,
                    fontName: 'explicitAscent',
                    hasEOL: false,
                },
                // y=700 -> m5=100; 16*(1-0.25)=12 -> top=88/800 = 11%
                { str: 'B', dir: 'ltr', transform: [16, 0, 0, 16, 60, 700], width: 10, height: 16, fontName: 'descentOnly', hasEOL: false },
                // y=700 -> m5=100; 10*0.8=8 -> top=92/800 = 11.5%
                { str: 'C', dir: 'ltr', transform: [10, 0, 0, 10, 60, 700], width: 10, height: 10, fontName: 'bare', hasEOL: false },
            ],
        };

        const layer = createPdfTextLayer({ textContentSource: textContent, container, viewport });
        await layer.render();

        expect(layer.textDivs[0]!.style.top).toBe('11.38%');
        expect(layer.textDivs[1]!.style.top).toBe('11%');
        expect(layer.textDivs[2]!.style.top).toBe('11.5%');
    });

    it('preserves negative --scale-x for mirrored RTL glyphs without 180deg rotation even without Canvas 2D', async () => {
        const { container } = createTextLayerContainer();
        const textContent: IPdfTextContent = {
            lang: 'he',
            styles: {
                rtlFont: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 },
            },
            items: [
                {
                    str: 'שלום',
                    dir: 'rtl',
                    transform: [-12, 0, 0, 12, 200, 700],
                    width: 40,
                    height: 12,
                    fontName: 'rtlFont',
                    hasEOL: false,
                },
            ],
        };

        const layer = createPdfTextLayer({
            textContentSource: textContent,
            container,
            viewport: createViewport(),
        });
        await layer.render();

        const span = layer.textDivs[0]!;
        expect(span.dir).toBe('rtl');
        expect(Number.parseFloat(span.style.getPropertyValue('--scale-x'))).toBeLessThan(0);
        expect(span.style.getPropertyValue('--rotate')).toBe('');
    });

    it('maintains 1:1 textDivs/textContentItemsStr alignment across empty items, BRs, and nested marked content', async () => {
        const { container } = createTextLayerContainer();
        const textContent: IPdfTextContent = {
            lang: 'en',
            styles: {
                f1: { fontFamily: 'sans-serif', ascent: 0.8 },
            },
            items: [
                { type: 'endMarkedContent' }, // Unmatched stray endMarkedContent must not throw
                { type: 'beginMarkedContentProps', id: 'p1_mc0' },
                { str: 'First', dir: 'ltr', transform: [12, 0, 0, 12, 72, 720], width: 30, height: 12, fontName: 'f1', hasEOL: false },
                { str: '', dir: 'ltr', transform: [12, 0, 0, 12, 102, 720], width: 0, height: 12, fontName: 'f1', hasEOL: false },
                { str: '', dir: 'ltr', transform: [12, 0, 0, 12, 102, 720], width: 0, height: 12, fontName: 'f1', hasEOL: true },
                { type: 'beginMarkedContent', id: 'p1_mc1' },
                { str: 'Second', dir: 'ltr', transform: [12, 0, 0, 12, 72, 700], width: 36, height: 12, fontName: 'f1', hasEOL: true },
                { type: 'endMarkedContent' },
                { type: 'endMarkedContent' },
            ],
        };

        const layer = createPdfTextLayer({
            textContentSource: textContent,
            container,
            viewport: createViewport(),
        });
        await layer.render();

        expect(layer.textContentItemsStr).toEqual(['First', '', '', 'Second']);
        expect(layer.textDivs).toHaveLength(4);

        const scope = ensurePdfPageIdentityScope(container);
        const outerMc = container.querySelector<HTMLElement>(`#${formatPdfMarkedContentDomId(scope, 'p1_mc0')}`);
        const innerMc = container.querySelector<HTMLElement>(`#${formatPdfMarkedContentDomId(scope, 'p1_mc1')}`);
        expect(outerMc?.classList.contains('markedContent')).toBe(true);
        expect(innerMc?.classList.contains('markedContent')).toBe(true);
        expect(outerMc?.contains(layer.textDivs[0]!)).toBe(true);
        expect(innerMc?.contains(layer.textDivs[3]!)).toBe(true);
        expect(outerMc?.contains(innerMc!)).toBe(true);
        // Empty spans are kept in textDivs for index parity but not mounted into the DOM.
        expect(container.contains(layer.textDivs[1]!)).toBe(false);
        expect(container.contains(layer.textDivs[2]!)).toBe(false);
        expect(container.querySelectorAll('br[role="presentation"]')).toHaveLength(2);

        // Verify compatibility with EVB Viewer's annotation geometry & search highlight consumers
        registerTextLayerTextMapping(container, {
            textDivs: layer.textDivs,
            textContentItemsStr: layer.textContentItemsStr,
        });
        const index = getCachedTextLayerIndex(container);
        expect(index.text).toBe('First\nSecond\n');

        const range = createTextLayerRangeForSearchOccurrence(container, {
            text: 'Second',
            pageMatchIndex: 0,
        });
        expect(range?.toString()).toBe('Second');

        const lineBoxes = buildTextLineBoxesFromTextContent({
            textContent,
            textMapping: {
                textDivs: layer.textDivs,
                textContentItemsStr: layer.textContentItemsStr,
            },
            pageView: [0, 0, 612, 792],
            pageRotation: 0,
        });
        expect(lineBoxes).toHaveLength(2);

        clearTextLayerTextMapping(container);
    });

    it('updates rotation and scale in place without replacing spans or breaking active DOM ranges', async () => {
        const { container: inheritedContainer } = createTextLayerContainer(true);
        const { container: standaloneContainer } = createTextLayerContainer(false);
        const textContent: IPdfTextContent = {
            lang: null,
            styles: { f1: { fontFamily: 'sans-serif', ascent: 0.8 } },
            items: [
                {
                    str: 'Stable selection',
                    dir: 'ltr',
                    transform: [12, 0, 0, 12, 72, 720],
                    width: 80,
                    height: 12,
                    fontName: 'f1',
                    hasEOL: false,
                },
            ],
        };

        const inheritedLayer = createPdfTextLayer({
            textContentSource: textContent,
            container: inheritedContainer,
            viewport: createViewport({ scale: 1.5, rotation: 0 }),
        });
        await inheritedLayer.render();

        // Inherited container must not receive inline scale variables owned by .page_container,
        // and uses transform-based scaling from base unrotated PDF dimensions across all rotations.
        expect(inheritedContainer.style.getPropertyValue('--total-scale-factor')).toBe('');
        expect(inheritedContainer.dataset.textLayerTransformScale).toBe('true');
        expect(inheritedContainer.style.width).toBe('612px');
        expect(inheritedContainer.style.height).toBe('792px');
        expect(inheritedContainer.style.transform).toBe('scale(1.5, 1.5)');
        const originalSpan = inheritedLayer.textDivs[0]!;
        const textNode = originalSpan.firstChild!;
        const range = document.createRange();
        range.setStart(textNode, 0);
        range.setEnd(textNode, 6);

        const onBefore = vi.fn();
        inheritedLayer.update({
            viewport: createViewport({ scale: 2.5, rotation: 90 }),
            onBefore,
        });
        expect(onBefore).toHaveBeenCalledTimes(1);
        expect(inheritedContainer.getAttribute('data-main-rotation')).toBe('90');
        expect(inheritedContainer.style.transform).toBe('scale(2.5, 2.5) rotate(90deg) translateY(-100%)');
        expect(inheritedLayer.textDivs[0]).toBe(originalSpan);
        expect(range.toString()).toBe('Stable');

        inheritedContainer.setAttribute('data-main-rotation', '180');
        expect(syncPdfTextLayerTransform(inheritedContainer, 1224, 1584)).toBe(true);
        expect(inheritedContainer.style.transform).toBe('scale(2, 2) rotate(180deg) translate(-100%, -100%)');

        inheritedContainer.setAttribute('data-main-rotation', '270');
        const inheritedHost = inheritedContainer.parentElement!;
        inheritedHost.style.width = '1584px';
        inheritedHost.style.height = '1224px';
        expect(syncPdfTextLayerTransformFromPageContainer(inheritedHost, inheritedContainer)).toBe(true);
        expect(inheritedContainer.style.transform).toBe('scale(2, 2) rotate(270deg) translateX(-100%)');

        // Standalone container owns and updates its own scale variables.
        const standaloneLayer = createPdfTextLayer({
            textContentSource: textContent,
            container: standaloneContainer,
            viewport: createViewport({ scale: 1.25, userUnit: 2, rotation: 180 }),
        });
        await standaloneLayer.render();
        expect(standaloneContainer.getAttribute('data-main-rotation')).toBe('180');
        expect(standaloneContainer.style.getPropertyValue('--scale-factor')).toBe('1.25');
        expect(standaloneContainer.style.getPropertyValue('--user-unit')).toBe('2');
        expect(standaloneContainer.style.getPropertyValue('--total-scale-factor')).toBe('2.5');

        standaloneLayer.update({ viewport: createViewport({ scale: 2, userUnit: 2, rotation: 270 }) });
        expect(standaloneContainer.getAttribute('data-main-rotation')).toBe('270');
        expect(standaloneContainer.style.getPropertyValue('--scale-factor')).toBe('2');
        expect(standaloneContainer.style.getPropertyValue('--total-scale-factor')).toBe('4');
    });

    it('cooperatively batches coalesced output on 127/128/129/257 boundaries with real task yields, carrying styles, lang, marked parents, bidi, and offsets', async () => {
        installCanvasMeasureStub();

        const makeMarkedTextContent = (textItemCount: number): IPdfTextContent => {
            const items: IPdfTextContent['items'] = [{ type: 'beginMarkedContentProps', id: 'mc_cross_batch' }];
            for (let index = 0; index < textItemCount; index += 1) {
                const isRtl = index % 5 === 0;
                items.push({
                    str: isRtl ? `א${index}` : `W${index}`,
                    dir: isRtl ? 'rtl' : 'ltr',
                    transform: [12, 0, 0, 12, 40, 760 - index * 2],
                    width: 24,
                    height: 12,
                    fontName: 'f1',
                    hasEOL: true,
                });
            }
            items.push({ type: 'endMarkedContent' });
            return {
                lang: 'he',
                styles: { f1: { fontFamily: 'serif', ascent: 0.8 } },
                items,
            };
        };

        // Exact 127 / 128 / 129 / 257 item boundaries (total items including 2 marked-content markers).
        for (const [totalItemCount, expectedYields] of [
            [127, 0],
            [128, 0],
            [129, 1],
            [257, 2],
        ] as const) {
            const textContent = makeMarkedTextContent(totalItemCount - 2);
            expect(textContent.items).toHaveLength(totalItemCount);

            const { container: yieldedContainer } = createTextLayerContainer();
            let yields = 0;
            const sharedScope = 'r03-batch-parity-scope';
            const yieldedLayer = createPdfTextLayer({
                textContentSource: textContent,
                container: yieldedContainer,
                viewport: createViewport(),
                identityScope: sharedScope,
                yieldControl: async () => {
                    yields += 1;
                    await Promise.resolve();
                },
            });
            await yieldedLayer.render();
            expect(yields, `items=${totalItemCount}`).toBe(expectedYields);

            const { container: directContainer } = createTextLayerContainer();
            const directLayer = createPdfTextLayer({
                textContentSource: textContent,
                container: directContainer,
                viewport: createViewport(),
                identityScope: sharedScope,
                yieldControl: () => {},
            });
            await directLayer.render();

            expect(yieldedContainer.lang).toBe('he');
            expect(yieldedContainer.innerHTML).toBe(directContainer.innerHTML);
            expect(yieldedLayer.textContentItemsStr).toEqual(directLayer.textContentItemsStr);
            expect(yieldedLayer.textDivs.map((div) => [div.textContent, div.dir, div.style.fontFamily])).toEqual(
                directLayer.textDivs.map((div) => [div.textContent, div.dir, div.style.fontFamily]),
            );
            const mcScope = ensurePdfPageIdentityScope(yieldedContainer);
            const mc = yieldedContainer.querySelector(`#${formatPdfMarkedContentDomId(mcScope, 'mc_cross_batch')}`);
            expect(mc?.querySelectorAll('span')).toHaveLength(totalItemCount - 2);
            expect(yieldedLayer.textDivs[yieldedLayer.textDivs.length - 1]!.parentElement).toBe(mc);
            expect(yieldedLayer.textDivs[yieldedLayer.textDivs.length - 1]!.style.fontFamily).toBe('serif');

            // Search highlight range across batch boundary resolves identically.
            registerTextLayerTextMapping(yieldedContainer, yieldedLayer);
            registerTextLayerTextMapping(directContainer, directLayer);
            const lastIndex = totalItemCount - 3;
            const lastToken = lastIndex % 5 === 0 ? `א${lastIndex}` : `W${lastIndex}`;
            const yieldedIndex = getCachedTextLayerIndex(yieldedContainer);
            const directIndex = getCachedTextLayerIndex(directContainer);
            expect(yieldedIndex.text).toBe(directIndex.text);
            expect(yieldedIndex.text).toContain(lastToken);
            const range = createTextLayerRangeForSearchOccurrence(yieldedContainer, {
                text: lastToken,
                pageMatchIndex: 0,
            });
            expect(range?.toString()).toBe(lastToken);
            clearTextLayerTextMapping(yieldedContainer);
            clearTextLayerTextMapping(directContainer);
        }

        // Default yieldControl performs a real macrotask yield (not only microtasks) on >128 items.
        const { container: macroContainer } = createTextLayerContainer();
        const macroContent = makeMarkedTextContent(129);
        const macroLayer = createPdfTextLayer({
            textContentSource: macroContent,
            container: macroContainer,
            viewport: createViewport(),
        });
        let microtasksSettledBeforeRender = false;
        let renderFinished = false;
        const macroRender = macroLayer.render().then(() => {
            renderFinished = true;
        });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
        microtasksSettledBeforeRender = !renderFinished;
        await macroRender;
        expect(microtasksSettledBeforeRender).toBe(true);
        expect(macroLayer.textDivs).toHaveLength(129);
    });

    it('aborts promptly during held font load or mid-batch yield without leaking fonts or committing stale DOM', async () => {
        installCanvasMeasureStub();

        // 1. Held font promise: cancel() rejects render() before font resolves and releases late font.
        const fontRelease = vi.fn();
        const fontHold = Promise.withResolvers<pdfMetricsFontModule.ILoadedPdfMetricsFont | null>();
        const ensureFontSpy = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockImplementation(() => fontHold.promise);
        try {
            const { container } = createTextLayerContainer();
            const layer = createPdfTextLayer({
                textContentSource: {
                    lang: 'en',
                    styles: { f1: { fontFamily: 'sans-serif', charWidths: { A: 600 } } },
                    items: [
                        { str: 'A', dir: 'ltr', transform: [12, 0, 0, 12, 72, 720], width: 8, height: 12, fontName: 'f1', hasEOL: false },
                    ],
                },
                container,
                viewport: createViewport(),
            });
            const renderPromise = layer.render();
            await Promise.resolve();
            layer.cancel();
            await expect(renderPromise).rejects.toSatisfy((error: unknown) => isAbortError(error));
            expect(container.childNodes).toHaveLength(0);
            expect(container.lang).toBe('');
            expect(layer.textDivs).toHaveLength(0);
            expect(layer.textContentItemsStr).toHaveLength(0);

            // Resolve the held font late: must immediately release with zero leaked lease.
            fontHold.resolve({
                familyName: 'evb-metrics-late',
                ascender: 800,
                descender: -200,
                spaceAdvance: 250,
                charWidths: new Map([[65, 600]]),
                release: fontRelease,
            });
            await Promise.resolve();
            await Promise.resolve();
            expect(fontRelease).toHaveBeenCalledTimes(1);
        } finally {
            ensureFontSpy.mockRestore();
        }

        // 2. Mid-batch yield cancellation commits zero partial spans to container.
        const { container: cancelContainer } = createTextLayerContainer();
        const yieldEntered = Promise.withResolvers<void>();
        const yieldHold = Promise.withResolvers<void>();
        const largeContent: IPdfTextContent = {
            lang: 'en',
            styles: { f1: { fontFamily: 'sans-serif' } },
            items: Array.from({ length: 140 }, (_, index) => ({
                str: `Item${index}`,
                dir: 'ltr',
                transform: [12, 0, 0, 12, 72, 720 - index * 2],
                width: 40,
                height: 12,
                fontName: 'f1',
                hasEOL: true,
            })),
        };
        const cancelledLayer = createPdfTextLayer({
            textContentSource: largeContent,
            container: cancelContainer,
            viewport: createViewport(),
            yieldControl: () => {
                yieldEntered.resolve();
                return yieldHold.promise;
            },
        });
        const cancelledPromise = cancelledLayer.render();
        await yieldEntered.promise;
        cancelledLayer.cancel();
        await expect(cancelledPromise).rejects.toSatisfy((error: unknown) => isAbortError(error));
        expect(cancelContainer.childNodes).toHaveLength(0);
        expect(cancelContainer.lang).toBe('');
        expect(cancelledLayer.textDivs).toHaveLength(0);
        yieldHold.resolve();

        // Update after cancel is a no-op.
        const rotationBefore = cancelContainer.getAttribute('data-main-rotation');
        cancelledLayer.update({ viewport: createViewport({ rotation: 90 }) });
        expect(cancelContainer.getAttribute('data-main-rotation')).toBe(rotationBefore);

        // Pre-cancelled render rejects immediately.
        const preCancelled = createPdfTextLayer({
            textContentSource: { lang: null, styles: {}, items: [] },
            container: cancelContainer,
            viewport: createViewport(),
        });
        preCancelled.cancel();
        await expect(preCancelled.render()).rejects.toSatisfy((error: unknown) => isAbortError(error));
    });

    it('produces identical strings, item/div offsets, and search highlight ranges on real Rust-backed fixtures across scripts and layouts', async () => {
        installCanvasMeasureStub();
        const repoRoot = resolve(import.meta.dirname, '../../../../../..');
        const [readerWasm, tileWasm] = await Promise.all([
            compileWasmBinary(readFileSync(resolve(repoRoot, 'public/wasm/evb-pdf-reader.wasm'))),
            compileWasmBinary(readFileSync(resolve(repoRoot, 'public/wasm/evb-pdf-tile.wasm'))),
        ]);
        const fixtures = [
            'tests/fixtures/pdf-text/tagged-prose-table.pdf',
            'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf',
            'tests/fixtures/browser/search/foreign-rtl.pdf',
            'tests/fixtures/browser/search/vertical.pdf',
            'tests/fixtures/browser/search/mixed-vertical.pdf',
            'tests/fixtures/pdf-text/adversarial-columns.pdf',
            'tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf',
        ];
        for (const rel of fixtures) {
            const doc = await openDocument({ data: readFileSync(resolve(repoRoot, rel)), readerWasm, tileWasm });
            try {
                const page = await doc.getPage(1);
                const rawContent = (await page.getTextContent({
                    ...PDF_SELECTABLE_TEXT_OPTIONS,
                    textBox: 'view',
                    includeCharMetrics: true,
                })) as IPdfTextContent;
                const coalesced = coalescePdfTextLayerContent(rawContent);
                const viewport = page.getViewport({ scale: 1 }) as IPdfViewport;

                const { container: yieldedContainer } = createTextLayerContainer();
                const { container: baselineContainer } = createTextLayerContainer();

                const sharedFixtureScope = 'r03-fixture-parity-scope';
                const yieldedLayer = createPdfTextLayer({
                    textContentSource: coalesced,
                    container: yieldedContainer,
                    viewport,
                    identityScope: sharedFixtureScope,
                });
                const baselineLayer = createPdfTextLayer({
                    textContentSource: coalesced,
                    container: baselineContainer,
                    viewport,
                    identityScope: sharedFixtureScope,
                    yieldControl: () => {},
                });
                await Promise.all([yieldedLayer.render(), baselineLayer.render()]);

                expect(yieldedLayer.textContentItemsStr, rel).toEqual(baselineLayer.textContentItemsStr);
                expect(yieldedContainer.innerHTML, rel).toBe(baselineContainer.innerHTML);
                registerTextLayerTextMapping(yieldedContainer, yieldedLayer);
                registerTextLayerTextMapping(baselineContainer, baselineLayer);
                const yieldedIndex = getCachedTextLayerIndex(yieldedContainer);
                const baselineIndex = getCachedTextLayerIndex(baselineContainer);
                expect(yieldedIndex.text, rel).toBe(baselineIndex.text);
                const firstWord = yieldedIndex.text.trim().split(/\s+/u)[0];
                if (firstWord && firstWord.length > 0) {
                    const yRange = createTextLayerRangeForSearchOccurrence(yieldedContainer, {
                        text: firstWord,
                        pageMatchIndex: 0,
                    });
                    const bRange = createTextLayerRangeForSearchOccurrence(baselineContainer, {
                        text: firstWord,
                        pageMatchIndex: 0,
                    });
                    expect(yRange?.toString(), rel).toBe(bRange?.toString());
                }
                const pageRotation = page.rotate === 90 || page.rotate === 180 || page.rotate === 270 ? page.rotate : 0;
                const yBoxes = buildTextLineBoxesFromTextContent({
                    textContent: coalesced,
                    textMapping: {
                        textDivs: yieldedLayer.textDivs,
                        textContentItemsStr: yieldedLayer.textContentItemsStr,
                    },
                    pageView: page.view,
                    pageRotation,
                });
                const bBoxes = buildTextLineBoxesFromTextContent({
                    textContent: coalesced,
                    textMapping: {
                        textDivs: baselineLayer.textDivs,
                        textContentItemsStr: baselineLayer.textContentItemsStr,
                    },
                    pageView: page.view,
                    pageRotation,
                });
                expect(yBoxes, rel).toEqual(bBoxes);
                clearTextLayerTextMapping(yieldedContainer);
                clearTextLayerTextMapping(baselineContainer);
            } finally {
                await doc.loadingTask.destroy();
            }
        }
    });

    it('compensates Android WebView textZoom and minimum font size, and updates live on evb:text-zoom-change', async () => {
        const { container } = createTextLayerContainer(true);
        let simulatedTextZoom = 1.15;
        let simulatedMinFloor = 8;

        const originalGetComputedStyle = window.getComputedStyle;
        const mockedGetComputedStyle: typeof window.getComputedStyle = ((element: Element) => {
            const base = originalGetComputedStyle.call(window, element);
            const inlineFontSize = Number.parseFloat((element as HTMLElement).style.fontSize);
            if (!Number.isFinite(inlineFontSize) || inlineFontSize <= 0) {
                return base;
            }
            const effectivePx = Math.max(inlineFontSize, simulatedMinFloor) * simulatedTextZoom;
            return new Proxy(base, {
                get(target, prop, receiver) {
                    if (prop === 'fontSize') {
                        return `${String(effectivePx)}px`;
                    }
                    const value = Reflect.get(target, prop, receiver);
                    return typeof value === 'function' ? value.bind(target) : value;
                },
            });
        }) as typeof window.getComputedStyle;

        const spy = vi.spyOn(window, 'getComputedStyle').mockImplementation(mockedGetComputedStyle);
        try {
            const textContent: IPdfTextContent = {
                lang: 'de',
                styles: { f1: { fontFamily: 'monospace', ascent: 1, descent: -0.001 } },
                items: [
                    {
                        str: 'in syrischer Sprache',
                        dir: 'ltr',
                        transform: [9, 0, 0, 9, 30, 500],
                        width: 120,
                        height: 9,
                        fontName: 'f1',
                        hasEOL: true,
                    },
                    {
                        str: 'Footnote syrischen',
                        dir: 'ltr',
                        transform: [6, 0, 0, 6, 30, 120],
                        width: 90,
                        height: 6,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
            };

            const layer = createPdfTextLayer({
                textContentSource: textContent,
                container,
                viewport: createViewport({ viewBox: [0, 0, 360, 560], scale: 1 }),
            });
            await layer.render();

            // textZoom=1.15, floor=8px -> post-zoom floor is 9.2px; smallest item is 6px -> ceil(9.2/6*100)/100 = 1.54
            expect(container.style.getPropertyValue('--text-zoom')).toBe('1.15');
            expect(container.style.getPropertyValue('--min-font-size')).toBe('1.54');
            expect(container.dataset.hasMinFontSize).toBe('1');

            // Live system font scale change to 2.0 -> post-zoom floor is 16px -> ceil(16/6*100)/100 = 2.67
            simulatedTextZoom = 2;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(container.style.getPropertyValue('--text-zoom')).toBe('2');
            expect(container.style.getPropertyValue('--min-font-size')).toBe('2.67');
            expect(container.dataset.hasMinFontSize).toBe('1');

            // Live system font scale change to 0.85 -> post-zoom floor is 6.8px -> ceil(6.8/6*100)/100 = 1.14
            simulatedTextZoom = 0.85;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(container.style.getPropertyValue('--text-zoom')).toBe('0.85');
            expect(container.style.getPropertyValue('--min-font-size')).toBe('1.14');

            // Text zoom without a minimum font floor leaves --min-font-size unset
            simulatedMinFloor = 0;
            simulatedTextZoom = 1.25;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(container.style.getPropertyValue('--text-zoom')).toBe('1.25');
            expect(container.style.getPropertyValue('--min-font-size')).toBe('');
            expect(container.dataset.hasMinFontSize).toBeUndefined();

            // Returning to 1.0 clears --text-zoom
            simulatedTextZoom = 1;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(container.style.getPropertyValue('--text-zoom')).toBe('');

            // Cancelled layers stop reacting to future text-zoom changes
            layer.cancel();
            simulatedTextZoom = 1.5;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(container.style.getPropertyValue('--text-zoom')).toBe('');
        } finally {
            spy.mockRestore();
        }
    });

    it('applies textZoom and minFontSize compensation to off-DOM staged text layers and keeps listening after mount', async () => {
        // Mirror usePdfPageRenderer off-DOM staging: clone a detached .page_container host
        // with inline --total-scale-factor and render into a detached .text-layer child.
        const detachedHost = document.createElement('div');
        detachedHost.className = 'page_container';
        detachedHost.style.setProperty('--scale-factor', '1.5');
        detachedHost.style.setProperty('--user-unit', '1');
        detachedHost.style.setProperty('--total-scale-factor', '1.5');
        const detachedContainer = document.createElement('div');
        detachedContainer.className = 'text-layer';
        detachedHost.append(detachedContainer);
        expect(detachedContainer.isConnected).toBe(false);

        let simulatedTextZoom = 1.15;
        const simulatedMinFloor = 8;

        const originalGetComputedStyle = window.getComputedStyle;
        const mockedGetComputedStyle: typeof window.getComputedStyle = ((element: Element) => {
            const base = originalGetComputedStyle.call(window, element);
            const inlineFontSize = Number.parseFloat((element as HTMLElement).style.fontSize);
            if (!Number.isFinite(inlineFontSize) || inlineFontSize <= 0) {
                return base;
            }
            const effectivePx = Math.max(inlineFontSize, simulatedMinFloor) * simulatedTextZoom;
            return new Proxy(base, {
                get(target, prop, receiver) {
                    if (prop === 'fontSize') {
                        return `${String(effectivePx)}px`;
                    }
                    const value = Reflect.get(target, prop, receiver);
                    return typeof value === 'function' ? value.bind(target) : value;
                },
            });
        }) as typeof window.getComputedStyle;

        const spy = vi.spyOn(window, 'getComputedStyle').mockImplementation(mockedGetComputedStyle);
        try {
            const textContent: IPdfTextContent = {
                lang: 'de',
                styles: { f1: { fontFamily: 'monospace', ascent: 1, descent: -0.001 } },
                items: [
                    {
                        str: 'in syrischer Sprache',
                        dir: 'ltr',
                        transform: [7.37, 0, 0, 7.37, 30, 500],
                        width: 120,
                        height: 7.37,
                        fontName: 'f1',
                        hasEOL: true,
                    },
                    {
                        str: 'Footnote syrischen',
                        dir: 'ltr',
                        transform: [5.81, 0, 0, 5.81, 30, 120],
                        width: 90,
                        height: 5.81,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
            };

            const layer = createPdfTextLayer({
                textContentSource: textContent,
                container: detachedContainer,
                viewport: createViewport({ viewBox: [0, 0, 360, 560], scale: 1 }),
            });
            await layer.render();

            // Even before mounting, off-DOM staging must apply both --text-zoom and --min-font-size.
            expect(detachedContainer.isConnected).toBe(false);
            expect(detachedContainer.dataset.textLayerTransformScale).toBe('true');
            expect(detachedContainer.style.getPropertyValue('--text-zoom')).toBe('1.15');
            // floor=8*1.15=9.2px, smallest=5.81px -> ceil(9.2/5.81*100)/100 = 1.59
            expect(detachedContainer.style.getPropertyValue('--min-font-size')).toBe('1.59');
            expect(detachedContainer.dataset.hasMinFontSize).toBe('1');

            // A text-zoom event firing while still off-DOM must update in place without detaching the listener.
            simulatedTextZoom = 1.3;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(detachedContainer.style.getPropertyValue('--text-zoom')).toBe('1.3');
            expect(detachedContainer.style.getPropertyValue('--min-font-size')).toBe('1.8');

            // Mount into live DOM and confirm subsequent live updates still apply.
            document.body.append(detachedHost);
            expect(detachedContainer.isConnected).toBe(true);
            simulatedTextZoom = 2;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(detachedContainer.style.getPropertyValue('--text-zoom')).toBe('2');
            expect(detachedContainer.style.getPropertyValue('--min-font-size')).toBe('2.76');

            // Removing from DOM after mount auto-detaches the listener on next event.
            detachedHost.remove();
            simulatedTextZoom = 1.1;
            window.dispatchEvent(new Event('evb:text-zoom-change'));
            expect(detachedContainer.style.getPropertyValue('--text-zoom')).toBe('2');

            layer.cancel();
        } finally {
            detachedHost.remove();
            spy.mockRestore();
        }
    });

    it('fits repeated OCR baselines between rows and reserves space for descenders even after a tall line', async () => {
        const { container } = createTextLayerContainer();
        const rows = [
            { baseline: 90, height: 6 },
            { baseline: 80, height: 9 },
            { baseline: 70, height: 6 },
        ];
        const textContent: IPdfTextContent = {
            lang: 'en',
            styles: { scan: { fontFamily: 'monospace', ascent: 1, descent: -0.001, charWidths: { g: 500, y: 500 } } },
            items: rows.flatMap(({ baseline, height }) =>
                [10, 30].map((x) => ({
                    str: 'gy',
                    dir: 'ltr',
                    transform: [10, 0, 0, height, x, baseline],
                    width: 10,
                    height,
                    fontName: 'scan',
                    hasEOL: x === 30,
                })),
            ),
        };
        const layer = createPdfTextLayer({
            textContentSource: textContent,
            container,
            viewport: createViewport({ viewBox: [0, 0, 100, 100] }),
        });
        await layer.render();
        for (const [index, span] of layer.textDivs.entries()) {
            const baseline = 100 - rows[Math.floor(index / 2)]!.baseline;
            const top = Number.parseFloat(span.style.top);
            const bottom = top + Number.parseFloat(span.style.getPropertyValue('--font-height'));
            expect(top).toBeGreaterThan(baseline - 7.5);
            expect(top).toBeLessThanOrEqual(baseline - 6);
            expect(bottom).toBeGreaterThan(baseline + 1.5);
            expect(bottom).toBeLessThan(baseline + 2.5);
        }
        layer.cancel();
    });

    it('shares an OCR span only while the metrics font places every word at its PDF position', async () => {
        const { container } = createTextLayerContainer();
        const font = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockResolvedValue({
            familyName: 'metrics',
            ascender: 1000,
            descender: -50,
            charWidths: new Map([[97, 500]]),
            spaceAdvance: 250,
            release: () => undefined,
        });
        const item = (str: string, x: number, width: number, hasEOL = false) => ({
            str,
            width,
            hasEOL,
            transform: [10, 0, 0, 10, x, 90],
            height: 10,
            fontName: 'scan',
            dir: 'ltr',
        });
        const layer = createPdfTextLayer({
            textContentSource: {
                lang: 'en',
                styles: { scan: { fontFamily: 'monospace', ascent: 1, descent: -0.001, charWidths: { a: 500 } } },
                items: [item('aa', 10, 10), item(' ', 20, 3), item('a', 23, 5), item(' ', 28, 3), item('aa', 31, 18, true)],
            },
            container,
            viewport: createViewport({ viewBox: [0, 0, 100, 100] }),
        });
        try {
            await layer.render();
            expect(container.textContent).toBe('aa a aa');
            expect(layer.textDivs.filter((span) => span.textContent.trim()).map((span) => span.textContent.trim())).toEqual(['aa a', 'aa']);
            expect(layer.textDivs.at(-1)?.style.left).toBe('31%');
            expect(container.querySelectorAll('br')).toHaveLength(1);
        } finally {
            layer.cancel();
            font.mockRestore();
        }
    });

    it('uses proportional sub-word charWidths for uniform-500 GlyphlessFont OCR layers without altering real monospace fonts', async () => {
        const { container } = createTextLayerContainer();
        const seenSpecs: Array<{ ascent: number; descent: number; charWidths: Readonly<Record<string, number>> }> = [];
        const metricsSpy = vi.spyOn(pdfMetricsFontModule, 'ensurePdfMetricsFont').mockImplementation((_doc, spec) => {
            seenSpecs.push(spec);
            const map = new Map<number, number>();
            for (const [ch, w] of Object.entries(spec.charWidths)) {
                const cp = ch.codePointAt(0);
                if (cp !== undefined) {
                    map.set(cp, w);
                }
            }
            return Promise.resolve({
                familyName: `mock-metrics-${String(seenSpecs.length)}`,
                ascender: Math.round(spec.ascent * 1000),
                descender: Math.round(spec.descent * 1000),
                spaceAdvance: map.get(0x20) ?? 250,
                charWidths: map,
                release: () => undefined,
            });
        });

        try {
            const textContent: IPdfTextContent = {
                lang: 'de',
                styles: {
                    ocr: {
                        fontFamily: 'monospace',
                        ascent: 1,
                        descent: -0.001,
                        charWidths: { '‘': 500, S: 500, y: 500, r: 500, i: 500, s: 500, c: 500, h: 500, e: 500, m: 500, ' ': 500 },
                    },
                    courier: {
                        fontFamily: 'monospace',
                        ascent: 0.75,
                        descent: -0.25,
                        charWidths: { i: 600, m: 600, ' ': 600 },
                    },
                },
                items: [
                    {
                        str: '‘Syrische',
                        dir: 'ltr',
                        transform: [10, 0, 0, 10, 100, 500],
                        width: 48,
                        height: 10,
                        fontName: 'ocr',
                        hasEOL: true,
                    },
                    {
                        str: 'im',
                        dir: 'ltr',
                        transform: [10, 0, 0, 10, 100, 470],
                        width: 12,
                        height: 10,
                        fontName: 'courier',
                        hasEOL: false,
                    },
                ],
            };

            const layer = createPdfTextLayer({
                textContentSource: textContent,
                container,
                viewport: createViewport({ viewBox: [0, 0, 400, 600], scale: 1 }),
            });
            await layer.render();

            expect(seenSpecs).toHaveLength(2);
            const ocrSpec = seenSpecs[0]!;
            const courierSpec = seenSpecs[1]!;

            // GlyphlessFont OCR receives proportional relative weights (narrow ‘ and i, wide m).
            expect(ocrSpec.charWidths['‘']).toBeLessThan(300);
            expect(ocrSpec.charWidths.i).toBeLessThan(350);
            expect(ocrSpec.charWidths.m).toBeGreaterThan(700);
            expect(ocrSpec.charWidths.S).toBeGreaterThan(ocrSpec.charWidths.i!);

            // Real monospace Courier stays strictly 600/600 untouched.
            expect(courierSpec.charWidths.i).toBe(600);
            expect(courierSpec.charWidths.m).toBe(600);

            // Word span width still scales to exact PDF targetAdvance (48px).
            const ocrSpan = container.querySelector('span') as HTMLSpanElement;
            expect(ocrSpan.textContent).toBe('‘Syrische');
            const scaleX = Number.parseFloat(ocrSpan.style.getPropertyValue('--scale-x'));
            const measuredProportionalPx =
                ((ocrSpec.charWidths['‘']! +
                    ocrSpec.charWidths.S! +
                    ocrSpec.charWidths.y! +
                    ocrSpec.charWidths.r! +
                    ocrSpec.charWidths.i! +
                    ocrSpec.charWidths.s! +
                    ocrSpec.charWidths.c! +
                    ocrSpec.charWidths.h! +
                    ocrSpec.charWidths.e!) /
                    1000) *
                10;
            expect(measuredProportionalPx * scaleX).toBeCloseTo(48, 2);
            layer.cancel();
        } finally {
            metricsSpy.mockRestore();
        }
    });

    it('renders only one copy of a coincident overprinted text layer', async () => {
        const container = document.createElement('div');
        const line = 'This layer is drawn twice at the same origin so that search sees it once. '.repeat(3).trimEnd();
        const item = () => ({
            str: line,
            dir: 'ltr',
            transform: [6, 0, 0, 6, 20, 700],
            width: 571.56,
            height: 6,
            fontName: 'f1',
            hasEOL: false,
        });
        const layer = createPdfTextLayer({
            textContentSource: {
                items: [item(), item()],
                styles: { f1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2, vertical: false } },
                lang: null,
            },
            container,
            viewport: createViewport({ viewBox: [0, 0, 612, 792], scale: 1 }),
        });
        await layer.render();
        expect(layer.textDivs).toHaveLength(1);
        expect(container.textContent).toBe(line);
        layer.cancel();
    });
});
