import {
    createScanCleanupFacingFixture,
    facingInk,
    FACING_FIXTURE_DPI,
    FACING_FIXTURE_INDEX,
    FACING_FIXTURE_PLATE,
    isScanCleanupFacingPreviewReady,
    readScanCleanupFacingPreview,
} from '@tests/helpers/createScanCleanupFacingFixture';
import { createCanvas } from '@napi-rs/canvas';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import { decodeScanCleanupProvenanceStampHex } from '@evb/scan-cleanup/core/provenanceStamp';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { decodePng as decode, encodePng as encode } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument } from 'pdf-lib';
import type { BrowserContext, Page } from 'playwright';
import { afterAll, describe, expect, it } from 'vitest';
import {
    collectConsoleProblems,
    expectTouchButtonRows,
    lifecycle,
    openPdfFromChooser,
    readDownloadBytes,
    readPersistedDocumentBytes,
    setViewportSizeAndSettle,
    settleActiveOpen,
    waitForOpenFileReady,
} from './documentLifecycleTestHelpers';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import type { IProbe } from './scanCleanupUiTestHelpers';
import { LOCALE_MESSAGES } from '@i18n-app';
import {
    evidenceRoot,
    scanCleanupUiTimeoutMs,
    sha256,
    installProbe,
    expectSegmentContrast,
    openWorkspace,
    showWorkspace,
    waitForPixels,
    cleanedPixels,
    cleanedPreviewBytes,
    assertBrowserScope,
    select,
    dragPlacementThroughPreviewRebuild,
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
    await mkdir(evidenceRoot, { recursive: true });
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

const conversionSourcePath = resolve('tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf');
let conversionSourceOnce: Promise<{ bytes: Buffer; inspection: Awaited<ReturnType<typeof inspectConversionPdf>> }> | undefined;
const conversionSource = () =>
    (conversionSourceOnce ??= readFile(conversionSourcePath).then(async (bytes) => ({
        bytes,
        inspection: await inspectConversionPdf(bytes),
    })));

const documentRef = (page: Page) =>
    page.evaluate(
        () =>
            (Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi).readActiveWorkspaceStateValues?.<{ originalPath: string }>([
                'originalPath',
            ]).originalPath,
    );
// The tab holds a document again, and not the one it held before.
const newDocumentRef = async (page: Page, previous: string | undefined) => {
    const ref = await documentRef(page);
    return typeof ref === 'string' && ref.length > 0 && ref !== previous;
};

function clipLuminanceContrast(png: Uint8Array) {
    const { data, channels } = decode(png);
    let min = 255;
    let max = 0;
    for (let offset = 0; offset < data.length; offset += channels) {
        const luma = 0.299 * data[offset]! + 0.587 * data[offset + 1]! + 0.114 * data[offset + 2]!;
        if (luma < min) {
            min = luma;
        }
        if (luma > max) {
            max = luma;
        }
    }
    return max - min;
}

function changedPixelFraction(beforePng: Uint8Array, afterPng: Uint8Array) {
    const before = decode(beforePng);
    const after = decode(afterPng);
    expect([after.width, after.height, after.channels]).toEqual([before.width, before.height, before.channels]);
    let changed = 0;
    for (let offset = 0; offset < before.data.length; offset += before.channels) {
        if (
            Math.abs(before.data[offset]! - after.data[offset]!) > 8 ||
            Math.abs(before.data[offset + 1]! - after.data[offset + 1]!) > 8 ||
            Math.abs(before.data[offset + 2]! - after.data[offset + 2]!) > 8
        ) {
            changed += 1;
        }
    }
    return changed / (before.width * before.height);
}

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
    await threshold.waitFor({ state: 'visible' });
    expect(await readout.textContent()).toBe('0');
    await threshold.focus();
    await threshold.press('ArrowRight');
    await threshold.press('ArrowRight');
    await expect.poll(() => readout.textContent()).toBe('+2');
    expect(await threshold.getAttribute('aria-valuenow')).toBe('2');
    expect(await note.count(), 'a B&W page needs no caveat').toBe(0);

    await advanced.click();
    expect(await advanced.getAttribute('aria-expanded')).toBe('false');
    await threshold.waitFor({ state: 'hidden' });
    await badge.waitFor({ state: 'visible' });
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
        await page.evaluate(async (locale) => {
            await Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__').$nuxt.$localeRuntime.setLocale(locale);
            await document.fonts.ready;
        }, locale);
        await expect
            .poll(
                () =>
                    footer
                        .locator('[data-reset-document]')
                        .textContent()
                        .then((text) => text?.trim()),
                { message: locale },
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
        await Reflect.get(document.querySelector('#__nuxt')!, '__vue_app__').$nuxt.$localeRuntime.setLocale('en');
    });
    await expect.poll(() => advanced.count()).toBe(1);
    for (let width = 240; width < railWidth; width += 16) {
        await sash.press('ArrowLeft');
    }
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe(String(railWidth));

    await advanced.click();
    await threshold.waitFor({ state: 'visible' });
    expect(await badge.count()).toBe(0);
    await select(page, 'Output', 'Grayscale');
    await expect.poll(() => note.textContent()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');
    expect(await threshold.getAttribute('aria-describedby')).toBe(await note.getAttribute('id'));
    await threshold.focus();
    await threshold.press('ArrowLeft');
    await threshold.press('ArrowLeft');
    // Back at 0, and no page can use it: the row leaves, and keyboard focus
    // moves on to the next Advanced control rather than the page body.
    await threshold.waitFor({ state: 'detached' });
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

// The page list resizes like the reader's sidebar: a pointer drag on its sash
// widens the rail and its thumbnails, End stops where the preview keeps its
// minimum width, and Home reaches the narrowest rail. Ends at the default width.
async function exercisePageListResize(page: Page) {
    const sash = page.locator('[data-scan-page-list-sash]');
    const rail = page.locator('.scan-thumbnail-rail');
    const thumbnail = page.locator('.scan-thumbnail-rail [data-thumbnail-page="1"]');
    const width = async (locator: typeof rail) => (await locator.boundingBox())!.width;
    expect(await sash.getAttribute('aria-label')).toBe('Resize page list');
    expect(await sash.getAttribute('aria-valuenow')).toBe('224');
    const railBefore = await width(rail);
    const thumbnailBefore = await width(thumbnail);
    const box = (await sash.boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2 + 120, box.y + box.height / 2, { steps: 8 });
    await page.mouse.up();
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe('344');
    await expect.poll(async () => Math.round((await width(rail)) - railBefore)).toBe(120);
    await expect.poll(() => width(thumbnail)).toBeGreaterThan(thumbnailBefore + 60);

    await sash.press('End');
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe(await sash.getAttribute('aria-valuemax'));
    expect(await width(page.locator('.scan-cleanup-preview-hero'))).toBeGreaterThanOrEqual(360);
    await sash.press('Home');
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe('128');
    for (let step = 0; step < 6; step += 1) {
        await sash.press('ArrowRight');
    }
    await expect.poll(() => sash.getAttribute('aria-valuenow')).toBe('224');
    await expect.poll(() => width(rail)).toBeCloseTo(railBefore, 0);
}

// Content placement stays behind a compact trigger until opened: real pointer
// and keyboard input opens the popover, moves with arrow keys, dismisses with
// Escape back to the trigger, reopens from the keyboard, and restores Follow
// ink before the facing alignment oracle reads the settled preview.
async function exercisePlacementPopover(page: Page) {
    const trigger = page.locator('[data-placement-trigger]');
    const leftPixels = page.locator('.cleaned-outputs [data-output-half="left"] img.preview-pixel');
    const inkPixelsUrl = await leftPixels.getAttribute('src');
    const fitDensityPercent = () =>
        page
            .locator('.preview-surface')
            .evaluate((element) => Number(element.getAttribute('data-preview-zoom-percent')) * devicePixelRatio);
    // Do not let the first Ink frame populate the detail cache, even on a slow
    // run. The taller viewport asks for its first detail only after Center owns the worker base.
    await expect.poll(fitDensityPercent).toBeLessThan(100);
    const popover = page.getByRole('radiogroup', {
        name: 'Content placement',
        exact: true,
    });
    const option = (name: string) =>
        popover.getByRole('radio', {
            name,
            exact: true,
        });
    expect(await trigger.getAttribute('aria-expanded')).toBe('false');
    expect((await trigger.textContent())?.trim()).toBe('Follow ink');
    expect(await popover.count()).toBe(0);

    await trigger.click();
    await popover.waitFor({ state: 'visible' });
    expect(await trigger.getAttribute('aria-expanded')).toBe('true');
    expect(await popover.locator('[data-placement-anchor]').count()).toBe(9);
    await expect.poll(() => option('Follow ink').evaluate((element) => element === document.activeElement)).toBe(true);

    await page.keyboard.press('ArrowDown');
    await expect.poll(() => option('Top center').getAttribute('aria-checked')).toBe('true');
    await expect.poll(() => option('Top center').evaluate((element) => element === document.activeElement)).toBe(true);
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => option('Center').getAttribute('aria-checked')).toBe('true');
    await expect.poll(() => option('Center').evaluate((element) => element === document.activeElement)).toBe(true);
    await expect.poll(() => trigger.textContent().then((text) => text?.trim())).toBe('Center');

    await page.keyboard.press('Escape');
    await popover.waitFor({ state: 'hidden' });
    expect(await trigger.getAttribute('aria-expanded')).toBe('false');
    await expect.poll(() => trigger.evaluate((element) => element === document.activeElement)).toBe(true);
    await page.waitForFunction(isScanCleanupFacingPreviewReady, FACING_FIXTURE_INDEX, { timeout: 30_000 });
    const centerPixelsUrl = await leftPixels.getAttribute('src');
    expect(centerPixelsUrl, 'Center must present a different base before returning to cached Follow ink').not.toBe(inkPixelsUrl);
    await setViewportSizeAndSettle(page, { width: 1440, height: 950 });
    await expect.poll(fitDensityPercent).toBeGreaterThan(100);

    await page.keyboard.press('Enter');
    await popover.waitFor({ state: 'visible' });
    expect(await trigger.getAttribute('aria-expanded')).toBe('true');
    await expect.poll(() => option('Center').evaluate((element) => element === document.activeElement)).toBe(true);
    // Returning to the cached ink frame does not restore the worker's retained
    // base, now owned by Center. Hold the real background rebuild response.
    await page.evaluate((index) => {
        (Reflect.get(window, '__sc3bProbe') as IProbe).holdNextBasePreviewPage = index;
    }, FACING_FIXTURE_INDEX);
    await option('Follow ink').click();
    await popover.waitFor({ state: 'hidden' });
    expect(await trigger.getAttribute('aria-expanded')).toBe('false');
    await expect.poll(() => trigger.textContent().then((text) => text?.trim())).toBe('Follow ink');
    await expect.poll(() => trigger.evaluate((element) => element === document.activeElement)).toBe(true);
    // The cached pixels remain usable while the background refresh is held;
    // unlike the normal preview-ready predicate, this allows its progress bar.
    await page.waitForFunction(
        (centerUrl) => {
            const images = [...document.querySelectorAll<HTMLImageElement>('.cleaned-outputs img.preview-pixel')];
            const leftImage = images.find((image) => image.closest('[data-output-half="left"]') !== null);
            const control = leftImage?.closest('.uniform-canvas')?.querySelector('.placement-control');
            return (
                images.length === 2 &&
                images.every((image) => image.complete && image.naturalWidth > 0) &&
                leftImage?.getAttribute('src') !== centerUrl &&
                control?.closest('[inert]') === null
            );
        },
        centerPixelsUrl,
        { timeout: 30_000 },
    );
    await page.waitForFunction(() => (Reflect.get(window, '__sc3bProbe') as IProbe).heldBasePreview !== null, undefined, {
        timeout: 30_000,
    });
}

// Cleaned output pages are always composed on white paper in the saved PDF, so
// their margin canvas stays white even after switching the app to dark theme.
async function checkScanSegments(page: Page) {
    for (const name of ['Rotation', 'Reading order', 'Preview comparison']) {
        await expectSegmentContrast(page.getByRole('radiogroup', { name, exact: true }));
    }
}

async function exerciseDarkThemeCleanedPaper(page: Page) {
    await checkScanSegments(page);
    const strokes = () =>
        page.locator('.cleaned-outputs .content-overlay').evaluateAll((boxes) =>
            boxes.map((box) => {
                const style = getComputedStyle(box);
                return style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) > 0 ? style.outlineColor : null;
            }),
        );
    const lightInk = await strokes();
    expect(lightInk).toEqual([expect.any(String), expect.any(String)]);
    const sourceTabId = (await page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id'))!;
    await page
        .getByRole('button', {
            name: 'New Tab',
            exact: true,
        })
        .click();
    await expect.poll(() => page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id')).not.toBe(sourceTabId);
    const settingsTabId = (await page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id'))!;
    await page
        .getByRole('button', {
            name: 'Settings',
            exact: true,
        })
        .filter({ visible: true })
        .first()
        .click();
    const themeGroup = page.locator('.settings-grid:not([inert])').getByRole('radiogroup', {
        name: 'Theme',
        exact: true,
    });
    await themeGroup.locator('label').filter({ hasText: 'Dark' }).click();
    await expect.poll(() => page.evaluate(() => document.documentElement.classList.contains('dark'))).toBe(true);
    await expectSegmentContrast(themeGroup);
    await page.locator(`.tab[data-tab-id="${settingsTabId}"] .tab-close`).click();
    await expect.poll(() => page.locator('.tab.is-active[data-tab-id]').getAttribute('data-tab-id')).toBe(sourceTabId);
    await page.locator('.scan-cleanup-surface').waitFor({ state: 'visible' });
    await page.waitForFunction(isScanCleanupFacingPreviewReady, FACING_FIXTURE_INDEX, { timeout: 30_000 });

    await checkScanSegments(page);
    const appearance = await page.evaluate(() => {
        const toRgba = (color: string) => {
            const canvas = document.createElement('canvas');
            canvas.width = 1;
            canvas.height = 1;
            const context = canvas.getContext('2d')!;
            context.fillStyle = color;
            context.fillRect(0, 0, 1, 1);
            return Array.from(context.getImageData(0, 0, 1, 1).data);
        };
        const surface = document.querySelector<HTMLElement>('.scan-cleanup-surface .preview-surface')!;
        const pages = [...document.querySelectorAll<HTMLElement>('.cleaned-outputs .uniform-canvas')].map((frame) => {
            const frameRect = frame.getBoundingClientRect();
            const imageRect = frame.querySelector<HTMLElement>('.placed-image')!.getBoundingClientRect();
            return {
                rgba: toRgba(getComputedStyle(frame).backgroundColor),
                hasExposedMargin: frameRect.width > imageRect.width + 1 || frameRect.height > imageRect.height + 1,
            };
        });
        return {
            dark: document.documentElement.classList.contains('dark'),
            surfaceRgba: toRgba(getComputedStyle(surface).backgroundColor),
            pages,
        };
    });
    expect(appearance.dark).toBe(true);
    expect(await strokes(), 'Crop ink stays dark on the same white paper').toEqual(lightInk);
    await page.emulateMedia({ forcedColors: 'active' });
    try {
        expect(await strokes(), 'Both crop outlines survive forced colors').toEqual([expect.any(String), expect.any(String)]);
    } finally {
        await page.emulateMedia({ forcedColors: 'none' });
    }
    expect(appearance.surfaceRgba[3]).toBe(255);
    expect(Math.max(...appearance.surfaceRgba.slice(0, 3))).toBeLessThan(128);
    expect(appearance.pages).toHaveLength(2);
    for (const cleanedPage of appearance.pages) {
        expect(cleanedPage.rgba).toEqual([255, 255, 255, 255]);
        expect(cleanedPage.hasExposedMargin).toBe(true);
    }
}

describe('browser Scan Cleanup workspace', () => {
    it(
        'changes the document margins without restarting detection',
        async () => {
            const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
            try {
                const page = await context.newPage();
                await installProbe(page);
                await openWorkspace(page, await createFixture(0.25));
                await assertBrowserScope(page);
                await waitForPixels(page, 1);
                // Margins are paper around the picture, so the picture takes a
                // smaller share of its page while its own pixels stay the same.
                const pictureShare = () =>
                    page.evaluate(() => {
                        const frame = document.querySelector<HTMLElement>('.cleaned-outputs .uniform-canvas')!;
                        return frame.querySelector('.placed-image')!.getBoundingClientRect().width / frame.getBoundingClientRect().width;
                    });
                const previous = await pictureShare();
                const starts = () => page.evaluate(() => (Reflect.get(window, '__sc3bProbe') as IProbe).detectionStarts);
                const initialStarts = await starts();
                expect(initialStarts).toBeGreaterThan(0);
                await page.locator('[data-settings-tab="document"]').click();
                const linked = page.getByRole('switch', { name: 'Link margins', exact: true });
                if ((await linked.getAttribute('aria-checked')) !== 'true') {
                    await linked.click();
                }
                const margin = page.getByRole('spinbutton', { name: 'All sides (mm)', exact: true });
                await margin.click();
                await margin.press('ControlOrMeta+a');
                await margin.press('1');
                await margin.press('0');
                await margin.press('Tab');
                await expect.poll(() => margin.inputValue()).toBe('10');
                await expect.poll(pictureShare).toBeLessThan(previous * 0.8);
                await waitForPixels(page, 1);
                await assertBrowserScope(page);
                expect(await starts()).toBe(initialStarts);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it(
        'keeps compact cleanup progress and completion actions readable and reachable',
        async () => {
            const context = await lifecycle.browser.newContext({
                viewport: { width: 360, height: 786 },
                hasTouch: true,
                isMobile: true,
                reducedMotion: 'reduce',
            });
            try {
                const page = await context.newPage();
                const pdf = await PDFDocument.create();
                const pageSizes: ReadonlyArray<readonly [number, number]> = [
                    [612, 792],
                    [792, 612],
                    [420, 595],
                    [612, 792],
                    [595, 842],
                    [612, 792],
                ];
                for (const [index, [width, height]] of pageSizes.entries()) {
                    pdf.addPage([width, height]).drawText(`Cleanup page ${String(index + 1)}`, { x: 60, y: height - 92 });
                }
                await openPdfFromChooser(page, {
                    name: 'compact-cleanup.pdf',
                    mimeType: 'application/pdf',
                    buffer: Buffer.from(await pdf.save()),
                });
                await settleActiveOpen(page);
                await page.getByRole('button', { name: 'More tools' }).tap();
                await page.getByRole('menuitem', { name: 'Clean up scan…' }).tap();
                const surface = page.locator('.scan-cleanup-surface');
                await surface.waitFor();
                await expect.poll(() => page.getByRole('main', { name: 'Scan cleanup', exact: true }).count()).toBe(1);
                await expect.poll(() => surface.getByRole('heading', { name: 'Scan cleanup', level: 1, exact: true }).count()).toBe(1);
                const zoom = surface.getByRole('button', { name: 'Zoom in', exact: true });
                const comparison = surface.locator('.preview-comparison-control button').first();
                for (const button of [zoom, comparison]) {
                    await expect.poll(async () => (await button.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(48);
                    expect((await button.boundingBox())?.width).toBeGreaterThanOrEqual(48);
                }
                await setViewportSizeAndSettle(page, { width: 320, height: 720 });
                const bar = page.locator('.compact-scan-mode-bar');
                await expectTouchButtonRows(bar.locator('button'), 2);
                expect(await bar.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
                const controlsTrigger = bar.getByRole('button', { name: 'Controls', exact: true });
                await controlsTrigger.tap();
                const controls = page.getByRole('dialog', { name: 'Scan cleanup', exact: true });
                await expect.poll(() => controls.boundingBox()).toMatchObject({ x: 0, y: 0, width: 320, height: 720 });
                expect(await controls.locator('[data-slot="body"]').evaluate((element) => getComputedStyle(element).overflowY)).toBe(
                    'hidden',
                );
                expect(
                    await controls.locator('.scan-cleanup-settings-scroll').evaluate((element) => getComputedStyle(element).overflowY),
                ).toBe('auto');
                expect(await surface.locator('.scan-cleanup-workspace').getAttribute('aria-hidden')).toBe('true');
                expect(
                    await surface.locator('.scan-cleanup-workspace').evaluate((element) => element instanceof HTMLElement && element.inert),
                ).toBe(true);
                const details = controls.locator('.scan-cleanup-details-trigger');
                await expect.poll(async () => (await details.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(48);
                await details.tap();
                const disclosure = controls.locator('.scan-cleanup-inline-details');
                const copy = disclosure.locator('.scan-cleanup-details-copy');
                await expect.poll(() => disclosure.getAttribute('open')).not.toBeNull();
                expect(await copy.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
                const lastParagraph = copy.locator('p').last();
                await lastParagraph.scrollIntoViewIfNeeded();
                expect(
                    await lastParagraph.evaluate((element) => {
                        const box = element.getBoundingClientRect();
                        const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
                        return hit !== null && (hit === element || element.contains(hit));
                    }),
                ).toBe(true);
                await controls.getByRole('button', { name: 'Pages', exact: true }).tap();
                const sourcePages = controls.getByRole('grid', { name: 'Source pages' });
                await sourcePages.waitFor({ state: 'visible' });
                expect(await sourcePages.getAttribute('aria-rowcount')).toBe('6');
                const selectedRow = sourcePages.getByRole('row', { name: 'Go to page 1', exact: true, selected: true });
                await selectedRow.waitFor({ state: 'visible' });
                const pageToggle = selectedRow.getByRole('gridcell').getByRole('switch').first();
                expect(await pageToggle.getAttribute('aria-label')).toBe('Include in output');
                await pageToggle.tap();
                await expect.poll(() => pageToggle.getAttribute('aria-checked')).toBe('false');
                expect(await pageToggle.getAttribute('aria-label')).toBe('Excluded from output');
                await pageToggle.tap();
                await expect.poll(() => pageToggle.getAttribute('aria-checked')).toBe('true');
                expect(await pageToggle.getAttribute('aria-label')).toBe('Include in output');
                expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
                await controls.waitFor({ state: 'hidden' });
                await expect.poll(() => controlsTrigger.evaluate((element) => element === document.activeElement)).toBe(true);
                await controlsTrigger.tap();
                await sourcePages.waitFor({ state: 'visible' });
                await controls.getByRole('button', { name: 'Settings', exact: true }).tap();
                if ((await disclosure.getAttribute('open')) !== null) {
                    await details.tap();
                }
                const rotation = controls.getByRole('radiogroup', { name: 'Rotation', exact: true });
                for (const viewport of [
                    { width: 320, height: 720 },
                    { width: 390, height: 844 },
                    { width: 360, height: 786 },
                    { width: 412, height: 915 },
                ]) {
                    await setViewportSizeAndSettle(page, viewport);
                    await expectTouchButtonRows(rotation.getByRole('radio'), 4);
                }
                const rotate270 = rotation.getByRole('radio', { name: '270°', exact: true });
                await rotate270.scrollIntoViewIfNeeded();
                await expect
                    .poll(() =>
                        rotate270.evaluate(
                            (element) =>
                                new Promise<boolean>((resolveStable) => {
                                    const before = element.getBoundingClientRect().y;
                                    requestAnimationFrame(() =>
                                        requestAnimationFrame(() => resolveStable(element.getBoundingClientRect().y === before)),
                                    );
                                }),
                        ),
                    )
                    .toBe(true);
                const rotationBox = await rotate270.boundingBox();
                if (!rotationBox) {
                    throw new Error('Rotation button has no bounding box');
                }
                await rotate270.tap({
                    position: { x: Math.max(1, Math.floor(rotationBox.width - 2)), y: Math.floor(rotationBox.height / 2) },
                });
                await expect.poll(() => rotate270.getAttribute('aria-checked')).toBe('true');
                const rotate0 = rotation.getByRole('radio', { name: '0°', exact: true });
                await rotate0.tap();
                await expect.poll(() => rotate0.getAttribute('aria-checked')).toBe('true');
                const skipBlank = page.getByRole('checkbox', { name: 'Skip blank pages', exact: true });
                const skipRow = controls.locator('.scan-cleanup-check').filter({ has: skipBlank });
                await skipRow.scrollIntoViewIfNeeded();
                // Read the row and its checkbox in one frame once the row stands still for two frames.
                await expect
                    .poll(() =>
                        skipRow.evaluate(
                            (row) =>
                                new Promise<boolean>((resolve) => {
                                    const before = row.getBoundingClientRect().y;
                                    requestAnimationFrame(() =>
                                        requestAnimationFrame(() => resolve(row.getBoundingClientRect().y === before)),
                                    );
                                }),
                        ),
                    )
                    .toBe(true);
                const skipRowBox = await skipRow.evaluate((row) => {
                    const box = row.getBoundingClientRect();
                    const checkbox = row.querySelector('[role="checkbox"]')!.getBoundingClientRect();
                    return { height: box.height, y: box.y, checkboxMiddle: checkbox.y + checkbox.height / 2 };
                });
                expect(skipRowBox.height).toBeGreaterThanOrEqual(48);
                expect(Math.abs(skipRowBox.y + skipRowBox.height / 2 - skipRowBox.checkboxMiddle)).toBeLessThanOrEqual(1);
                const checked = await skipBlank.getAttribute('aria-checked');
                // Use locator.tap with an edge offset instead of pre-measured viewport coordinates:
                // background detection can mount outputEstimate above skipRow between measure and tap.
                await skipRow.tap({ position: { x: 2, y: 2 } });
                await expect.poll(() => skipBlank.getAttribute('aria-checked')).not.toBe(checked);
                await skipRow.tap({ position: { x: 2, y: 2 } });
                await expect.poll(() => skipBlank.getAttribute('aria-checked')).toBe(checked);
                const output = controls.getByRole('combobox', { name: 'Output', exact: true });
                await expect.poll(async () => (await output.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(48);
                await output.tap();
                await page.getByRole('option', { name: 'Black and white', exact: true }).tap();
                await expect.poll(() => output.innerText()).toContain('Black and white');
                await expect.poll(() => output.getAttribute('aria-expanded')).toBe('false');
                await output.tap();
                await page.getByRole('option', { name: 'Auto per page', exact: true }).tap();
                await expect.poll(() => output.innerText()).toContain('Auto per page');
                await expect.poll(() => output.getAttribute('aria-expanded')).toBe('false');
                await page.keyboard.press('Escape');
                await controls.waitFor({ state: 'hidden' });
                await expect.poll(() => controlsTrigger.evaluate((element) => element === document.activeElement)).toBe(true);
                await controlsTrigger.tap();
                expect(await controls.getByRole('button', { name: 'Settings', exact: true }).getAttribute('aria-pressed')).toBe('true');
                await controls.getByRole('button', { name: 'Back', exact: true }).tap();
                await controls.waitFor({ state: 'hidden' });
                await expect.poll(() => zoom.isEnabled()).toBe(true);
                await zoom.tap();
                await expect.poll(() => surface.getByRole('button', { name: 'Zoom out', exact: true }).isEnabled()).toBe(true);
                expect(await zoom.evaluate((element) => element.closest('[inert], [aria-hidden="true"]') === null)).toBe(true);
                await setViewportSizeAndSettle(page, { width: 844, height: 390 });
                await expect
                    .poll(async () => (await surface.locator('.preview-surface').boundingBox())?.height ?? 0)
                    .toBeGreaterThanOrEqual(48);
                await expectTouchButtonRows(bar.locator('button'), 2);
                expect(await surface.locator('.scan-cleanup-workspace').evaluate((element) => getComputedStyle(element).overflowY)).toBe(
                    'hidden',
                );
                await setViewportSizeAndSettle(page, { width: 360, height: 786 });
                await page.locator('.compact-scan-mode-bar').getByRole('button', { name: 'Clean up', exact: true }).tap();
                await page.getByRole('button', { name: 'Hide', exact: true }).waitFor();
                await page.locator('.compact-scan-mode-bar').getByRole('button', { name: 'Cancel', exact: true }).waitFor();
                await page.locator('.scan-cleanup-activity-trigger').tap();
                const timeline = page.getByRole('dialog', { name: 'Scan cleanup progress', exact: true });
                await timeline.waitFor();
                await expect.poll(() => timeline.boundingBox()).toMatchObject({ x: 0, y: 0, width: 360, height: 786 });
                expect(await page.evaluate(() => !window.dispatchEvent(new Event('evb:back', { cancelable: true })))).toBe(true);
                await timeline.waitFor({ state: 'hidden' });
                await page.locator('.preview-viewport-caption.is-cleaning').filter({ visible: true }).first().waitFor();
                const measurements = await page.evaluate(() =>
                    ['.scan-cleanup-activity-detail', '.scan-cleanup-activity-line', '.preview-viewport-caption.is-cleaning'].map(
                        (selector) => {
                            const node = Array.from(document.querySelectorAll<HTMLElement>(selector)).find(
                                (element) => element.getClientRects().length > 0,
                            );
                            if (!node) {
                                return { selector, dimensions: null };
                            }
                            const style = getComputedStyle(node);
                            return {
                                selector,
                                dimensions: {
                                    width: node.clientWidth,
                                    height: node.clientHeight,
                                    scrollWidth: node.scrollWidth,
                                    scrollHeight: node.scrollHeight,
                                    lineHeight: parseFloat(style.lineHeight),
                                    fontSize: parseFloat(style.fontSize),
                                },
                            };
                        },
                    ),
                );
                for (const { selector, dimensions } of measurements) {
                    if (!dimensions) {
                        throw new Error(`No visible element for ${selector}`);
                    }
                    expect(dimensions.width, selector).toBeGreaterThan(0);
                    expect(dimensions.height, selector).toBeGreaterThan(0);
                    expect(dimensions.scrollWidth, selector).toBeLessThanOrEqual(dimensions.width + 1);
                    expect(dimensions.scrollHeight, selector).toBeLessThanOrEqual(dimensions.height + 1);
                    expect(dimensions.lineHeight, selector).toBeGreaterThanOrEqual(dimensions.fontSize);
                }
                const toast = page.locator('.app-toast').filter({ hasText: 'Scan cleanup complete' });
                await toast.waitFor({ timeout: scanCleanupUiTimeoutMs });
                const save = toast.getByRole('button', { name: 'Save as…' });
                await save.waitFor();
                expect((await save.boundingBox())?.height).toBeGreaterThanOrEqual(48);
                const badge = page.locator('.compact-tab-count');
                await badge.waitFor();
                const [badgeBox, iconBox] = await Promise.all([badge.boundingBox(), page.locator('.app-menu-trigger-icon').boundingBox()]);
                expect(badgeBox).not.toBeNull();
                expect(iconBox).not.toBeNull();
                // Material's badge sits on the icon's top end corner, inside the 48px target.
                expect(badgeBox!.x + badgeBox!.width).toBeGreaterThanOrEqual(iconBox!.x + iconBox!.width);
                expect(badgeBox!.y).toBeLessThanOrEqual(iconBox!.y);
                expect(badgeBox!.x).toBeGreaterThan(iconBox!.x);
                await page.getByRole('button', { name: 'More tools' }).tap();
                await expect
                    .poll(() =>
                        page.getByRole('menuitem').evaluateAll((items) => {
                            const openToast = document.querySelector<HTMLElement>(".app-toast[data-state='open']");
                            if (!openToast || !openToast.textContent?.includes('Scan cleanup complete')) {
                                return false;
                            }
                            const toastRect = openToast.getBoundingClientRect();
                            return items.some((item) => {
                                const rect = item.getBoundingClientRect();
                                const x = rect.left + rect.width / 2;
                                const y = rect.top + rect.height / 2;
                                if (
                                    rect.width === 0 ||
                                    rect.height === 0 ||
                                    item.getAttribute('aria-disabled') === 'true' ||
                                    x < toastRect.x ||
                                    x > toastRect.x + toastRect.width ||
                                    y < toastRect.y ||
                                    y > toastRect.y + toastRect.height
                                ) {
                                    return false;
                                }
                                const hit = document.elementFromPoint(x, y);
                                return hit === item || item.contains(hit);
                            });
                        }),
                    )
                    .toBe(true);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it('aligns a narrow index in Auto/Ink and saves the facing order and per-half placement', async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1440, height: 600 } });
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
                .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), { timeout: 90_000 })
                .toBe('completed');

            await page.waitForFunction(isScanCleanupFacingPreviewReady, FACING_FIXTURE_INDEX, { timeout: 30_000 });
            await exercisePageListResize(page);
            await exercisePlacementPopover(page);
            const preview = async () =>
                (await page.evaluate(readScanCleanupFacingPreview)).map(({ half, png, dpi }) => ({
                    half,
                    dpi,
                    ...facingInk(Buffer.from(png, 'base64'), dpi),
                }));
            const before = await preview();
            expect(before.map(({ half }) => half)).toEqual(['left', 'right']);
            const [left, right] = before;
            for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
                expect(left![landmark]).not.toBeNull();
                expect(right![landmark]).not.toBeNull();
                expect(Math.abs(left![landmark]! - right![landmark]!)).toBeLessThan((2 * 72) / 25.4);
            }
            expect(left!.tallestColumnShare).toBeLessThan(0.42);

            const leftControl = page.locator('.placement-control[aria-label*="left half"]');
            await dragPlacementThroughPreviewRebuild(page, leftControl);
            await page.waitForFunction(isScanCleanupFacingPreviewReady, FACING_FIXTURE_INDEX, { timeout: 30_000 });
            await expect
                .poll(async () => {
                    const placedX = (await preview()).find(({ half }) => half === 'left')?.bodyX;
                    return placedX != null && placedX !== left!.bodyX;
                })
                .toBe(true);
            const placed = (await preview()).find(({ half }) => half === 'left')!;
            // Switching tabs refits the preview. Check that the actual edit
            // survives that transition before changing the reading order.
            await exerciseDarkThemeCleanedPaper(page);
            expect((await preview()).find(({ half }) => half === 'left')?.bodyX).toBe(placed.bodyX);
            await page.getByRole('radio', { name: 'Right to left', exact: true }).click();
            await page.getByRole('checkbox', { name: 'Skip blank pages', exact: true }).check();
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
            await plateThumbnail.click({ modifiers: ['ControlOrMeta'] });
            await page.locator('[data-settings-tab="pages"]').click();
            await page.locator('[data-run-selection]').click();
            await expect.poll(() => newDocumentRef(page, original), { timeout: 120_000 }).toBe(true);
            await settleActiveOpen(page);
            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const savedBytes = await readDownloadBytes(download);
            const saved = await inspectConversionPdf(savedBytes);
            const stamp = decodeScanCleanupProvenanceStampHex(saved.stamps[0]!);
            const indexOptions = stamp.effectiveOptions.perSourcePage.find(
                ({ sourcePage }) => sourcePage === FACING_FIXTURE_INDEX,
            )?.options;
            expect(indexOptions).toMatchObject({ layoutMode: 'auto', pageAlignment: 'ink', readingOrder: 'rtl', skipBlankPages: true });
            expect(indexOptions?.placementOverrides.left).toBe('top-center');
            expect(indexOptions?.placementOverrides.right).toBeUndefined();
            expect(stamp.outputMappings.filter(({ sourcePage }) => sourcePage === FACING_FIXTURE_INDEX).map(({ half }) => half)).toEqual([
                'right',
                'left',
            ]);
            expect(saved.pages).toHaveLength(4);
            const loadingTask = getDocument({ data: Uint8Array.from(savedBytes), ...createPdfjsNodeDocumentOptions() });
            try {
                const pdf = await loadingTask.promise;
                const savedInk = async (source: number, half: 'left' | 'right', dpi = placed.dpi) => {
                    const ordinal = stamp.outputMappings.find((entry) => entry.sourcePage === source && entry.half === half)?.outputOrdinal;
                    expect(ordinal).toBeTypeOf('number');
                    const savedPage = await pdf.getPage(ordinal!);
                    const viewport = savedPage.getViewport({ scale: dpi / 72 });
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
                    expect(printed[landmark], JSON.stringify({ landmark, printed, placed })).not.toBeNull();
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
    describe('conversion modes', { concurrent: false }, () => {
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
                    ({ bytes: sourceBytes, inspection: source } = await conversionSource());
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
                    console.info('Scan Cleanup conversion setup timing', JSON.stringify({ setupMs }));
                    await mkdir(evidenceRoot, { recursive: true });
                    await writeFile(join(evidenceRoot, 'conversion-setup.json'), JSON.stringify({ setupMs }, null, 2));
                }
                const modeDirectory = join(evidenceRoot, `conversion-${mode.name.toLowerCase().replaceAll(' ', '-')}`);
                await mkdir(modeDirectory, { recursive: true });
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
                    const cleanUp = page.locator('.scan-cleanup-toolbar button').filter({ hasText: /^Clean up/u });
                    observations.beforeRun = {
                        detection: await page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'),
                        selectedMode: mode.name,
                        cleanUpDisabled: await cleanUp.isDisabled(),
                        disabledReason: await page.locator('[data-run-disabled-reason]').allTextContents(),
                        sourceRef,
                        sourceTabId,
                        tabCount,
                    };
                    await page.screenshot({ path: join(modeDirectory, 'before-run.png') });
                    console.info('Browser Scan Cleanup conversion ready', JSON.stringify(observations.beforeRun));
                    await assertBrowserScope(page);
                    await cleanUp.click();
                    const meter = page.locator('.scan-cleanup-run-meter [role="progressbar"]');
                    await meter.waitFor({ state: 'visible' });
                    observations.progress = {
                        text: await meter.getAttribute('aria-valuetext'),
                        cancelOrFinishing: await page.locator('.scan-cleanup-toolbar-primary-action').innerText(),
                    };
                    expect(observations.progress).toMatchObject({ cancelOrFinishing: expect.stringMatching(/Cancel|Finishing/u) });
                    await page.screenshot({ path: join(modeDirectory, 'progress.png') });
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count(), { timeout: 60_000 }).toBe(tabCount + 1);
                    await expect.poll(() => newDocumentRef(page, sourceRef), { timeout: 30_000 }).toBe(true);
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
                    await page.getByRole('menuitem', { name: /^Save As/u }).click();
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
                    await page.screenshot({ path: join(modeDirectory, 'output-tab.png') });
                    // Closing the saved result returns to the still-mounted source.
                    // Done would unmount Scan Cleanup and needlessly detect it again.
                    await page.locator(`.tab[data-tab-id="${outputTabId}"] .tab-close`).click();
                    await expect.poll(() => page.locator('.tab[data-tab-id]').count()).toBe(tabCount);
                    await expect.poll(() => documentRef(page), { timeout: 30_000 }).toBe(sourceRef);
                    await page.locator('.scan-cleanup-surface').waitFor({ state: 'visible' });
                    // Exercise the source controls after every result, including the
                    // final mode, without tearing down its completed detection.
                    const advanced = page.getByRole('button', {
                        name: 'Advanced',
                        exact: true,
                    });
                    if (mode.name === 'Keep original images') {
                        expect(await advanced.count()).toBe(0);
                        await page.locator('[data-settings-tab="pages"]').click();
                        await page.locator('[data-settings-tab-panel="pages"]').waitFor({ state: 'visible' });
                        await page.locator('[data-settings-tab="document"]').click();
                        await page.locator('[data-settings-tab-panel="document"]').waitFor({ state: 'visible' });
                    } else {
                        if (mode.name === 'Gray') {
                            await exerciseBwThreshold(page);
                            await page.screenshot({ path: join(modeDirectory, 'bw-threshold.png') });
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
                            .waitFor({ state: 'visible' });
                    }
                    await page.screenshot({ path: join(modeDirectory, 'source-still-usable.png') });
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
                    await page.screenshot({ path: join(modeDirectory, 'failure.png') }).catch(() => undefined);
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
                await page.screenshot({ path: join(evidenceRoot, `${stage}-page-${String(pageNumber)}.png`) });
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
                await page.getByRole('menuitem', { name: /^Save As/u }).click();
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
                await page.reload({ waitUntil: 'domcontentloaded' });
                recordPhase('reload document ready');
                await waitForOpenFileReady(page);
                recordPhase('reloaded app ready');
                await page
                    .getByRole('button', { name: /sc3b-three-scans\.pdf/u })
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

    it(
        'keeps page detail visible outside a focused manual zone on click and Tab',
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
                await openWorkspace(page, await createFixture(0.25));
                await assertBrowserScope(page);
                await waitForPixels(page, 1);

                await page
                    .getByRole('button', {
                        name: 'Edit picture and fill zones',
                        exact: true,
                    })
                    .click();
                const overlay = page.locator('.zone-editor-overlay');
                const polygons = page.locator('.zone-editor-polygons');
                await polygons.waitFor({ state: 'visible' });
                await expect.poll(() => overlay.evaluate((element) => element.closest('[inert]') === null)).toBe(true);
                await waitForPixels(page, 1);

                const drawBox = (await polygons.boundingBox())!;
                expect(drawBox).not.toBeNull();
                await page.mouse.move(drawBox.x + drawBox.width * 0.32, drawBox.y + drawBox.height * 0.34);
                await page.mouse.down();
                await page.mouse.move(drawBox.x + drawBox.width * 0.52, drawBox.y + drawBox.height * 0.52, { steps: 6 });
                await page.mouse.up();

                const zone = page.getByRole('button', {
                    name: 'Zone 1: Picture',
                    exact: true,
                });
                await zone.waitFor({ state: 'visible' });
                // Drawing a zone invalidates detection and the preview frame; wait for both to
                // settle so .drag-overlay-layer cannot flip inert and blur the focused zone mid-check.
                await assertBrowserScope(page);
                await expect.poll(() => overlay.evaluate((element) => element.closest('[inert]') === null)).toBe(true);
                await waitForPixels(page, 1);

                const overlayBox = (await polygons.boundingBox())!;
                const zoneBox = (await zone.boundingBox())!;
                expect(overlayBox).not.toBeNull();
                expect(zoneBox).not.toBeNull();
                const deselectPoint = {
                    x: overlayBox.x + overlayBox.width * 0.9,
                    y: overlayBox.y + overlayBox.height * 0.9,
                };
                const outsideClip = {
                    x: Math.round(overlayBox.x + overlayBox.width * 0.04),
                    y: Math.round(overlayBox.y + overlayBox.height * 0.03),
                    width: Math.max(24, Math.round(overlayBox.width * 0.18)),
                    height: Math.max(24, Math.round(overlayBox.height * 0.15)),
                };
                const zoneClip = {
                    x: Math.max(0, Math.floor(zoneBox.x - 8)),
                    y: Math.max(0, Math.floor(zoneBox.y - 8)),
                    width: Math.ceil(zoneBox.width + 16),
                    height: Math.ceil(zoneBox.height + 16),
                };

                await page.mouse.click(deselectPoint.x, deselectPoint.y);
                await expect.poll(() => zone.getAttribute('aria-pressed')).toBe('false');
                await expect.poll(() => overlay.evaluate((element) => element === document.activeElement)).toBe(true);
                const unfocusedOutside = await page.screenshot({ clip: outsideClip });
                expect(
                    clipLuminanceContrast(unfocusedOutside),
                    'the sampled region outside the zone shows real page detail',
                ).toBeGreaterThan(40);

                await page.mouse.click(zoneBox.x + zoneBox.width / 2, zoneBox.y + zoneBox.height / 2);
                await page.mouse.move(deselectPoint.x, deselectPoint.y);
                await expect.poll(() => zone.getAttribute('aria-pressed')).toBe('true');
                await expect.poll(() => zone.evaluate((element) => element === document.activeElement)).toBe(true);
                const clickFocusedOutside = await page.screenshot({ clip: outsideClip });
                const clickFocusedZone = await page.screenshot({ clip: zoneClip });

                await page.mouse.click(deselectPoint.x, deselectPoint.y);
                await expect.poll(() => zone.getAttribute('aria-pressed')).toBe('false');
                await expect.poll(() => overlay.evaluate((element) => element === document.activeElement)).toBe(true);
                await page.keyboard.press('Tab');
                await expect.poll(() => zone.getAttribute('aria-pressed')).toBe('true');
                await expect
                    .poll(() => zone.evaluate((element) => element === document.activeElement && element.matches(':focus-visible')))
                    .toBe(true);
                const tabFocusedOutside = await page.screenshot({ clip: outsideClip });
                const tabFocusedZone = await page.screenshot({ clip: zoneClip });

                const clickOutsideChanged = changedPixelFraction(unfocusedOutside, clickFocusedOutside);
                const tabOutsideChanged = changedPixelFraction(unfocusedOutside, tabFocusedOutside);
                const tabFocusVisibleChanged = changedPixelFraction(clickFocusedZone, tabFocusedZone);
                const summary = JSON.stringify({
                    clickOutsideChanged,
                    tabOutsideChanged,
                    tabFocusVisibleChanged,
                });
                expect(clickOutsideChanged, `click focus must not flood pixels outside the zone (${summary})`).toBeLessThan(0.02);
                expect(tabOutsideChanged, `keyboard Tab focus must not flood pixels outside the zone (${summary})`).toBeLessThan(0.02);
                expect(
                    tabFocusVisibleChanged,
                    `keyboard Tab focus must show a visible focus indicator around the zone (${summary})`,
                ).toBeGreaterThan(0.002);
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );

    it(
        'restores an evicted compact Scan Cleanup tab after cleanup without stale finishing notice or opening overlay',
        async () => {
            const context = await lifecycle.browser.newContext({
                hasTouch: true,
                isMobile: true,
                viewport: {
                    width: 390,
                    height: 844,
                },
            });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await openPdfFromChooser(page, await createFixture(0.25));
                await settleActiveOpen(page);
                await page.evaluate(() => {
                    (Reflect.get(window, '__setTabMemoryPolicyForE2E') as ((policy: 'aggressive' | 'conservative') => void) | undefined)?.(
                        'aggressive',
                    );
                });
                const sourceRef = await documentRef(page);
                expect(sourceRef).toBeTruthy();

                await page.getByRole('button', { name: 'More tools' }).tap();
                await page.getByRole('menuitem', { name: 'Clean up scan…', exact: true }).tap();
                await page.locator('.scan-cleanup-surface').waitFor({ state: 'visible' });
                await expect
                    .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), { timeout: 90_000 })
                    .toBe('completed');
                await waitForPixels(page, 1);

                // Run cleanup to completion so the generated PDF opens in a new tab and evicts the source tab.
                await page.locator('.compact-scan-mode-bar').getByRole('button', { name: 'Clean up', exact: true }).tap();
                await expect.poll(() => newDocumentRef(page, sourceRef), { timeout: 120_000 }).toBe(true);
                await settleActiveOpen(page);
                await expect.poll(() => page.locator('.workspace-host').count(), { timeout: 15_000 }).toBe(1);

                // Watch for any frame that shows the stale finishing notice or an opening indicator over Scan Cleanup.
                await page.evaluate(() => {
                    const seen = {
                        staleFinishingNotice: false,
                        openingIndicatorOverCleanup: false,
                    };
                    const sample = () => {
                        const surface = document.querySelector('.scan-cleanup-surface');
                        if (!surface) {
                            return;
                        }
                        if (document.querySelector('.scan-cleanup-toolbar')?.textContent?.includes('Cleanup is finishing')) {
                            seen.staleFinishingNotice = true;
                        }
                        if (document.querySelector('[data-testid="document-opening-indicator"]')) {
                            seen.openingIndicatorOverCleanup = true;
                        }
                    };
                    const observer = new MutationObserver(sample);
                    observer.observe(document.body, { childList: true, subtree: true, characterData: true });
                    Reflect.set(window, '__scanCleanupRestoreWatch', {
                        read: () => {
                            sample();
                            return { ...seen };
                        },
                        stop: () => observer.disconnect(),
                    });
                });

                // Return to the evicted source tab, which restores directly into Scan Cleanup.
                await page.getByRole('button', { name: 'Menu' }).tap();
                await page
                    .getByRole('menuitem', { name: /sc3b-three-scans\.pdf/u })
                    .first()
                    .tap();
                await page.locator('.scan-cleanup-surface').waitFor({ state: 'visible' });
                await waitForPixels(page, 1);

                // Trigger re-detection while restored in Scan Cleanup so the activity meter renders.
                await page.locator('.compact-scan-mode-bar').getByRole('button', { name: 'Controls', exact: true }).tap();
                await page.getByRole('button', { name: 'Pages', exact: true }).tap();
                const redetectButton = page.getByRole('button', { name: 'Detect layout for all pages', exact: true });
                await redetectButton.waitFor({ state: 'visible' });
                await redetectButton.tap();
                await page.getByRole('button', { name: 'Back', exact: true }).tap();

                // The restore open settles without reader paint, and the finished run never leaks its finishing notice.
                await expect.poll(() => page.locator('.workspace-host__opening-progress').count(), { timeout: 15_000 }).toBe(0);
                await expect
                    .poll(() => page.locator('.scan-cleanup-surface').getAttribute('data-detection-status'), { timeout: 90_000 })
                    .toBe('completed');
                const observed = await page.evaluate(() => {
                    const watch = Reflect.get(window, '__scanCleanupRestoreWatch') as {
                        read: () => { staleFinishingNotice: boolean; openingIndicatorOverCleanup: boolean };
                        stop: () => void;
                    };
                    const result = watch.read();
                    watch.stop();
                    return result;
                });
                expect(observed).toEqual({
                    staleFinishingNotice: false,
                    openingIndicatorOverCleanup: false,
                });

                // Leaving Scan Cleanup returns cleanly to the rendered reader page.
                await page.locator('.scan-cleanup-toolbar-done').tap();
                await page.locator('.scan-cleanup-surface').waitFor({ state: 'hidden' });
                await settleActiveOpen(page);
                await page
                    .locator('.page_container[data-page="1"][data-page-raster="current"] canvas')
                    .first()
                    .waitFor({ state: 'visible' });
                expect(problems).toEqual([]);
            } finally {
                await context.close();
            }
        },
        scanCleanupUiTimeoutMs,
    );
});
