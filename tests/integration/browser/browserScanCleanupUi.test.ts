import {
    createScanCleanupFacingFixture,
    facingInk,
    FACING_FIXTURE_DPI,
    FACING_FIXTURE_INDEX,
    FACING_FIXTURE_PLATE,
    isScanCleanupFacingPreviewReady,
    readScanCleanupFacingPreview,
} from '@tests/helpers/createScanCleanupFacingFixture';
import {createCanvas} from '@napi-rs/canvas';
import {getDocument} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {decodeScanCleanupProvenanceStampHex} from '@evb/scan-cleanup/core/provenanceStamp';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import {join, resolve} from 'node:path';
import {encode} from 'fast-png';
import {PDFDocument} from 'pdf-lib';
import type {BrowserContext, Page} from 'playwright';
import {afterAll, describe, expect, it} from 'vitest';
import {
    collectConsoleProblems,
    lifecycle,
    readDownloadBytes,
    readPersistedDocumentBytes,
    settleActiveOpen,
    waitForOpenFileReady,
} from './documentLifecycleTestHelpers';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import type {IProbe} from './scanCleanupUiTestHelpers';
import {LOCALE_MESSAGES} from '@i18n-app';
import {HOST_TIER_LOW_CPU_MAX, HOST_TIER_LOW_RAM_MAX_GIB} from '@contracts/hostResourceProfile';
import {readScanCleanupEngineWorkerThreads} from '@app/platform/browser-api/scanCleanupEngineWorkerName';
import {
    evidenceRoot,
    scanCleanupUiTimeoutMs,
    previewImage,
    cleanedImage,
    sha256,
    installProbe,
    openWorkspace,
    showWorkspace,
    waitForPixels,
    pixels,
    cleanedPixels,
    cleanedPreviewBytes,
    assertBrowserScope,
    select,
    drag,
    undoRedo,
    conversionModes,
    prepareConversionSource,
    inspectConversionPdf,
    assertConversionPdf,
} from './scanCleanupUiTestHelpers';

async function createFixture(pageScale = 1) {
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
    pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
    for (let pageIndex = 0; pageIndex < 3; pageIndex += 1) {
        const width = 1800 * pageScale;
        const height = 1200 * pageScale;
        const data = new Uint8Array(width * height * 3);
        const paperRow = new Uint8Array(width * 3);
        const inkRow = new Uint8Array(width * 3);
        const markerRow = new Uint8Array(width * 3);
        // Distinct scans, with two text columns and a colored page marker.
        // Integer raster coordinates keep the fixture independent of fonts.
        for (let x = 0; x < width; x += 1) {
            const sourceX = x / pageScale;
            const columnX = sourceX % 900;
            const ink = columnX > 100 && columnX < 760 - pageIndex * 70 && columnX % 43 < 28;
            const marker = sourceX > 100 + pageIndex * 100 && sourceX < 340 + pageIndex * 100;
            const paper = 230 + Math.floor((20 * x) / width);
            for (let channel = 0; channel < 3; channel += 1) {
                const offset = x * 3 + channel;
                paperRow[offset] = paper;
                inkRow[offset] = ink ? 28 + pageIndex * 12 : paper;
                markerRow[offset] = marker ? (channel === pageIndex ? 180 : 40) : paper;
            }
        }
        for (let y = 0; y < height; y += 1) {
            const sourceY = y / pageScale;
            const ink = sourceY > 150 && sourceY < 1000 && sourceY % 54 < 12;
            const marker = sourceY > 50 && sourceY < 120;
            data.set(ink ? inkRow : marker ? markerRow : paperRow, y * width * 3);
        }
        const image = await pdf.embedPng(
            encode({
                width,
                height,
                data,
                channels: 3,
                depth: 8,
            }),
        );
        pdf.addPage([432 * pageScale, 288 * pageScale]).drawImage(image, {
            x: 0,
            y: 0,
            width: 432 * pageScale,
            height: 288 * pageScale,
        });
    }
    const bytes = Buffer.from(await pdf.save());
    await mkdir(evidenceRoot, {recursive: true});
    const evidencePrefix = pageScale === 1 ? '' : 'save-as-';
    await writeFile(join(evidenceRoot, `${evidencePrefix}source.pdf`), bytes);
    await writeFile(
        join(evidenceRoot, `${evidencePrefix}fixture.json`),
        JSON.stringify(
            {
                sha256: sha256(bytes),
                pages: 3,
                raster: [1800 * pageScale, 1200 * pageScale],
                sourceDpi: 300,
            },
            null,
            2,
        ),
    );
    return {
        name: 'sc3b-three-scans.pdf',
        mimeType: 'application/pdf',
        buffer: bytes,
    };
}

// Reuse the full-size fixture across the pixel and geometry checks.
let fixtureOnce: ReturnType<typeof createFixture> | undefined;
const fixture = () => (fixtureOnce ??= createFixture());

const conversionSourcePath = resolve('tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf');
let conversionSourceOnce: Promise<{bytes: Buffer; inspection: Awaited<ReturnType<typeof inspectConversionPdf>>}> | undefined;
const conversionSource = () =>
    (conversionSourceOnce ??= readFile(conversionSourcePath).then(async (bytes) => ({
        bytes,
        inspection: await inspectConversionPdf(bytes),
    })));

const documentRef = (page: Page) =>
    page.evaluate(
        () =>
            (Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi).readActiveWorkspaceStateValues?.<{originalPath: string}>([
                'originalPath',
            ]).originalPath,
    );
// The tab holds a document again, and not the one it held before.
const newDocumentRef = async (page: Page, previous: string | undefined) => {
    const ref = await documentRef(page);
    return typeof ref === 'string' && ref.length > 0 && ref !== previous;
};

// The B&W threshold lives in the real Advanced disclosure. Under B&W it applies
// with no caveat; closing Advanced leaves a badge for a changed value; under
// Grayscale the row stays so a saved value can return to 0, and it says the
// page on screen ignores it. At the narrowest rail, in every locale, the closed
// row keeps its badge and chevron in view and Reset wraps inside the rail; a
// keyboard reset that hides the row keeps focus in Advanced. Ends on Grayscale at 0, as the Gray mode left it.
async function exerciseBwThreshold(page: Page) {
    const advanced = page.getByRole('button', {
        name: 'Advanced',
        exact: true,
    });
    const threshold = page.getByRole('slider', {
        name: 'B&W threshold',
        exact: true,
    });
    const readout = page.locator('[data-bw-threshold-value]');
    const note = page.locator('[data-bw-threshold-note]');
    const badge = page.locator('[data-advanced-badge]');
    await select(page, 'Output', 'Black and white');
    if ((await advanced.getAttribute('aria-expanded')) !== 'true') {
        await advanced.click();
    }
    await threshold.waitFor({state: 'visible'});
    expect(await readout.textContent()).toBe('0');
    await threshold.focus();
    await threshold.press('ArrowRight');
    await threshold.press('ArrowRight');
    await expect.poll(() => readout.textContent()).toBe('+2');
    expect(await threshold.getAttribute('aria-valuenow')).toBe('2');
    expect(await note.count(), 'a B&W page needs no caveat').toBe(0);

    await advanced.click();
    expect(await advanced.getAttribute('aria-expanded')).toBe('false');
    await threshold.waitFor({state: 'hidden'});
    await badge.waitFor({state: 'visible'});
    expect(await badge.textContent()).toBe('B&W threshold: +2');
    // The exact-name locator still resolves: the badge describes, not renames.
    expect(await advanced.getAttribute('aria-describedby')).toBe(await badge.getAttribute('id'));
    expect(await badge.evaluate((element) => getComputedStyle(element).textTransform)).toBe('none');
    const sash = page.locator('[data-scan-settings-sash]');
    const railWidth = Number(await sash.getAttribute('aria-valuenow'));
    await sash.press('Home');
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe('240');
    // Every shipped translation, since the footer's widest label (often Reset)
    // sets its column: the closed row and the Reset button stay inside the rail.
    const footer = page.locator('[data-settings-footer="document"]');
    for (const [locale, messages] of Object.entries(LOCALE_MESSAGES)) {
        await page.evaluate(
            async ({locale, messages}) => {
                const i18n = Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__').$nuxt.$i18n;
                i18n.setLocaleMessage(locale, messages);
                await i18n.setLocale(locale);
                await document.fonts.ready;
            },
            {locale, messages},
        );
        await expect
            .poll(
                () =>
                    footer
                        .locator('[data-reset-document]')
                        .textContent()
                        .then((text) => text?.trim()),
                {message: locale},
            )
            .toBe(messages.scanCleanup.settingsBadges.reset);
        const fit = await footer.evaluate((element) => {
            const right = (target: Element | null) => Math.round(target!.getBoundingClientRect().right);
            const fits = (target: Element) =>
                [target, ...target.querySelectorAll('*')].every((part) => part.scrollWidth <= part.clientWidth + 1);
            const rail = element.closest('.scan-cleanup-options-rail');
            const trigger = element.querySelector('.scan-cleanup-advanced-toggle')!;
            const badge = trigger.querySelector('[data-advanced-badge]')!;
            const reset = element.querySelector('[data-reset-document]')!;
            return {
                badgeInTrigger: right(badge) <= right(trigger),
                badgeTextFits: fits(badge),
                chevronInTrigger: right(trigger.querySelector('.scan-cleanup-advanced-icon')) <= right(trigger),
                triggerInRail: right(trigger) <= right(rail),
                resetInRail: right(reset) <= right(rail),
                resetTextFits: fits(reset),
            };
        });
        expect(fit, `the closed Advanced row and Reset fit the narrowest rail in ${locale}`).toEqual({
            badgeInTrigger: true,
            badgeTextFits: true,
            chevronInTrigger: true,
            triggerInRail: true,
            resetInRail: true,
            resetTextFits: true,
        });
    }
    await page.evaluate(async () => {
        await Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__').$nuxt.$i18n.setLocale('en');
    });
    await expect.poll(() => advanced.count()).toBe(1);
    for (let width = 240; width < railWidth; width += 16) {
        await sash.press('ArrowLeft');
    }
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe(String(railWidth));

    await advanced.click();
    await threshold.waitFor({state: 'visible'});
    expect(await badge.count()).toBe(0);
    await select(page, 'Output', 'Grayscale');
    await expect.poll(() => note.textContent()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');
    expect(await threshold.getAttribute('aria-describedby')).toBe(await note.getAttribute('id'));
    await threshold.focus();
    await threshold.press('ArrowLeft');
    await threshold.press('ArrowLeft');
    // Back at 0, and no page can use it: the row leaves, and keyboard focus
    // moves on to the next Advanced control rather than the page body.
    await threshold.waitFor({state: 'detached'});
    await expect
        .poll(() =>
            page
                .getByRole('checkbox', {
                    name: 'Normalize uneven illumination',
                    exact: true,
                })
                .evaluate((element) => element === document.activeElement),
        )
        .toBe(true);
}

describe('browser Scan Cleanup workspace', () => {
    it('shows the Clean up tooltip only when the button displays just its icon', async () => {
        const context = await lifecycle.browser.newContext({viewport: {width: 1440, height: 800}});
        try {
            const page = await context.newPage();
            await installProbe(page);
            await openWorkspace(page, conversionSourcePath);
            const action = page.getByRole('button', {name: 'Clean up', exact: true});
            const label = action.getByText('Clean up', {exact: true});
            const tooltip = page.locator('.app-tooltip-text').filter({hasText: /^Clean up$/u});
            await expect.poll(() => action.isEnabled(), {timeout: 15_000}).toBe(true);

            await label.waitFor({state: 'visible'});
            await action.hover();
            await expect(tooltip.waitFor({state: 'visible', timeout: 1_500})).rejects.toThrow('Timeout');

            await page.mouse.move(0, 0);
            await page.setViewportSize({width: 580, height: 800});
            await label.waitFor({state: 'hidden'});
            await action.hover();
            await tooltip.waitFor({state: 'visible'});
        } finally {
            await context.close();
        }
    });

    it('aligns a narrow index in Auto/Ink and saves the facing order and per-half placement', async () => {
        const context = await lifecycle.browser.newContext({viewport: {width: 1440, height: 950}});
        try {
            const page = await context.newPage();
            await installProbe(page);
            await openWorkspace(page, {
                name: 'facing-index.pdf',
                mimeType: 'application/pdf',
                buffer: await createScanCleanupFacingFixture(0.5),
            });
            await select(page, 'Output', 'Black and white');
            await expect
                .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), {timeout: 90_000})
                .toBe('completed');

            await page.waitForFunction(isScanCleanupFacingPreviewReady, FACING_FIXTURE_INDEX, {timeout: 30_000});
            const preview = async () =>
                (await page.evaluate(readScanCleanupFacingPreview)).map(({half, png, dpi}) => ({
                    half,
                    dpi,
                    ...facingInk(Buffer.from(png, 'base64'), dpi),
                }));
            const before = await preview();
            expect(before.map(({half}) => half)).toEqual(['left', 'right']);
            const [left, right] = before;
            for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
                expect(left![landmark]).not.toBeNull();
                expect(right![landmark]).not.toBeNull();
                expect(Math.abs(left![landmark]! - right![landmark]!)).toBeLessThan((2 * 72) / 25.4);
            }
            expect(left!.tallestColumnShare).toBeLessThan(0.42);

            const leftControl = page.locator('.placement-control[aria-label*="left half"]');
            await drag(page, leftControl, 16, 0);
            await expect
                .poll(async () => {
                    const placedX = (await preview()).find(({half}) => half === 'left')?.bodyX;
                    return placedX != null && placedX !== left!.bodyX;
                })
                .toBe(true);
            const placed = (await preview()).find(({half}) => half === 'left')!;
            await page.getByRole('radio', {name: 'Right to left', exact: true}).click();
            await page.getByRole('checkbox', {name: 'Skip blank pages', exact: true}).check();
            await expect
                .poll(() =>
                    page
                        .locator('.cleaned-outputs [data-output-half]')
                        .evaluateAll((areas) => areas.map((area) => area.getAttribute('data-output-half'))),
                )
                .toEqual(['right', 'left']);

            const original = await documentRef(page);
            const plateThumbnail = page.locator(
                `.scan-thumbnail-list [data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="${FACING_FIXTURE_PLATE}"])`,
            );
            await plateThumbnail.click({modifiers: ['ControlOrMeta']});
            await page.locator('[data-settings-tab="pages"]').click();
            await page.locator('[data-run-selection]').click();
            await expect.poll(() => newDocumentRef(page, original), {timeout: 120_000}).toBe(true);
            await settleActiveOpen(page);
            await page.getByRole('button', {name: 'Save options', exact: true}).click();
            const [download] = await Promise.all([page.waitForEvent('download'), page.getByRole('menuitem', {name: /^Save As/u}).click()]);
            const savedBytes = await readDownloadBytes(download);
            const saved = await inspectConversionPdf(savedBytes);
            const stamp = decodeScanCleanupProvenanceStampHex(saved.stamps[0]!);
            const indexOptions = stamp.effectiveOptions.perSourcePage.find(({sourcePage}) => sourcePage === FACING_FIXTURE_INDEX)?.options;
            expect(indexOptions).toMatchObject({layoutMode: 'auto', pageAlignment: 'ink', readingOrder: 'rtl', skipBlankPages: true});
            expect(indexOptions?.placementOverrides.left).toBeDefined();
            expect(indexOptions?.placementOverrides.right).toBeUndefined();
            expect(stamp.outputMappings.filter(({sourcePage}) => sourcePage === FACING_FIXTURE_INDEX).map(({half}) => half)).toEqual([
                'right',
                'left',
            ]);
            expect(saved.pages).toHaveLength(4);
            const loadingTask = getDocument({data: Uint8Array.from(savedBytes), ...createPdfjsNodeDocumentOptions()});
            try {
                const pdf = await loadingTask.promise;
                const savedInk = async (source: number, half: 'left' | 'right', dpi = placed.dpi) => {
                    const ordinal = stamp.outputMappings.find((entry) => entry.sourcePage === source && entry.half === half)?.outputOrdinal;
                    expect(ordinal).toBeTypeOf('number');
                    const savedPage = await pdf.getPage(ordinal!);
                    const viewport = savedPage.getViewport({scale: dpi / 72});
                    const canvas = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
                    await savedPage.render({
                        canvas: canvas as unknown as HTMLCanvasElement,
                        canvasContext: canvas.getContext('2d') as unknown as CanvasRenderingContext2D,
                        viewport,
                    }).promise;
                    return facingInk(canvas.toBuffer('image/png'), dpi);
                };
                const printed = await savedInk(FACING_FIXTURE_INDEX, 'left');
                expect(printed.tallestColumnShare).toBeLessThan(0.42);
                for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
                    expect(printed[landmark], JSON.stringify({landmark, printed, placed})).not.toBeNull();
                    expect(Math.abs(printed[landmark]! - placed[landmark]!)).toBeLessThanOrEqual(72 / placed.dpi + 0.15);
                }
                const plate = await savedInk(FACING_FIXTURE_PLATE, 'right', FACING_FIXTURE_DPI);
                expect(plate.tallestColumnShare).toBeGreaterThan(0.5);
                expect(plate.bodyX).not.toBeNull();
            } finally {
                await loadingTask.destroy();
            }
        } finally {
            await context.close();
        }
    });

    // One source journey, five independently timed output contracts. Keep the
    // source surface mounted so layout analysis belongs to the document once.
    describe('conversion modes', {concurrent: false}, () => {
        let context: BrowserContext;
        let page: Page;
        let problems: string[];
        let sourceBytes: Buffer;
        let source: Awaited<ReturnType<typeof inspectConversionPdf>>;
        let sourceRef: string;
        let sourceTabId: string;
        let tabCount: number;

        afterAll(async () => {
            await context?.close();
        });

        // Saved PDF bytes are the outcome; a successful preview is insufficient.
        it.each(conversionModes)(
            'converts $name scans into a new tab and preserves the source document',
            async (mode) => {
                // The page is shared, its console is not: each mode answers only
                // for the problems logged while it ran, so an earlier mode's
                // failure is reported once, by that mode.
                problems?.splice(0);
                // Existing UI helpers use expect.poll, which belongs inside a
                // test. The first mode prepares the one source shared by the suite.
                if (!context) {
                    const setupStartedAt = performance.now();
                    context = await lifecycle.browser.newContext({
                        viewport: {
                            width: 1440,
                            height: 1000,
                        },
                    });
                    page = await context.newPage();
                    problems = collectConsoleProblems(page);
                    await installProbe(page);
                    ({bytes: sourceBytes, inspection: source} = await conversionSource());
                    expect(source.pages).toHaveLength(4);
                    await openWorkspace(page, conversionSourcePath);
                    // Set geometry before waiting for detection, rather than waiting
                    // for default geometry and immediately invalidating its analysis.
                    await prepareConversionSource(page);
                    await assertBrowserScope(page);
                    sourceRef = (await documentRef(page))!;
                    expect(sourceRef).toBeTypeOf('string');
                    sourceTabId = (await page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id'))!;
                    expect(sourceTabId).toBeTruthy();
                    tabCount = await page.locator('.tab[data-tab-id]').count();
                    const setupMs = Math.round(performance.now() - setupStartedAt);
                    console.info('Scan Cleanup conversion setup timing', JSON.stringify({setupMs}));
                    await mkdir(evidenceRoot, {recursive: true});
                    await writeFile(join(evidenceRoot, 'conversion-setup.json'), JSON.stringify({setupMs}, null, 2));
                }
                const modeDirectory = join(evidenceRoot, `conversion-${mode.name.toLowerCase().replaceAll(' ', '-')}`);
                await mkdir(modeDirectory, {recursive: true});
                const startedAt = performance.now();
                const timings: Record<string, number> = {};
                const observations: Record<string, unknown> = {
                    mode: mode.name,
                    timings,
                };
                try {
                    observations.sourceSha256 = sha256(sourceBytes);
                    await select(page, 'Output', mode.radio);
                    timings.optionsMs = Math.round(performance.now() - startedAt);
                    const cleanUp = page.locator('.scan-cleanup-toolbar button').filter({hasText: /^Clean up/u});
                    observations.beforeRun = {
                        detection: await page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'),
                        selectedMode: mode.name,
                        cleanUpDisabled: await cleanUp.isDisabled(),
                        disabledReason: await page.locator('[data-run-disabled-reason]').allTextContents(),
                        sourceRef,
                        sourceTabId,
                        tabCount,
                    };
                    await page.screenshot({path: join(modeDirectory, 'before-run.png')});
                    console.info('Browser Scan Cleanup conversion ready', JSON.stringify(observations.beforeRun));
                    await assertBrowserScope(page);
                    await cleanUp.click();
                    const meter = page.locator('.scan-cleanup-run-meter [role="progressbar"]');
                    await meter.waitFor({state: 'visible'});
                    observations.progress = {
                        text: await meter.getAttribute('aria-valuetext'),
                        cancelOrFinishing: await page.locator('.scan-cleanup-toolbar-primary-action').innerText(),
                    };
                    expect(observations.progress).toMatchObject({cancelOrFinishing: expect.stringMatching(/Cancel|Finishing/u)});
                    await page.screenshot({path: join(modeDirectory, 'progress.png')});
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count(), {timeout: 60_000}).toBe(tabCount + 1);
                    await expect.poll(() => newDocumentRef(page, sourceRef), {timeout: 30_000}).toBe(true);
                    await settleActiveOpen(page);
                    timings.outputReadyMs = Math.round(performance.now() - startedAt);
                    const outputTab = page.locator('.tab.is-active[data-tab-id]');
                    const outputTabId = await outputTab.getAttribute('data-tab-id');
                    expect(outputTabId).not.toBe(sourceTabId);
                    expect(await outputTab.innerText()).toContain('cleaned');
                    const outputRef = await documentRef(page);
                    // Compare the same persisted bytes by digest in the browser,
                    // avoiding a large number[] transfer through Playwright.
                    const persistedSha256 = Buffer.from(await readPersistedDocumentBytes(page, outputRef!, true)).toString('hex');
                    timings.persistedReadMs = Math.round(performance.now() - startedAt);
                    // Exercise the user's normal Save As/download route as well as IDB.
                    const downloading = page.waitForEvent('download');
                    await page
                        .getByRole('button', {
                            name: 'Save options',
                            exact: true,
                        })
                        .click();
                    await page.getByRole('menuitem', {name: /^Save As/u}).click();
                    const download = await downloading;
                    expect(download.suggestedFilename()).toMatch(/cleaned.*\.pdf$/u);
                    const outputPath = join(modeDirectory, 'output.pdf');
                    await download.saveAs(outputPath);
                    const savedBytes = await readFile(outputPath);
                    timings.savedMs = Math.round(performance.now() - startedAt);
                    expect(savedBytes.byteLength).toBeGreaterThan(0);
                    expect(sha256(savedBytes), 'Save As downloads the completed conversion bytes').toBe(persistedSha256);
                    const output = await inspectConversionPdf(savedBytes);
                    const stamp = assertConversionPdf(source, output, sourceBytes, mode);
                    observations.output = {
                        outputRef,
                        outputTabId,
                        bytes: savedBytes.byteLength,
                        sha256: sha256(savedBytes),
                        ...output,
                        stamp,
                    };
                    await page.screenshot({path: join(modeDirectory, 'output-tab.png')});
                    // Closing the saved result returns to the still-mounted source.
                    // Done would unmount Scan Cleanup and needlessly detect it again.
                    await page.locator(`.tab[data-tab-id="${outputTabId}"] .tab-close`).click();
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count()).toBe(tabCount);
                    await expect.poll(() => documentRef(page), {timeout: 30_000}).toBe(sourceRef);
                    await page.locator('.scan-cleanup-surface').waitFor({state: 'visible'});
                    // Exercise the source controls after every result, including the
                    // final mode, without tearing down its completed detection.
                    const advanced = page.getByRole('button', {
                        name: 'Advanced',
                        exact: true,
                    });
                    if (mode.name === 'Keep original images') {
                        expect(await advanced.count()).toBe(0);
                        await page.locator('[data-settings-tab="pages"]').click();
                        await page.locator('[data-settings-tab-panel="pages"]').waitFor({state: 'visible'});
                        await page.locator('[data-settings-tab="document"]').click();
                        await page.locator('[data-settings-tab-panel="document"]').waitFor({state: 'visible'});
                    } else {
                        if (mode.name === 'Gray') {
                            await exerciseBwThreshold(page);
                            await page.screenshot({path: join(modeDirectory, 'bw-threshold.png')});
                        }
                        await advanced.click();
                        expect(await advanced.getAttribute('aria-expanded')).toBe('false');
                        await advanced.click();
                        expect(await advanced.getAttribute('aria-expanded')).toBe('true');
                    }
                    expect(
                        Buffer.from(await readPersistedDocumentBytes(page, sourceRef, true)).toString('hex'),
                        'source bytes stay unchanged',
                    ).toBe(sha256(sourceBytes));
                    await assertBrowserScope(page);
                    if (mode.name === 'Keep original images') {
                        // Finish the journey by reading the source again. Earlier
                        // modes leave its settled Scan Cleanup surface mounted.
                        await page
                            .getByRole('button', {
                                name: 'Back',
                                exact: true,
                            })
                            .click();
                        await settleActiveOpen(page);
                        await page
                            .locator('.page_container[data-page="1"][data-page-raster="current"] canvas')
                            .first()
                            .waitFor({state: 'visible'});
                    }
                    await page.screenshot({path: join(modeDirectory, 'source-still-usable.png')});
                    expect(problems).toEqual([]);
                    timings.totalMs = Math.round(performance.now() - startedAt);
                    console.info(
                        'Scan Cleanup conversion timing',
                        JSON.stringify({
                            mode: mode.name,
                            ...timings,
                        }),
                    );
                } catch (error) {
                    observations.failure = error instanceof Error ? error.message : String(error);
                    // A failed capture must not replace the failure it records.
                    await page.screenshot({path: join(modeDirectory, 'failure.png')}).catch(() => undefined);
                    throw error;
                } finally {
                    await writeFile(join(modeDirectory, 'observations.json'), JSON.stringify(observations, null, 2));
                    await writeFile(join(modeDirectory, 'console.json'), JSON.stringify(problems, null, 2));
                    const inputs = await page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe | undefined)?.inputs ?? []);
                    await writeFile(join(modeDirectory, 'input.json'), JSON.stringify(inputs, null, 2));
                }
            },
            scanCleanupUiTimeoutMs,
        );
    });

    // T1/T6: Save As retains document settings and Recent reopens the saved identity.
    it(
        'retains the page override after Save As and reopening the saved Recent document',
        async () => {
            const startedAt = performance.now();
            const timings: Array<{
                phase: string;
                stepMs: number;
                elapsedMs: number;
            }> = [];
            let previousPhaseAt = startedAt;
            const recordPhase = (phase: string) => {
                const now = performance.now();
                const timing = {
                    phase,
                    stepMs: Math.round(now - previousPhaseAt),
                    elapsedMs: Math.round(now - startedAt),
                };
                previousPhaseAt = now;
                timings.push(timing);
                // Emit immediately: a whole-test timeout may never reach catch.
                console.info('Scan Cleanup Save As timing', JSON.stringify(timing));
            };
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            const observations: Array<{
                stage: string;
                pageNumber: number;
                outputMode: string;
                documentGrayscale: string | null;
                previewSha256: string;
            }> = [];
            const observePage = async (stage: string, pageNumber: number, expectedMode: string) => {
                await page.locator(`.scan-thumbnail-rail [data-thumbnail-page="${String(pageNumber)}"]`).click();
                await page.locator('[data-settings-tab="pages"]').click();
                recordPhase(`${stage}: page ${String(pageNumber)} preview wait`);
                await waitForPixels(page, pageNumber);
                recordPhase(`${stage}: page ${String(pageNumber)} preview ready`);
                const outputMode = await page
                    .getByRole('combobox', {
                        name: 'Output mode',
                        exact: true,
                    })
                    .innerText();
                await page.locator('[data-settings-tab="document"]').click();
                const documentGrayscale = await page.locator('[data-document-output]').innerText();
                await page.locator('[data-settings-tab="pages"]').click();
                const previews = await cleanedPreviewBytes(page);
                const previewSha256 = JSON.stringify(previews.map(sha256));
                observations.push({
                    stage,
                    pageNumber,
                    outputMode,
                    documentGrayscale,
                    previewSha256,
                });
                await page.screenshot({path: join(evidenceRoot, `${stage}-page-${String(pageNumber)}.png`)});
                await Promise.all(
                    previews.map((bytes, index) =>
                        writeFile(join(evidenceRoot, `${stage}-page-${String(pageNumber)}-preview-${String(index)}.png`), bytes),
                    ),
                );
                expect(outputMode, `${stage}: Page ${String(pageNumber)} output mode`).toBe(expectedMode);
                expect(documentGrayscale, `${stage}: document output remains Grayscale`).toBe('Grayscale');
                return previewSha256;
            };
            try {
                await installProbe(page);
                // Settings and byte persistence use the same three scans at
                // quarter size, keeping repeated WASM previews within the budget.
                const source = await createFixture(0.25);
                recordPhase('fixture ready');
                recordPhase('workspace opening');
                await openWorkspace(page, source);
                recordPhase('workspace opened');
                const originalRef = await documentRef(page);
                expect(originalRef).toBeTypeOf('string');
                await select(page, 'Output', 'Grayscale');
                // Pixel references must use the completed document layout; its
                // provisional preview can still become a spread during analysis.
                recordPhase('initial document analysis wait');
                await assertBrowserScope(page);
                recordPhase('initial document analysis ready');
                recordPhase('Grayscale preview wait');
                await waitForPixels(page, 1);
                const grayscalePage1 = await cleanedPixels(page);
                recordPhase('Grayscale preview ready');
                await page.locator('[data-settings-tab="pages"]').click();
                await select(page, 'Output mode', 'Color');
                recordPhase('Color preview wait');
                await waitForPixels(page, 1);
                recordPhase('Color preview ready');
                const colorPage1 = await observePage('before-save', 1, 'Color');
                recordPhase('Color override ready');
                expect(colorPage1, 'the painted Color preview differs from Grayscale on the same scan').not.toBe(grayscalePage1);
                const grayscalePage2 = await observePage('before-save', 2, 'Follow document · Grayscale');
                recordPhase('inherited Grayscale ready');
                // Finish editing as a person would, before using the reader's save controls.
                await page
                    .getByRole('button', {
                        name: 'Back',
                        exact: true,
                    })
                    .click();
                recordPhase('Save As requested');
                const downloaded = page.waitForEvent('download');
                await page
                    .getByRole('button', {
                        name: 'Save options',
                        exact: true,
                    })
                    .click();
                await page.getByRole('menuitem', {name: /^Save As/u}).click();
                const download = await downloaded;
                recordPhase('Save As download received');
                expect(download.suggestedFilename()).toBe(source.name);
                const savedPath = join(evidenceRoot, 'saved.pdf');
                await download.saveAs(savedPath);
                const saved = await readFile(savedPath);
                expect((await PDFDocument.load(saved)).getPageCount()).toBe(3);
                expect(sha256(saved), 'Save As preserves the unedited scanned PDF bytes').toBe(sha256(source.buffer));
                await expect.poll(() => newDocumentRef(page, originalRef)).toBe(true);
                const savedRef = await documentRef(page);
                await writeFile(
                    join(evidenceRoot, 'save-as.json'),
                    JSON.stringify(
                        {
                            mode: 'download',
                            originalRef,
                            savedRef,
                            suggestedFilename: download.suggestedFilename(),
                            sourceSha256: sha256(source.buffer),
                            savedSha256: sha256(saved),
                            savedBytes: saved.byteLength,
                            pages: 3,
                        },
                        null,
                        2,
                    ),
                );
                recordPhase('Save As bytes and identity verified');
                await showWorkspace(page);
                recordPhase('saved document analysis wait');
                await assertBrowserScope(page);
                recordPhase('saved document analysis ready');
                // The open view keeps the override under its new identity; the
                // reload below checks both pages against that saved identity.
                expect(await observePage('after-save', 1, 'Color')).toBe(colorPage1);
                recordPhase('saved Color override verified');

                await page
                    .getByRole('button', {
                        name: 'Back',
                        exact: true,
                    })
                    .click();
                // Reload without closing/discarding. The newest Recent entry has
                // the same label as the imported original; verify its saved identity.
                recordPhase('reload requested');
                await page.reload({waitUntil: 'domcontentloaded'});
                recordPhase('reload document ready');
                await waitForOpenFileReady(page);
                recordPhase('reloaded app ready');
                await page
                    .getByRole('button', {name: /sc3b-three-scans\.pdf/u})
                    .first()
                    .click();
                await expect.poll(() => documentRef(page)).toBe(savedRef);
                recordPhase('Recent saved identity opened');
                await showWorkspace(page);
                recordPhase('reopened document analysis wait');
                await assertBrowserScope(page);
                recordPhase('reopened document analysis ready');
                expect(await observePage('after-reload', 1, 'Color')).toBe(colorPage1);
                recordPhase('reopened Color override verified');
                expect(await observePage('after-reload', 2, 'Follow document · Grayscale')).toBe(grayscalePage2);
                recordPhase('reopened inherited Grayscale verified');
                await assertBrowserScope(page);
                recordPhase('browser scope verified');
                expect(problems).toEqual([]);
            } catch (error) {
                // Use only observations already recorded; never wait for diagnostics.
                console.info(
                    'SCAN_CLEANUP_SAVE_AS_FAILURE',
                    JSON.stringify({
                        error: String(error),
                        elapsedMs: Math.round(performance.now() - startedAt),
                        timings,
                        problems,
                    }),
                );
                throw error;
            } finally {
                // Evidence is best-effort; it never hides the outcome or skips closing the context.
                try {
                    await writeFile(join(evidenceRoot, 'save-as-observations.json'), JSON.stringify(observations, null, 2));
                    await writeFile(join(evidenceRoot, 'save-as-console.json'), JSON.stringify(problems, null, 2));
                    await writeFile(
                        join(evidenceRoot, 'save-as-input.json'),
                        JSON.stringify(await page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe).inputs), null, 2),
                    );
                } catch (error) {
                    console.warn('Save As evidence was not written', error);
                } finally {
                    await context.close();
                }
            }
        },
        scanCleanupUiTimeoutMs,
    );

    // C2: a different document opened in the same tab stays isolated.
    it(
        'opens a different document in the same tab with its own output setting',
        async () => {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await installProbe(page);
                const source = await fixture();
                await openWorkspace(page, source);
                const originalRef = await documentRef(page);
                expect(originalRef).toBeTypeOf('string');
                await select(page, 'Output', 'Grayscale');
                await waitForPixels(page, 1);
                await page
                    .getByRole('button', {
                        name: 'Back',
                        exact: true,
                    })
                    .click();
                const activeTab = page.locator('.editor-pane.is-active .tab.is-active[data-tab-id]');
                const tabId = await activeTab.getAttribute('data-tab-id');
                expect(tabId).toBeTypeOf('string');
                const otherPdf = await PDFDocument.load(source.buffer);
                otherPdf.getPage(0).drawText('Different document', {
                    x: 20,
                    y: 260,
                    size: 18,
                });
                const chooser = page.waitForEvent('filechooser');
                await page
                    .getByRole('button', {
                        name: 'Menu',
                        exact: true,
                    })
                    .click();
                await page.getByRole('menuitem', {name: /^Open File/u}).click();
                await (
                    await chooser
                ).setFiles({
                    name: 'cb3-different-scans.pdf',
                    mimeType: 'application/pdf',
                    buffer: Buffer.from(await otherPdf.save()),
                });
                await expect.poll(() => activeTab.innerText()).toContain('cb3-different-scans.pdf');
                await expect
                    .poll(() => page.locator('.page_container[data-page="1"] .textLayer').first().innerText())
                    .toContain('Different document');
                expect(await activeTab.getAttribute('data-tab-id'), 'Open File replaces the current tab').toBe(tabId);
                await expect.poll(() => newDocumentRef(page, originalRef)).toBe(true);
                await showWorkspace(page);
                await waitForPixels(page, 1);
                await page.locator('[data-settings-tab="pages"]').click();
                await page.screenshot({path: join(evidenceRoot, 'replacement-page-1.png')});
                expect(
                    await page
                        .getByRole('combobox', {
                            name: 'Output mode',
                            exact: true,
                        })
                        .innerText(),
                    'the replacement has no page override',
                ).toMatch(/^Follow document/u);
                expect(
                    await (async () => {
                        await page.locator('[data-settings-tab="document"]').click();
                        return page.locator('[data-document-output]').innerText();
                    })(),
                    'the replacement starts with its own document output setting',
                ).toBe('Auto — recommended per page');
                await assertBrowserScope(page);
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    // Switching tabs does not move the tab strip. Down to a phone's width,
    // the window's top bar keeps one height whether a tab is empty, shows the
    // reader or shows Scan cleanup, so the tabs and pages under it stay where
    // the user aims. Below 1024 px Scan cleanup's bar used to take two rows.
    it(
        'keeps the tab strip in place when switching between a reader tab and a Scan cleanup tab',
        async () => {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await installProbe(page);
                const source = await fixture();
                await openWorkspace(page, source);
                await waitForPixels(page, 1);
                const tab = page.locator('.editor-pane.is-active .tab.is-active[data-tab-id]');
                const cleanupTabId = await tab.getAttribute('data-tab-id');
                const widths = [1440, 900, 600, 390, 360];
                const read = async (state: string) => {
                    const width = page.viewportSize()!.width;
                    await page.screenshot({
                        path: join(evidenceRoot, `top-bar-${state}-${String(width)}.png`),
                        clip: {x: 0, y: 0, width, height: 160},
                    });
                    return page.evaluate(() => ({
                        topBarHeight: document.querySelector('.editor-global-toolbar-shell')!.getBoundingClientRect().height,
                        tabStripTop: document.querySelector('.editor-pane.is-active .tab-bar')!.getBoundingClientRect().top,
                    }));
                };
                const show = async (tabId: string | null, state: 'reader' | 'cleanup') => {
                    await page.locator(`.editor-pane.is-active .tab[data-tab-id="${tabId!}"]`).click();
                    await page
                        .locator('#editor-global-toolbar-host .scan-cleanup-toolbar')
                        .waitFor({state: state === 'cleanup' ? 'visible' : 'detached'});
                    await page
                        .locator(state === 'cleanup' ? '.scan-cleanup-surface:visible' : '.page_container[data-page="1"] canvas:visible')
                        .first()
                        .waitFor();
                    return read(state);
                };
                await page.getByRole('button', {name: 'New Tab', exact: true}).click();
                await expect.poll(() => tab.innerText()).toBe('New Tab');
                await page.locator('#editor-global-toolbar-host .scan-cleanup-toolbar').waitFor({state: 'detached'});
                const empty = new Map<number, Awaited<ReturnType<typeof read>>>();
                for (const width of widths) {
                    await page.setViewportSize({width, height: 1000});
                    empty.set(width, await read('empty'));
                }
                await page.setViewportSize({width: 1440, height: 1000});
                const chooser = page.waitForEvent('filechooser');
                await page.getByRole('button', {name: 'Menu', exact: true}).click();
                await page.getByRole('menuitem', {name: /^Open File/u}).click();
                await (await chooser).setFiles({...source, name: 'reader-tab-scans.pdf'});
                await expect.poll(() => tab.innerText()).toContain('reader-tab-scans.pdf');
                await settleActiveOpen(page);
                const readerTabId = await tab.getAttribute('data-tab-id');
                expect(readerTabId).not.toBe(cleanupTabId);
                for (const width of widths) {
                    await page.setViewportSize({width, height: 1000});
                    const reader = await show(readerTabId, 'reader');
                    const cleanup = await show(cleanupTabId, 'cleanup');
                    const readerAgain = await show(readerTabId, 'reader');
                    expect(
                        {width, empty: empty.get(width), cleanup, readerAgain},
                        "every tab state keeps the reader tab's top bar and tab strip",
                    ).toEqual({
                        width,
                        empty: reader,
                        cleanup: reader,
                        readerAgain: reader,
                    });
                }
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it(
        'opens without OCR and paints black and white, original, grayscale and zoomed detail pixels',
        async () => {
            const context = await lifecycle.browser.newContext({
                ...(process.env.SC3B_RECORD_VIDEO === '1' ? {recordVideo: {dir: join(evidenceRoot, 'case-1-views-video')}} : {}),
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await installProbe(page);
                await openWorkspace(page, await fixture());
                await select(page, 'Output', 'Black and white');
                await waitForPixels(page, 1);
                await page
                    .getByRole('radio', {
                        name: 'Original',
                        exact: true,
                    })
                    .click();
                await expect.poll(() => page.locator(previewImage).first().getAttribute('alt')).toBe('Original scan preview for page 1');
                await page.locator(previewImage).first().waitFor({state: 'visible'});
                await page.screenshot({path: join(evidenceRoot, 'original.png')});
                await page
                    .getByRole('radio', {
                        name: 'Cleaned',
                        exact: true,
                    })
                    .click();
                await waitForPixels(page, 1);
                await page.screenshot({path: join(evidenceRoot, 'cleaned.png')});
                await select(page, 'Output', 'Grayscale');
                await expect
                    .poll(() => page.locator('.uniform-canvas[data-render-dpi]').first().getAttribute('data-render-dpi'))
                    .toBe('150');
                await waitForPixels(page, 1);
                for (let step = 0; step < 5; step += 1) {
                    await page
                        .getByRole('button', {
                            name: 'Zoom in',
                            exact: true,
                        })
                        .click();
                }
                await page.locator('.preview-detail-pixel').first().waitFor({
                    state: 'visible',
                    timeout: 30_000,
                });
                expect(
                    await page
                        .locator('.preview-detail-pixel')
                        .first()
                        .evaluate((element) => (element as HTMLImageElement).naturalWidth),
                ).toBeGreaterThan(0);
                await page.screenshot({path: join(evidenceRoot, 'detail.png')});
                await assertBrowserScope(page);
                expect(problems).toEqual([]);
            } finally {
                try {
                    await writeFile(join(evidenceRoot, 'case-1-views-console.json'), JSON.stringify(problems, null, 2));
                } catch (error) {
                    console.warn('Views evidence was not written', error);
                } finally {
                    await context.close();
                }
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it(
        'edits crop, cutter and zones with undo/redo, and reloads durable settings',
        async () => {
            const context = await lifecycle.browser.newContext({
                ...(process.env.SC3B_RECORD_VIDEO === '1' ? {recordVideo: {dir: join(evidenceRoot, 'case-1-video')}} : {}),
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await installProbe(page);
                await openWorkspace(page, await fixture());
                await select(page, 'Output', 'Grayscale');
                await assertBrowserScope(page);
                await waitForPixels(page, 1);
                const content = page.locator('.content-overlay').first();
                const crop = () => content.getAttribute('style').then((value) => value ?? '');
                const beforeCrop = await crop();
                await page.screenshot({path: join(evidenceRoot, 'crop-before.png')});
                const cropPixels = async () => sha256(Buffer.from(await pixels(page.locator(cleanedImage).first()), 'base64'));
                const beforeCropPixels = await cropPixels();
                await drag(page, page.getByRole('button', {name: /Resize the .* content box from the top-right corner/u}).first(), -20, 12);
                await expect.poll(crop).not.toBe(beforeCrop);
                await expect.poll(cropPixels).not.toBe(beforeCropPixels);
                await waitForPixels(page, 1);
                const afterCropPixels = await cropPixels();
                await undoRedo(page, 'crop', cropPixels, beforeCropPixels, afterCropPixels);
                await select(page, 'Page layout', 'Force two-page spreads');
                // The layout, the cutter and the zones are detection inputs, so each
                // edit runs detection again. Until it settles the shown frame is
                // provisional, the refresh that settles it cancels a drag in progress,
                // and its pixels are not the ones a reload restores.
                await assertBrowserScope(page);
                await waitForPixels(page, 1);
                await page
                    .getByRole('radio', {
                        name: 'Original',
                        exact: true,
                    })
                    .click();
                const cutter = page.getByRole('button', {
                    name: 'Spread cutter position',
                    exact: true,
                });
                await cutter.waitFor({state: 'visible'});
                const split = () => cutter.getAttribute('style').then((value) => value ?? '');
                const beforeSplit = await split();
                await drag(page, cutter, 30, 0);
                await expect.poll(split).not.toBe(beforeSplit);
                const afterSplit = await split();
                await undoRedo(page, 'cutter', split, beforeSplit, afterSplit);
                await page
                    .getByRole('radio', {
                        name: 'Cleaned',
                        exact: true,
                    })
                    .click();
                await assertBrowserScope(page);
                await waitForPixels(page, 1);
                await page
                    .getByRole('button', {
                        name: 'Edit picture and fill zones',
                        exact: true,
                    })
                    .click();
                await page
                    .getByRole('radio', {
                        name: 'Fill',
                        exact: true,
                    })
                    .click();
                const editor = page.locator('.zone-editor-overlay svg');
                const box = await editor.boundingBox();
                expect(box).not.toBeNull();
                await page.mouse.move(box!.x + box!.width * 0.65, box!.y + box!.height * 0.65);
                await page.mouse.down();
                await page.mouse.move(box!.x + box!.width * 0.82, box!.y + box!.height * 0.82, {steps: 8});
                await page.mouse.up();
                const zones = page.locator('.zone-editor-polygon:not(.is-draft)');
                await expect.poll(() => zones.count()).toBe(1);
                const zoneShape = () =>
                    zones.count().then((count) =>
                        count
                            ? zones
                                  .first()
                                  .getAttribute('points')
                                  .then((value) => value ?? '')
                            : '',
                    );
                const afterZone = await zoneShape();
                await undoRedo(page, 'zone', zoneShape, '', afterZone);
                await page.screenshot({path: join(evidenceRoot, 'edited.png')});
                await page
                    .getByRole('button', {
                        name: 'Edit picture and fill zones',
                        exact: true,
                    })
                    .click();
                await page.locator('[data-settings-tab="pages"]').click();
                await select(page, 'Output mode', 'Color');
                await assertBrowserScope(page);
                await waitForPixels(page, 1);
                await page.screenshot({path: join(evidenceRoot, 'before-reload.png')});
                await writeFile(
                    join(evidenceRoot, 'before-reload-storage.json'),
                    JSON.stringify(
                        await page.evaluate(() =>
                            Object.fromEntries(Object.entries(window.localStorage).filter(([key]) => /scan.?cleanup/iu.test(key))),
                        ),
                        null,
                        2,
                    ),
                );
                const persistedPixels = await cleanedPixels(page);
                await page
                    .getByRole('radio', {
                        name: 'Original',
                        exact: true,
                    })
                    .click();
                const persistedSplit = await split();
                await page
                    .getByRole('button', {
                        name: 'Back',
                        exact: true,
                    })
                    .click();
                await page.reload({waitUntil: 'domcontentloaded'});
                await waitForOpenFileReady(page);
                // Reopen the persisted source through Recent Files. Re-importing
                // bytes through the chooser creates a different browser document.
                await page
                    .getByRole('button', {name: /sc3b-three-scans\.pdf/u})
                    .first()
                    .click();
                await showWorkspace(page);
                await waitForPixels(page, 1);
                await page.screenshot({path: join(evidenceRoot, 'after-reload.png')});
                await writeFile(
                    join(evidenceRoot, 'after-reload-storage.json'),
                    JSON.stringify(
                        await page.evaluate(() =>
                            Object.fromEntries(Object.entries(window.localStorage).filter(([key]) => /scan.?cleanup/iu.test(key))),
                        ),
                        null,
                        2,
                    ),
                );
                expect(await page.locator('[data-document-output]').innerText()).toBe('Grayscale');
                expect(
                    await page
                        .getByRole('combobox', {
                            name: 'Page layout',
                            exact: true,
                        })
                        .innerText(),
                ).toBe('Force two-page spreads');
                await page.locator('[data-settings-tab="pages"]').click();
                expect(
                    await page
                        .getByRole('combobox', {
                            name: 'Output mode',
                            exact: true,
                        })
                        .innerText(),
                ).toBe('Color');
                await expect.poll(() => cleanedPixels(page)).toBe(persistedPixels);
                await page
                    .getByRole('radio', {
                        name: 'Original',
                        exact: true,
                    })
                    .click();
                await expect.poll(split).toBe(persistedSplit);
                await page
                    .getByRole('radio', {
                        name: 'Cleaned',
                        exact: true,
                    })
                    .click();
                await page
                    .getByRole('button', {
                        name: 'Edit picture and fill zones',
                        exact: true,
                    })
                    .click();
                await expect.poll(zoneShape).toBe(afterZone);
                await page.screenshot({path: join(evidenceRoot, 'reloaded.png')});
                await assertBrowserScope(page);
                expect(problems).toEqual([]);
            } finally {
                await page.screenshot({path: join(evidenceRoot, 'case-1-final.png')}).catch(() => undefined);
                await writeFile(join(evidenceRoot, 'case-1-console.json'), JSON.stringify(problems, null, 2));
                await writeFile(
                    join(evidenceRoot, 'case-1-input.json'),
                    JSON.stringify(await page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe).inputs)),
                );
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it(
        'keeps latest navigation, settings and detail pixels across delayed preview cancellation and hidden-tab return',
        async () => {
            const context = await lifecycle.browser.newContext({
                ...(process.env.SC3B_RECORD_VIDEO === '1' ? {recordVideo: {dir: join(evidenceRoot, 'case-2-video')}} : {}),
                viewport: {
                    width: 1440,
                    height: 1000,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await installProbe(page);
                await openWorkspace(page, await fixture());
                await select(page, 'Output', 'Grayscale');
                await waitForPixels(page, 1);
                // Navigate while adjacent preparation and the detail debounce can settle.
                for (let step = 0; step < 5; step += 1) {
                    await page
                        .getByRole('button', {
                            name: 'Zoom in',
                            exact: true,
                        })
                        .click();
                }
                await page.locator('.preview-pane').press('ArrowRight');
                await select(page, 'Output', 'Color');
                await page.locator('.preview-pane').press('ArrowRight');
                await select(page, 'Output', 'Grayscale');
                await waitForPixels(page, 3);
                await page.locator('.preview-detail-pixel').first().waitFor({
                    state: 'visible',
                    timeout: 30_000,
                });
                await page.locator('.preview-zoom-value').click();
                const latest = await cleanedPixels(page);
                // Keep the genuine engine reply in flight while the user cancels by
                // leaving the workspace. Deliver it after the replacement has painted.
                await page.evaluate(() => {
                    (Reflect.get(window, '__sc3bProbe') as IProbe).holdNext = true;
                });
                await select(page, 'Output', 'Black and white');
                await page.waitForFunction(() => (Reflect.get(window, '__sc3bProbe') as IProbe).held.length > 0);
                await page.screenshot({path: join(evidenceRoot, 'preview-in-flight.png')});
                await page
                    .getByRole('button', {
                        name: 'Back',
                        exact: true,
                    })
                    .click();
                await page.locator('.scan-cleanup-surface').waitFor({state: 'detached'});
                await page
                    .locator('#editor-global-toolbar-host')
                    .getByRole('button', {
                        name: 'Scan cleanup',
                        exact: true,
                    })
                    .click();
                await select(page, 'Output', 'Grayscale');
                await page
                    .locator('[data-document-thumbnail-item]')
                    .filter({has: page.locator('[data-page-number="3"]')})
                    .click();
                await waitForPixels(page, 3);
                await page.evaluate(() => {
                    const probe = Reflect.get(window, '__sc3bProbe') as IProbe;
                    probe.held.splice(0).forEach((deliver) => deliver());
                });
                await expect.poll(() => cleanedPixels(page)).toBe(latest);
                // Headless Chromium does not background tabs. Suspend rAF exactly as
                // the existing OCR lane does; workers and promise settlement continue.
                await page.locator('.preview-pane').focus();
                await page.evaluate(() => {
                    const request = window.requestAnimationFrame.bind(window);
                    const cancel = window.cancelAnimationFrame.bind(window);
                    const suspended = new Map<number, FrameRequestCallback>();
                    let id = 0;
                    window.requestAnimationFrame = (callback) => {
                        suspended.set(--id, callback);
                        return id;
                    };
                    window.cancelAnimationFrame = (frame) => {
                        if (!suspended.delete(frame)) {
                            cancel(frame);
                        }
                    };
                    Reflect.set(window, '__sc3bResume', () => {
                        window.requestAnimationFrame = request;
                        window.cancelAnimationFrame = cancel;
                        suspended.forEach((callback) => request(callback));
                    });
                });
                await page.keyboard.press('ArrowLeft');
                await page.waitForFunction(() => document.querySelector('.page-label')?.textContent?.includes('Page 2 of 3'), undefined, {
                    polling: 100,
                });
                await page.evaluate(() => Reflect.get(window, '__sc3bResume')());
                await waitForPixels(page, 2);
                expect(await cleanedPixels(page)).not.toBe(latest);
                await page.screenshot({path: join(evidenceRoot, 'latest-after-hidden-return.png')});
                await assertBrowserScope(page);
                expect(problems).toEqual([]);
            } finally {
                await page.screenshot({path: join(evidenceRoot, 'case-2-final.png')}).catch(() => undefined);
                await writeFile(join(evidenceRoot, 'case-2-console.json'), JSON.stringify(problems, null, 2));
                await writeFile(
                    join(evidenceRoot, 'case-2-input.json'),
                    JSON.stringify(await page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe).inputs)),
                );
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    // A cross-origin isolated page runs the threaded engine; any other page
    // runs today's. Both clean the same pages, and a cancelled run leaves no
    // engine or engine thread behind.
    it(
        'cleans the same pages on the threaded engine when isolated and on the single-threaded engine otherwise',
        async (testContext) => {
            const {bytes: sourceBytes, inspection: source} = await conversionSource();
            const gray = conversionModes.find((mode) => mode.name === 'Gray')!;
            const threadedPagesRetired = Promise.withResolvers<void>();
            const run = async (isolated: boolean) => {
                const context = await lifecycle.browser.newContext({
                    viewport: {
                        width: 1440,
                        height: 1000,
                    },
                });
                try {
                    if (!isolated) {
                        // The document alone decides isolation; its scripts keep their headers.
                        await context.route(
                            (url) => url.origin === lifecycle.origin && url.pathname === '/',
                            async (route) => {
                                const response = await route.fetch();
                                const headers = {...response.headers()};
                                delete headers['cross-origin-embedder-policy'];
                                await route.fulfill({
                                    response,
                                    headers,
                                });
                            },
                        );
                    }
                    const page = await context.newPage();
                    const engineWorkers = new Set<string>();
                    const live = {
                        engines: 0,
                        threads: 0,
                    };
                    page.on('worker', (worker) => {
                        const kind = worker.url().includes('nativeWasmThread.worker')
                            ? 'threads'
                            : worker.url().includes('browserScanCleanup.worker')
                              ? 'engines'
                              : null;
                        if (kind === null) {
                            return;
                        }
                        engineWorkers.add(worker.url());
                        live[kind] += 1;
                        worker.on('close', () => {
                            live[kind] -= 1;
                        });
                    });
                    const problems = collectConsoleProblems(page);
                    await installProbe(page);
                    await page.addInitScript(() => {
                        // While `__holdPages` is set, a finished page's reply waits
                        // here, so the run is still in its engines when it is
                        // cancelled; each held reply records its worker's name.
                        const held: string[] = [];
                        Reflect.set(window, '__heldPages', held);
                        const names = new WeakMap<object, string>();
                        const Original = window.Worker;
                        window.Worker = class extends Original {
                            public constructor(url: string | URL, options?: WorkerOptions) {
                                super(url, options);
                                names.set(this, options?.name ?? '');
                            }
                        };
                        const add = Original.prototype.addEventListener;
                        Original.prototype.addEventListener = function (this: Worker, type: string, listener: unknown, options?: unknown) {
                            if (type !== 'message' || typeof listener !== 'function') {
                                return Reflect.apply(add, this, [type, listener, options]);
                            }
                            const worker = this;
                            const filtered = (event: MessageEvent) => {
                                if (
                                    Reflect.get(window, '__holdPages') === true &&
                                    (event.data as {type?: unknown} | null)?.type === 'render-page'
                                ) {
                                    held.push(names.get(worker) ?? '');
                                    return;
                                }
                                listener.call(worker, event);
                            };
                            return Reflect.apply(add, this, [type, filtered, options]);
                        };
                    });
                    await openWorkspace(page, conversionSourcePath);
                    expect(await page.evaluate(() => crossOriginIsolated)).toBe(isolated);
                    if (isolated) {
                        // The performance profile keeps a small device on today's engine.
                        const device = await page.evaluate(() => ({
                            cores: navigator.hardwareConcurrency,
                            memoryGb: (navigator as Navigator & {deviceMemory?: number}).deviceMemory,
                        }));
                        if (device.cores <= HOST_TIER_LOW_CPU_MAX || (device.memoryGb ?? Infinity) < HOST_TIER_LOW_RAM_MAX_GIB) {
                            testContext.skip(`this host's ${JSON.stringify(device)} profile runs the single-threaded engine`);
                        }
                    }
                    const sourceRef = await documentRef(page);
                    await prepareConversionSource(page);
                    await select(page, 'Output', gray.radio);
                    const tabCount = await page.locator('.tab[data-tab-id]').count();
                    const cleanUp = page.locator('.scan-cleanup-toolbar button').filter({hasText: /^Clean up/u});
                    await cleanUp.click();
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count(), {timeout: 90_000}).toBe(tabCount + 1);
                    await expect.poll(() => newDocumentRef(page, sourceRef), {timeout: 30_000}).toBe(true);
                    await settleActiveOpen(page);
                    const outputTabId = await page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id');
                    const downloading = page.waitForEvent('download');
                    await page
                        .getByRole('button', {
                            name: 'Save options',
                            exact: true,
                        })
                        .click();
                    await page.getByRole('menuitem', {name: /^Save As/u}).click();
                    const savedBytes = await readDownloadBytes(await downloading);
                    const output = await inspectConversionPdf(savedBytes);
                    const stamp = assertConversionPdf(source, output, sourceBytes, gray);
                    expect(
                        [...engineWorkers].some((url) => url.includes('nativeWasmThread.worker')),
                        'engine threads ran',
                    ).toBe(isolated);
                    if (isolated) {
                        // Cancel a second run once a page is done but its reply is
                        // held, so the run cannot end before the click.
                        await page.locator(`.tab[data-tab-id="${outputTabId}"] .tab-close`).click();
                        await expect.poll(() => documentRef(page), {timeout: 30_000}).toBe(sourceRef);
                        await page.evaluate(() => Reflect.set(window, '__holdPages', true));
                        await cleanUp.click();
                        await page.waitForFunction(() => (Reflect.get(window, '__heldPages') as string[]).length > 0, undefined, {
                            timeout: 60_000,
                        });
                        // The engines alive and the pages held, read together before the click.
                        const held = await page.evaluate(() => [...(Reflect.get(window, '__heldPages') as string[])]);
                        const running = {...live};
                        const primary = page.locator('.scan-cleanup-toolbar-primary-action');
                        await primary.filter({hasText: /Cancel/u}).click();
                        await expect.poll(() => primary.innerText(), {timeout: 15_000}).toMatch(/^Clean up/u);
                        // Every engine whose page was held ends with its threads;
                        // the idle ones end with their idle lifetime. None survives.
                        const heldThreads = held.reduce((total, name) => total + (readScanCleanupEngineWorkerThreads(name) ?? 0), 0);
                        expect(heldThreads, 'the held pages ran on threaded engines').toBeGreaterThan(0);
                        await expect
                            .poll(() => running.engines - live.engines >= held.length && running.threads - live.threads >= heldThreads, {
                                timeout: 15_000,
                            })
                            .toBe(true);
                        threadedPagesRetired.resolve();
                        await expect
                            .poll(() => ({...live}), {timeout: 45_000})
                            .toEqual({
                                engines: 0,
                                threads: 0,
                            });
                    }
                    // Chromium treats a document Playwright served as public and
                    // refuses its connection to the loopback dev server's HMR socket.
                    // Closing the output tab can also abort an in-flight PDF.js blob XHR.
                    const viteSocket = /WebSocket connection to 'ws:|\[vite\] failed to connect|Failed to send error to Vite server/u;
                    const closedTabBlobAbort =
                        /requestfailed: net::ERR_FILE_NOT_FOUND xhr blob:|error: Failed to load resource: net::ERR_FILE_NOT_FOUND/u;
                    expect(
                        problems.filter((problem) => !closedTabBlobAbort.test(problem) && (isolated || !viteSocket.test(problem))),
                    ).toEqual([]);
                    return {
                        // The stamp names the cleanup build that ran by its role, as desktop does.
                        engines: {
                            scanCleanup: stamp.buildIds.nativeBinarySha256s.scanCleanup,
                            scanCleanupThreads: stamp.buildIds.nativeBinarySha256s.scanCleanupThreads,
                        },
                        images: output.pages.map((outputPage) => outputPage.images.map((image) => image.streamSha256)),
                    };
                } finally {
                    await context.close();
                }
            };
            // Separate contexts let the single-threaded conversion finish while
            // the threaded case waits for its remaining idle workers to exit.
            const outcomes = await Promise.allSettled([
                run(true).catch((error: unknown) => {
                    threadedPagesRetired.reject(error);
                    throw error;
                }),
                threadedPagesRetired.promise.then(() => run(false)),
            ]);
            const runs = outcomes.map((outcome) => {
                if (outcome.status === 'rejected') {
                    throw outcome.reason;
                }
                return outcome.value;
            });
            const moduleSha256 = async (name: string) => sha256(await readFile(resolve('public/wasm', name)));
            expect(runs.map((run) => run.engines)).toEqual([
                {scanCleanup: undefined, scanCleanupThreads: await moduleSha256('evb-scan-cleanup-threads.wasm')},
                {scanCleanup: await moduleSha256('evb-scan-cleanup.wasm'), scanCleanupThreads: undefined},
            ]);
            expect(runs[0]!.images, 'pixel-identical pages').toEqual(runs[1]!.images);
        },
        scanCleanupUiTimeoutMs * 2,
    );

    it(
        'keeps the preview viewport status caption horizontally anchored across live sub-page stage changes',
        async () => {
            interface IViewportCaptionSample {
                stage: string;
                label: string;
                hasNotice: boolean;
                fontsStatus: string;
                spinnerCenterX: number | null;
                stageLeft: number | null;
                elapsedLeft: number | null;
                noticeLeft: number | null;
                noticeRight: number | null;
            }
            const sampleViewport = async (viewport: {width: number; height: number}) => {
                const context = await lifecycle.browser.newContext({
                    viewport: {
                        width: 1440,
                        height: 1000,
                    },
                });
                const page = await context.newPage();
                const problems = collectConsoleProblems(page);
                // A slow first load swaps the UI webfont in while cleanup already
                // runs. Hold the font until the caption shows a live stage in the
                // fallback face, so the swap lands inside the sampled window.
                let releaseFonts = () => {};
                const fontsReleased = new Promise<void>((resolveFonts) => {
                    releaseFonts = resolveFonts;
                });
                await page.route('**/fonts/noto-sans/*.woff2', async (route) => {
                    await fontsReleased;
                    await route.continue();
                });
                try {
                    await installProbe(page);
                    await openWorkspace(page, await fixture());
                    if (viewport.width !== 1440 || viewport.height !== 1000) {
                        await page.setViewportSize(viewport);
                    }
                    await page.evaluate(() => {
                        const samples: IViewportCaptionSample[] = [];
                        let lastKey = '';
                        const record = () => {
                            const caption = document.querySelector<HTMLElement>('.preview-viewport-caption.is-cleaning');
                            if (!caption) {
                                return;
                            }
                            const stageEl = caption.querySelector<HTMLElement>('.preview-viewport-stage');
                            const spinnerEl = caption.querySelector<HTMLElement>('.preview-viewport-spinner');
                            const elapsedEl = caption.querySelector<HTMLElement>('.preview-viewport-elapsed');
                            const noticeEl = caption.querySelector<HTMLElement>('.preview-viewport-notice');
                            const label = stageEl?.textContent?.trim() ?? '';
                            const stage = caption.dataset.processingStage ?? '';
                            if (!label || !spinnerEl || !stageEl) {
                                return;
                            }
                            const spinnerRect = spinnerEl.getBoundingClientRect();
                            const stageRect = stageEl.getBoundingClientRect();
                            if (spinnerRect.width === 0 || stageRect.width === 0) {
                                return;
                            }
                            const elapsedRect = elapsedEl ? elapsedEl.getBoundingClientRect() : null;
                            const noticeRect = noticeEl ? noticeEl.getBoundingClientRect() : null;
                            const hasNotice = Boolean(noticeRect && noticeRect.width > 0);
                            const fontsStatus = document.fonts?.status ?? 'unknown';
                            // Rotating the spinner changes its AABB width by ~2.9 px,
                            // while its center stays fixed when the caption is anchored.
                            const spinnerCenterX = (spinnerRect.left + spinnerRect.right) / 2;
                            const stageLeft = stageRect.left;
                            const elapsedLeft = elapsedRect && elapsedRect.width > 0 ? elapsedRect.left : null;
                            const noticeLeft = hasNotice && noticeRect ? noticeRect.left : null;
                            const noticeRight = hasNotice && noticeRect ? noticeRect.right : null;
                            const fmt = (value: number | null) => (value === null ? '' : value.toFixed(2));
                            const key = [
                                stage,
                                label,
                                String(hasNotice),
                                elapsedEl?.textContent?.trim() ?? '',
                                fontsStatus,
                                fmt(spinnerCenterX),
                                fmt(stageLeft),
                                fmt(elapsedLeft),
                                fmt(noticeLeft),
                                fmt(noticeRight),
                            ].join('|');
                            if (key === lastKey) {
                                return;
                            }
                            lastKey = key;
                            samples.push({
                                stage,
                                label,
                                hasNotice,
                                fontsStatus,
                                spinnerCenterX,
                                stageLeft,
                                elapsedLeft,
                                noticeLeft,
                                noticeRight,
                            });
                        };
                        // Sample every painted animation frame while cleanup runs so layout
                        // shifts or font reloads between stage text updates are still caught.
                        let stopped = false;
                        let frame = 0;
                        const tick = () => {
                            if (stopped) {
                                return;
                            }
                            record();
                            frame = requestAnimationFrame(tick);
                        };
                        frame = requestAnimationFrame(tick);
                        Reflect.set(window, '__viewportCaptionSamples', samples);
                        Reflect.set(window, '__viewportCaptionStop', async () => {
                            await new Promise((resolveFrame) => requestAnimationFrame(resolveFrame));
                            stopped = true;
                            cancelAnimationFrame(frame);
                            frame = 0;
                        });
                    });

                    const tabCount = await page.locator('.tab[data-tab-id]').count();
                    const cleanUp = page.locator('.scan-cleanup-toolbar button').filter({hasText: /^Clean up/u});
                    await expect.poll(() => cleanUp.isEnabled(), {timeout: 30_000}).toBe(true);
                    await cleanUp.click();
                    await page.locator('.preview-viewport-caption.is-cleaning .preview-viewport-stage').waitFor({state: 'visible'});
                    expect(await page.evaluate(() => document.fonts.check('1em "EVB Noto Sans"')), 'UI font still held').toBe(false);
                    releaseFonts();
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count(), {timeout: 90_000}).toBe(tabCount + 1);
                    await settleActiveOpen(page);

                    const samples = await page.evaluate(async () => {
                        const stop = Reflect.get(window, '__viewportCaptionStop') as (() => Promise<void>) | undefined;
                        await stop?.();
                        return (Reflect.get(window, '__viewportCaptionSamples') ?? []) as IViewportCaptionSample[];
                    });
                    expect(problems).toEqual([]);
                    return samples;
                } finally {
                    releaseFonts();
                    await context.close();
                }
            };

            const range = (values: number[]) => Math.max(...values) - Math.min(...values);
            for (const viewport of [
                {
                    width: 1440,
                    height: 1000,
                },
                {
                    width: 900,
                    height: 700,
                },
            ]) {
                const samples = await sampleViewport(viewport);
                const distinctLabels = new Set(samples.map((sample) => sample.label));
                expect(
                    distinctLabels.size,
                    `expected multiple live stage labels at ${String(viewport.width)}x${String(viewport.height)}, got ${JSON.stringify([...distinctLabels])}`,
                ).toBeGreaterThanOrEqual(2);
                expect(
                    [...new Set(samples.map((sample) => sample.fontsStatus))].toSorted(),
                    'the webfont swap happened while the caption was sampled',
                ).toEqual(['loaded', 'loading']);

                const spinnerCenters = samples.map((sample) => sample.spinnerCenterX).filter((value): value is number => value !== null);
                const stageLefts = samples.map((sample) => sample.stageLeft).filter((value): value is number => value !== null);
                const elapsedLefts = samples.map((sample) => sample.elapsedLeft).filter((value): value is number => value !== null);
                expect(
                    range(spinnerCenters),
                    `spinner jumped horizontally at ${String(viewport.width)}x${String(viewport.height)}: ${JSON.stringify(samples)}`,
                ).toBeLessThanOrEqual(1);
                // Text boxes do not rotate: the label start must not move at all,
                // including across the webfont swap (0.78 px with a Helvetica fallback).
                expect(
                    range(stageLefts),
                    `stage label start jumped horizontally at ${String(viewport.width)}x${String(viewport.height)}: ${JSON.stringify(samples)}`,
                ).toBeLessThanOrEqual(0.25);
                if (elapsedLefts.length >= 2) {
                    expect(
                        range(elapsedLefts),
                        `elapsed clock jumped horizontally at ${String(viewport.width)}x${String(viewport.height)}: ${JSON.stringify(samples)}`,
                    ).toBeLessThanOrEqual(1);
                }
                const noticeSamples = samples.filter((sample) => sample.noticeLeft !== null && sample.noticeRight !== null);
                if (noticeSamples.length >= 2) {
                    expect(
                        range(noticeSamples.map((sample) => sample.noticeLeft!)),
                        `provisional notice left edge jumped at ${String(viewport.width)}x${String(viewport.height)}: ${JSON.stringify(noticeSamples)}`,
                    ).toBeLessThanOrEqual(1);
                    expect(
                        range(noticeSamples.map((sample) => sample.noticeRight!)),
                        `provisional notice right edge jumped at ${String(viewport.width)}x${String(viewport.height)}: ${JSON.stringify(noticeSamples)}`,
                    ).toBeLessThanOrEqual(1);
                }
            }
        },
        scanCleanupUiTimeoutMs * 2,
    );
});
