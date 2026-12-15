import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFRawStream, PDFString } from 'pdf-lib';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { decodeScanCleanupProvenanceStampHex, verifyScanCleanupProvenanceStampHex } from '@evb/scan-cleanup/core/provenanceStamp';
import type { Locator, Page } from 'playwright';
import { expect } from 'vitest';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import { openPdfFromChooser } from './documentLifecycleTestHelpers';

/** Shared by the browser Scan Cleanup workspace suites. */
export const evidenceRoot = resolve(process.env.SC3B_EVIDENCE_DIR ?? `.devkit/parity/sc3b-ui-${String(process.pid)}`);
export const scanCleanupUiTimeoutMs = 120_000;
export const previewImage = '.preview-comparison-layer.is-visible img.preview-pixel:not(.is-outgoing):not(.is-incoming)';
export const cleanedImage = '.cleaned-outputs img.preview-pixel:not(.is-outgoing):not(.is-incoming)';
const browserOnlyReason =
    'In the browser, scan cleanup previews pages but cannot clean up the document yet. Use the desktop app to clean it up.';
const provisionalPageSizeNotice = 'Page size may still change until every page is analyzed.';
export const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

export interface IProbe {
    holdNextBasePreviewPage: number | null;
    heldBasePreview: (() => void) | null;
    placementPointerId: number | null;
    inputs: Array<{
        type: string;
        trusted: boolean;
    }>;
}

export async function installProbe(page: Page) {
    await page.addInitScript(() => {
        // Cache Storage is an OCR prerequisite, not a cleanup prerequisite.
        // Leave Workers, WASM, IndexedDB and the cleanup engine intact.
        Object.defineProperty(window, 'caches', {
            configurable: true,
            value: undefined,
        });
        const probe: IProbe = {
            holdNextBasePreviewPage: null,
            heldBasePreview: null,
            placementPointerId: null,
            inputs: JSON.parse(window.sessionStorage.getItem('sc3b:trusted-inputs') ?? '[]'),
        };
        Reflect.set(window, '__sc3bProbe', probe);
        for (const type of ['pointerdown', 'keydown']) {
            document.addEventListener(
                type,
                (event) => {
                    probe.inputs.push({
                        type,
                        trusted: event.isTrusted,
                    });
                    window.sessionStorage.setItem('sc3b:trusted-inputs', JSON.stringify(probe.inputs));
                },
                true,
            );
        }
        const post = Worker.prototype.postMessage;
        const add = Worker.prototype.addEventListener;
        const remove = Worker.prototype.removeEventListener;
        const basePreviewPages = new WeakMap<Worker, Map<number, number>>();
        const listeners = new WeakMap<object, EventListenerOrEventListenerObject>();
        Worker.prototype.postMessage = function (message, transfer) {
            if (message?.type === 'render-preview' && message.payload.detail === undefined) {
                const pages = basePreviewPages.get(this) ?? new Map<number, number>();
                pages.set(message.id, message.payload.page.sourcePageIndex + 1);
                basePreviewPages.set(this, pages);
            }
            return Reflect.apply(post, this, [message, transfer ?? []]);
        };
        Reflect.set(
            Worker.prototype,
            'addEventListener',
            function (
                this: Worker,
                type: string,
                listener: EventListenerOrEventListenerObject | null,
                options?: boolean | AddEventListenerOptions,
            ) {
                if (!listener) {
                    return;
                }
                if (type !== 'message') {
                    return add.call(this, type, listener, options);
                }
                const wrapped: EventListener = (event) => {
                    const deliver = () => (typeof listener === 'function' ? listener.call(this, event) : listener.handleEvent(event));
                    const reply = (event as MessageEvent).data;
                    if (
                        probe.holdNextBasePreviewPage !== null &&
                        reply?.type === 'render-preview' &&
                        reply.ok === true &&
                        reply.data?.status === 'succeeded' &&
                        basePreviewPages.get(this)?.get(reply.id) === probe.holdNextBasePreviewPage
                    ) {
                        // Hold a real base result, not a progress event or detail tile.
                        probe.holdNextBasePreviewPage = null;
                        probe.heldBasePreview = deliver;
                    } else {
                        deliver();
                    }
                };
                listeners.set(listener, wrapped);
                return add.call(this, type, wrapped, options);
            },
        );
        Reflect.set(
            Worker.prototype,
            'removeEventListener',
            function (
                this: Worker,
                type: string,
                listener: EventListenerOrEventListenerObject | null,
                options?: boolean | EventListenerOptions,
            ) {
                if (!listener) {
                    return;
                }
                return remove.call(this, type, listeners.get(listener) ?? listener, options);
            },
        );
    });
}

// Compare actual painted colors, not token names. Canvas converts the theme's
// oklch/oklab colors to sRGB, including transparent fills over the group surface.
export async function expectSegmentContrast(group: Locator) {
    await expect
        .poll(() =>
            group.getByRole('radio', { checked: true }).evaluate((radio) => {
                const item = radio.closest('label') ?? radio;
                const surface = radio.closest('[role="radiogroup"]')!;
                const other = surface.querySelector('[role="radio"][aria-checked="false"]')!;
                const context = document.createElement('canvas').getContext('2d')!;
                function luminance(color: string) {
                    context.fillStyle = color;
                    context.fillRect(0, 0, 1, 1);
                    const [r, g, b] = Array.from(context.getImageData(0, 0, 1, 1).data, (channel) => {
                        const value = channel / 255;
                        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
                    });
                    return 0.2126 * r! + 0.7152 * g! + 0.0722 * b! + 0.05;
                }
                luminance(getComputedStyle(surface).backgroundColor);
                const background = luminance(getComputedStyle(other.closest('label') ?? other).backgroundColor);
                const fill = luminance(getComputedStyle(item).backgroundColor);
                const label = luminance(getComputedStyle(item.querySelector('[data-slot="label"]') ?? item).color);
                return {
                    distinct: Math.max(fill / background, background / fill) >= 3,
                    readable: Math.max(fill / label, label / fill) >= 4.5,
                };
            }),
        )
        .toEqual({ distinct: true, readable: true });
}

export async function openWorkspace(page: Page, source: Parameters<typeof openPdfFromChooser>[1]) {
    await openPdfFromChooser(page, source);
    await showWorkspace(page);
}

export async function showWorkspace(page: Page) {
    await page.locator('.page_container[data-page="1"] canvas').first().waitFor();
    expect(
        await page
            .getByRole('button', {
                name: 'OCR',
                exact: true,
            })
            .count(),
        'OCR is unavailable in this context',
    ).toBe(0);
    await showScanCleanupSurface(page);
}

export async function showScanCleanupSurface(page: Page) {
    const trigger = page.locator('#editor-global-toolbar-host').getByRole('button', {
        name: 'Scan cleanup',
        exact: true,
    });
    await trigger.waitFor({ timeout: 15_000 });
    await trigger.click();
    await page.locator('.scan-cleanup-surface').waitFor();
}

export async function waitForPixels(page: Page, pageNumber: number, totalPages = 3) {
    await page
        .locator('.page-label .scan-cleanup-stable-width-value')
        .filter({ hasText: `Page ${String(pageNumber)} of ${String(totalPages)}` })
        .waitFor();
    await page.waitForFunction(
        ({ selector, pageNumber }) => {
            const images = [...document.querySelectorAll<HTMLImageElement>(selector)];
            return (
                images.length > 0 &&
                images.every(
                    (image) =>
                        image.complete &&
                        image.naturalWidth > 0 &&
                        image.alt.startsWith(`Cleaned scan preview for page ${String(pageNumber)},`),
                ) &&
                !document.querySelector(
                    '.refresh-indicator, .page-loading-overlay, .preview-loading, .preview-refresh-error, .preview-message.is-error',
                ) &&
                !document.querySelector('.cleaned-outputs .is-incoming, .cleaned-outputs .is-outgoing, .cutter-stage.is-stale-content')
            );
        },
        {
            selector: cleanedImage,
            pageNumber,
        },
        { timeout: 30_000 },
    );
}

export async function pixels(image: Locator) {
    return image.evaluate((element) => {
        const img = element as HTMLImageElement;
        const canvas = document.createElement('canvas');
        canvas.width = img.naturalWidth;
        canvas.height = img.naturalHeight;
        canvas.getContext('2d')!.drawImage(img, 0, 0);
        return canvas.toDataURL('image/png').split(',')[1]!;
    });
}

export async function cleanedPreviewBytes(page: Page) {
    const images = await page.locator(cleanedImage).all();
    return Promise.all(images.map(async (image) => Buffer.from(await pixels(image), 'base64')));
}

export async function cleanedPixels(page: Page) {
    return JSON.stringify((await cleanedPreviewBytes(page)).map(sha256));
}

export async function assertBrowserScope(page: Page) {
    // The workspace detects every page on its own, as desktop does: the
    // control to detect again is offered, and matched page sizes settle.
    await expect
        .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), { timeout: 60_000 })
        .toBe('completed');
    expect(
        await page
            .getByRole('button', {
                name: 'Detect layout for all pages',
                exact: true,
            })
            .isDisabled(),
    ).toBe(false);
    await expect.poll(() => page.getByText(provisionalPageSizeNotice, { exact: true }).count(), { timeout: 30_000 }).toBe(0);
    expect(
        await page
            .locator('.scan-cleanup-toolbar button')
            .filter({ hasText: /^Clean up/u })
            .isDisabled(),
        'browser Scan Cleanup conversion must enable Clean up',
    ).toBe(false);
    expect(await page.getByText(browserOnlyReason, { exact: true }).count()).toBe(0);
    expect(await page.getByText('Aligning page placement', { exact: true }).count()).toBe(0);
    expect(
        await page.evaluate(() => {
            const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
            return api.getAutomationPlatformCapabilities!().scanCleanup?.getSupport() ?? null;
        }),
    ).toEqual({
        preview: true,
        detection: true,
        calibration: true,
        conversion: true,
    });
    const inputs = await page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe).inputs);
    expect(inputs.length).toBeGreaterThan(0);
    expect(
        inputs.every((input) => input.trusted),
        'all pointer and keyboard input is trusted',
    ).toBe(true);
}

export const conversionModes = [
    {
        name: 'B&W',
        radio: 'Black and white',
        outputMode: 'bw',
    },
    {
        name: 'Gray',
        radio: 'Grayscale',
        outputMode: 'grayscale',
    },
    {
        name: 'Color',
        radio: 'Color',
        outputMode: 'color',
    },
    {
        name: 'Auto',
        radio: 'Auto per page',
        outputMode: 'auto',
    },
    {
        name: 'Keep original images',
        radio: 'Original images',
        outputMode: 'auto',
    },
] as const;

type TConversionMode = (typeof conversionModes)[number];

/** Pin geometry through the controls, including the lossless no-resample path. */
export async function prepareConversionSource(page: Page) {
    for (const name of ['Crop each page to its content', 'Match page sizes', 'Skip blank pages']) {
        await page
            .getByRole('checkbox', {
                name,
                exact: true,
            })
            .setChecked(false);
    }
    await select(page, 'Page layout', 'Keep each scan whole');
    const linked = page.getByRole('switch', {
        name: 'Link margins',
        exact: true,
    });
    if ((await linked.getAttribute('aria-checked')) !== 'true') {
        await linked.click();
    }
    const margins = page.getByRole('spinbutton', {
        name: 'All sides (mm)',
        exact: true,
    });
    await margins.click();
    await margins.press('ControlOrMeta+a');
    await margins.press('0');
    await margins.press('Tab');
    expect(await margins.inputValue()).toBe('0');
    const advanced = page.getByRole('button', {
        name: 'Advanced',
        exact: true,
    });
    if ((await advanced.getAttribute('aria-expanded')) !== 'true') {
        await advanced.click();
    }
    await page
        .getByRole('checkbox', {
            name: 'Normalize uneven illumination',
            exact: true,
        })
        .setChecked(false);
    await page
        .getByRole('checkbox', {
            name: 'Automatically correct page curvature (experimental)',
            exact: true,
        })
        .setChecked(false);
    // Layout changes invalidate detection; use its durable terminal state.
    await expect
        .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), { timeout: 60_000 })
        .toBe('completed');
}

interface IImageInventory {
    bits: string | null;
    colorSpace: string | null;
    filter: string | null;
    width: string | null;
    height: string | null;
    imageMask: string | null;
    mask: string | null;
    softMask: IImageInventory | null;
    streamSha256: string;
}

/** Inspect reachable image streams, including images nested in Form XObjects. */
function pageImages(pdf: PDFDocument, resources: PDFDict | undefined) {
    const images: IImageInventory[] = [];
    const seen = new Set<PDFRawStream>();
    const imageInfo = (image: PDFRawStream): IImageInventory => {
        const value = (key: string) => image.dict.lookup(PDFName.of(key))?.toString() ?? null;
        const softMask = image.dict.lookup(PDFName.of('SMask'));
        return {
            bits: value('BitsPerComponent'),
            colorSpace: value('ColorSpace'),
            filter: value('Filter'),
            width: value('Width'),
            height: value('Height'),
            imageMask: value('ImageMask'),
            mask: value('Mask'),
            softMask: softMask instanceof PDFRawStream ? imageInfo(softMask) : null,
            streamSha256: sha256(image.getContents()),
        };
    };
    const visit = (dictionary: PDFDict | undefined) => {
        const objects = dictionary?.lookup(PDFName.of('XObject'));
        if (!(objects instanceof PDFDict)) {
            return;
        }
        for (const ref of objects.values()) {
            const object = pdf.context.lookup(ref);
            if (!(object instanceof PDFRawStream) || seen.has(object)) {
                continue;
            }
            seen.add(object);
            const subtype = object.dict.lookup(PDFName.of('Subtype'))?.toString();
            if (subtype === '/Image') {
                images.push(imageInfo(object));
            }
            if (subtype === '/Form') {
                const nested = object.dict.lookup(PDFName.of('Resources'));
                visit(nested instanceof PDFDict ? nested : dictionary);
            }
        }
    };
    visit(resources);
    return images.sort((a, b) => a.streamSha256.localeCompare(b.streamSha256));
}

export async function inspectConversionPdf(bytes: Uint8Array) {
    const pdf = await PDFDocument.load(bytes);
    const task = getDocument({
        data: Uint8Array.from(bytes),
        useSystemFonts: true,
    });
    try {
        const textPdf = await task.promise;
        const pages = await Promise.all(
            pdf.getPages().map(async (page, index) => {
                const rendered = await textPdf.getPage(index + 1);
                const text = (await rendered.getTextContent()).items.flatMap((item) => ('str' in item ? [item.str] : [])).join('');
                return {
                    mediaBox: page.getMediaBox(),
                    cropBox: page.getCropBox(),
                    rotation: page.getRotation().angle,
                    images: pageImages(pdf, page.node.Resources()),
                    text,
                    annotationCount: page.node.Annots()?.size() ?? 0,
                };
            }),
        );
        const info = pdf.context.lookup(pdf.context.trailerInfo.Info);
        const stamps = [pdf.catalog, info].flatMap((dictionary) => {
            if (!(dictionary instanceof PDFDict)) {
                return [];
            }
            const value = dictionary.lookup(PDFName.of('EVBScanCleanup'));
            return value instanceof PDFString || value instanceof PDFHexString ? [value.decodeText()] : [];
        });
        return {
            pages,
            stamps,
        };
    } finally {
        await task.destroy();
    }
}

export function assertConversionPdf(
    source: Awaited<ReturnType<typeof inspectConversionPdf>>,
    output: Awaited<ReturnType<typeof inspectConversionPdf>>,
    sourceBytes: Uint8Array,
    mode: TConversionMode,
) {
    expect(source.pages).toHaveLength(4);
    expect(output.pages).toHaveLength(4);
    for (const [index, page] of output.pages.entries()) {
        const original = source.pages[index]!;
        for (const box of ['mediaBox', 'cropBox'] as const) {
            for (const dimension of ['x', 'y', 'width', 'height'] as const) {
                // Existing desktop oracle geometry tolerance: 0.5 pt.
                expect(
                    Math.abs(page[box][dimension] - original[box][dimension]),
                    `page ${String(index + 1)} ${box}.${dimension}`,
                ).toBeLessThanOrEqual(0.5);
            }
        }
        expect(page.rotation).toBe(original.rotation);
        // This primary fixture has neither OCR nor annotations. Conversion
        // must not invent either; preservation fixtures have their own lane.
        expect(original.text).toBe('');
        expect(original.annotationCount).toBe(0);
        expect(page.text).toBe(original.text);
        expect(page.annotationCount).toBe(original.annotationCount);
        expect(page.images.length).toBeGreaterThan(0);
        if (mode.name === 'Keep original images') {
            expect(page.images, 'lossless mode preserves each original compressed image stream').toEqual(original.images);
        } else {
            expect(page.images.every((image) => image.softMask === null && image.mask === null)).toBe(true);
            if (mode.name === 'Color') {
                expect(
                    page.images.some((image) => image.imageMask !== 'true'),
                    'a continuous-tone background',
                ).toBe(true);
            }
            for (const image of page.images) {
                if (mode.name === 'B&W') {
                    expect(image.bits).toBe('1');
                }
                if (mode.name === 'Gray') {
                    expect(image.bits).toBe('8');
                    expect(image.colorSpace).toBe('/DeviceGray');
                }
                // Color keeps text as desktop does: a 1-bit stencil, which has
                // no color space, over the continuous-tone background.
                if (mode.name === 'Color' && image.imageMask === 'true') {
                    expect(image.bits).toBe('1');
                    expect(image.colorSpace).toBeNull();
                } else if (mode.name === 'Color') {
                    expect(image.bits).toBe('8');
                    // Desktop retains DeviceGray for an achromatic scan.
                    expect(['/DeviceRGB', '/DeviceGray']).toContain(image.colorSpace);
                }
                if (mode.name === 'Auto') {
                    expect(['1', '8']).toContain(image.bits);
                    expect(['/DeviceGray', '/DeviceRGB']).toContain(image.colorSpace);
                }
            }
        }
    }
    expect(output.stamps, 'one run-level PDF provenance stamp').toHaveLength(1);
    const hex = output.stamps[0]!;
    expect(verifyScanCleanupProvenanceStampHex(hex, { expectedSourceSha256: sha256(sourceBytes) }).status).toBe('valid');
    const stamp = decodeScanCleanupProvenanceStampHex(hex);
    expect(stamp.effectiveOptions.perSourcePage.map((record) => record.sourcePage)).toEqual([1, 2, 3, 4]);
    expect(stamp.pagePlanDigests.map((record) => record.sourcePage)).toEqual([1, 2, 3, 4]);
    expect(
        stamp.outputMappings.map((mapping) => ({
            sourcePage: mapping.sourcePage,
            ordinal: mapping.outputOrdinal,
            excluded: mapping.excluded,
            blank: mapping.blank,
        })),
    ).toEqual(
        [1, 2, 3, 4].map((sourcePage) => ({
            sourcePage,
            ordinal: sourcePage,
            excluded: false,
            blank: false,
        })),
    );
    for (const { options } of stamp.effectiveOptions.perSourcePage) {
        expect(options).toMatchObject({
            preserveOriginalQuality: mode.name === 'Keep original images',
            layoutMode: 'force-single',
            cropContent: false,
            matchPageSize: false,
            normalizeIllumination: false,
        });
        if (mode.name === 'Auto') {
            expect(['auto', 'bw', 'grayscale', 'color', 'mixed']).toContain(options.outputMode);
        } else {
            expect(options.outputMode).toBe(mode.name === 'Keep original images' ? 'color' : mode.outputMode);
        }
        expect(options.experimental.autoDewarp).toBe(false);
    }
    return stamp;
}

export async function select(page: Page, name: string, option: string) {
    await page
        .getByRole('combobox', {
            name,
            exact: true,
        })
        .click();
    await page
        .getByRole('option', {
            name: option,
            exact: true,
        })
        .click();
}

export async function dragPlacementThroughPreviewRebuild(page: Page, control: Locator) {
    // A refit can move the paper between hover and press. Reacquire only
    // the hover, never repeat a press or a drag that failed to take effect.
    await expect
        .poll(async () => {
            const before = await control.boundingBox();
            if (!before) {
                return false;
            }
            await control.hover();
            return control.evaluate((element, origin) => {
                const rect = element.getBoundingClientRect();
                return (
                    element.matches(':hover') &&
                    !element.closest('[inert]') &&
                    Math.abs(rect.left + rect.width / 2 - (origin.x + origin.width / 2)) < 1 &&
                    Math.abs(rect.top + rect.height / 2 - (origin.y + origin.height / 2)) < 1
                );
            }, before);
        })
        .toBe(true);
    const pressed = await control.elementHandle();
    try {
        const target = await pressed.evaluate((element) => {
            const probe = Reflect.get(window, '__sc3bProbe') as IProbe;
            probe.placementPointerId = null;
            element.addEventListener(
                'gotpointercapture',
                (event) => {
                    probe.placementPointerId = (event as PointerEvent).pointerId;
                },
                { once: true },
            );
            const paper = element.closest('.uniform-canvas')!.getBoundingClientRect();
            const content = element.getBoundingClientRect();
            return {
                x: paper.left + paper.width / 2,
                y: content.top + content.height / 2,
            };
        });
        const ownsDrag = () =>
            pressed.evaluate((element) => {
                const { placementPointerId } = Reflect.get(window, '__sc3bProbe') as IProbe;
                return (
                    element.isConnected &&
                    element.classList.contains('is-active') &&
                    placementPointerId !== null &&
                    element.hasPointerCapture(placementPointerId)
                );
            });
        await page.mouse.down();
        try {
            // Snap distance is a fraction of the free space on the fitted paper.
            await page.mouse.move(target.x, target.y, { steps: 8 });
            expect(await ownsDrag(), 'The original placement control captured the physical pointer').toBe(true);

            const refresh = page.locator('.refresh-indicator');
            await refresh.waitFor({ state: 'attached' });
            const delivered = await page.evaluate(() => {
                const probe = Reflect.get(window, '__sc3bProbe') as IProbe;
                const deliver = probe.heldBasePreview;
                probe.heldBasePreview = null;
                deliver?.();
                return deliver !== null;
            });
            expect(delivered, 'Release the completed base render while the pointer is still down').toBe(true);
            await refresh.waitFor({ state: 'detached' });
            expect(await ownsDrag(), 'The same control still owns pointer capture after automatic detail-base recovery').toBe(true);

            const snappedX = await pressed.evaluate((element) => {
                const box = element.parentElement?.querySelector('.placement-snap-anchor.is-nearest')?.getBoundingClientRect();
                return box ? box.left + box.width / 2 : null;
            });
            expect(snappedX).toBeCloseTo(target.x, 0);
        } finally {
            await page.mouse.up();
        }
    } finally {
        await pressed.dispose();
    }
}
