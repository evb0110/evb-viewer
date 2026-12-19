import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { decodePng as decode, encodePng as encode } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument } from 'pdf-lib';
import { describe, expect, it, onTestFinished } from 'vitest';
import { SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR } from '@contracts/scan-cleanup/toolbarSelectors';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    clickVisibleToolbarButton,
    openPdfInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { type IWorkspaceExposeProbeWindow, readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';

const FIXTURE_DPI = 150;
const FIXTURE_WIDTH_PX = 720;
const FIXTURE_HEIGHT_PX = 960;

interface ITonalStatistics {
    darkFraction: number;
    lightFraction: number;
    lowGradientMidtoneFraction: number;
    midtoneFraction: number;
    populatedMidtoneBins: number;
}

/**
 * Builds a single-page grayscale scan carrying a bounded continuous-tone
 * manuscript/photographic plate (smooth shaded gradient + midtone structural
 * features inside a dark frame on bright paper) and a printed caption below.
 */
async function createTonalPlateFixturePdf(pdfPath: string) {
    const pixels = new Uint8Array(FIXTURE_WIDTH_PX * FIXTURE_HEIGHT_PX).fill(248);

    const fillRect = (left: number, top: number, width: number, height: number, shade: number) => {
        for (let y = top; y < top + height; y += 1) {
            pixels.fill(shade, y * FIXTURE_WIDTH_PX + left, y * FIXTURE_WIDTH_PX + left + width);
        }
    };

    // Bounded continuous-tone plate covering ~36% of the leaf interior.
    const plateLeft = 110;
    const plateTop = 120;
    const plateRight = 610;
    const plateBottom = 720;
    for (let y = plateTop; y < plateBottom; y += 1) {
        for (let x = plateLeft; x < plateRight; x += 1) {
            const isFrame = x < plateLeft + 10 || x >= plateRight - 10 || y < plateTop + 10 || y >= plateBottom - 10;
            if (isFrame) {
                pixels[y * FIXTURE_WIDTH_PX + x] = 36;
                continue;
            }
            const u = (x - plateLeft) / (plateRight - plateLeft);
            const v = (y - plateTop) / (plateBottom - plateTop);
            // Smooth continuous tone spanning gray 85..195 with a dark shadow band.
            const radial = Math.hypot(u - 0.5, v - 0.45);
            const smoothShade = Math.round(92 + u * 54 + v * 36 + Math.sin(radial * Math.PI * 2.5) * 18);
            const clamped = Math.max(70, Math.min(205, smoothShade));
            pixels[y * FIXTURE_WIDTH_PX + x] = clamped;
        }
    }

    // Add a crisp printed caption below the plate so the page mixes text + tone.
    for (let column = 0; column < 20; column += 1) {
        const left = 130 + column * 22;
        fillRect(left, 790, 8, 20, 28);
        fillRect(left + 8, 800, 7, 5, 28);
    }

    const doc = await PDFDocument.create();
    const image = await doc.embedPng(
        encode({
            width: FIXTURE_WIDTH_PX,
            height: FIXTURE_HEIGHT_PX,
            channels: 1,
            data: pixels,
        }),
    );
    const widthPt = (FIXTURE_WIDTH_PX / FIXTURE_DPI) * 72;
    const heightPt = (FIXTURE_HEIGHT_PX / FIXTURE_DPI) * 72;
    doc.addPage([widthPt, heightPt]).drawImage(image, {
        x: 0,
        y: 0,
        width: widthPt,
        height: heightPt,
    });
    writeFileSync(pdfPath, await doc.save());
    return measureGrayscaleTonalStatistics(pixels, FIXTURE_WIDTH_PX, FIXTURE_HEIGHT_PX);
}

/**
 * Classifier-independent grayscale tonal evidence mirroring the midtone-collapse
 * criteria in `tonal_evidence.rs` and `scan-cleanup-artifact-audit.py`: a
 * collapsed 1-bit bilevel export has near-zero low-gradient midtones and very
 * few populated midtone histogram bins.
 */
function measureGrayscaleTonalStatistics(gray: Uint8Array, width: number, height: number, stride = 1): ITonalStatistics {
    const insetX = Math.max(2, Math.round(width * 0.04));
    const insetY = Math.max(2, Math.round(height * 0.04));
    const midLow = 50;
    const midHigh = 215;
    const bins = new Uint32Array(256);
    let total = 0;
    let dark = 0;
    let light = 0;
    let midtone = 0;
    let lowGradientMidtone = 0;

    const sample = (x: number, y: number) => gray[(y * width + x) * stride]!;

    for (let y = insetY; y < height - insetY; y += 1) {
        for (let x = insetX; x < width - insetX; x += 1) {
            const value = sample(x, y);
            bins[value]! += 1;
            total += 1;
            if (value < midLow) {
                dark += 1;
            } else if (value > midHigh) {
                light += 1;
            } else {
                midtone += 1;
                const maxDiff = Math.max(
                    Math.abs(value - sample(x - 1, y)),
                    Math.abs(value - sample(x + 1, y)),
                    Math.abs(value - sample(x, y - 1)),
                    Math.abs(value - sample(x, y + 1)),
                );
                if (maxDiff <= 12) {
                    lowGradientMidtone += 1;
                }
            }
        }
    }

    let populatedMidtoneBins = 0;
    for (let level = midLow; level <= midHigh; level += 1) {
        if (bins[level]! >= 16) {
            populatedMidtoneBins += 1;
        }
    }

    return {
        darkFraction: total > 0 ? dark / total : 0,
        lightFraction: total > 0 ? light / total : 0,
        lowGradientMidtoneFraction: total > 0 ? lowGradientMidtone / total : 0,
        midtoneFraction: total > 0 ? midtone / total : 0,
        populatedMidtoneBins,
    };
}

function renderExportedPageTonalStatistics(pdfPath: string, prefix: string) {
    execFileSync(resolveExternalPdfOracle('pdftoppm'), [
        '-f',
        '1',
        '-l',
        '1',
        '-singlefile',
        '-gray',
        '-png',
        '-r',
        String(FIXTURE_DPI),
        pdfPath,
        prefix,
    ]);
    const raster = decode(readFileSync(`${prefix}.png`));
    return measureGrayscaleTonalStatistics(new Uint8Array(raster.data), raster.width, raster.height, raster.channels);
}

describe('Electron E2E - Scan cleanup tonal preservation (AP-17d)', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-scan-cleanup-tonal-preservation-${Date.now()}`,
    });

    it('preserves continuous midtones on a tonal plate through the Electron Auto export path', async () => {
        const session = sessionFixture.getSession();
        const { page } = session;
        await session.command('windowResize', [1280, 900]);

        const scratchDir = mkdtempSync(join(tmpdir(), 'evb-e2e-tonal-preservation-'));
        onTestFinished(() => rm(scratchDir, { recursive: true, force: true }));

        const sourcePath = join(scratchDir, 'tonal-plate.pdf');
        const sourceStats = await createTonalPlateFixturePdf(sourcePath);
        expect(sourceStats.lowGradientMidtoneFraction).toBeGreaterThanOrEqual(0.25);
        expect(sourceStats.populatedMidtoneBins).toBeGreaterThanOrEqual(40);

        await openPdfInApp(page, sourcePath, 90_000);
        await waitForPdfLoaded(page, 90_000);
        await waitForViewerInteractive(page, 90_000);

        for (const toast of await page.$$('button[aria-label="Dismiss"]')) {
            if (await toast.isVisible()) {
                await clickAsUser(page, toast);
            }
        }
        await clickVisibleToolbarButton(page, 'Clean up scan…');
        await page.waitForSelector('.scan-cleanup-surface', {
            visible: true,
            timeout: 20_000,
        });

        // Explicitly select Auto output mode: Auto must recognize the tonal plate
        // and preserve continuous midtones through the shipped-WASM PDF export
        // path instead of collapsing the page to 1-bit bilevel.
        await clickAsUser(page, '[data-settings-tab="document"]');
        await clickAsUser(page, '[data-document-output]');
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(
                    (option) => option.checkVisibility() && option.textContent?.trim() === 'Auto per page',
                ),
            undefined,
            { description: 'Auto output option' },
        );

        await waitForFunctionInPage(
            page,
            (primaryActionSelector: string) => {
                const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                return (
                    action?.disabled === false &&
                    action.getAttribute('aria-disabled') !== 'true' &&
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed'
                );
            },
            { timeout: 120_000 },
            SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
        );

        await clickAsUser(page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
        await waitForFunctionInPage(
            page,
            (source: string) => {
                const active = (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath']);
                return (
                    typeof active?.originalPath === 'string' &&
                    active.originalPath !== source &&
                    active.originalPath.endsWith('— cleaned.pdf')
                );
            },
            { timeout: 120_000 },
            sourcePath,
        );

        const { originalPath: exportedPath } = await readWorkspaceStateValues(page, ['originalPath']);
        expect(typeof exportedPath).toBe('string');

        const exportedStats = renderExportedPageTonalStatistics(exportedPath as string, join(scratchDir, 'exported-page-1'));
        const detail = JSON.stringify({ sourceStats, exportedStats });

        // Tonal preservation contract: continuous midtones survive export rather
        // than collapsing to bimodal 1-bit bilevel, while cropped margins and
        // dark frame/caption ink stay intact.
        expect(
            exportedStats.lowGradientMidtoneFraction,
            `exported plate collapsed low-gradient midtones: ${detail}`,
        ).toBeGreaterThanOrEqual(sourceStats.lowGradientMidtoneFraction * 0.4);
        expect(exportedStats.populatedMidtoneBins, `exported plate collapsed midtone dynamic range: ${detail}`).toBeGreaterThanOrEqual(15);
        expect(exportedStats.lightFraction, `exported page lost bright paper margin: ${detail}`).toBeGreaterThan(0.05);
        expect(exportedStats.darkFraction, `exported page lost dark frame/caption ink: ${detail}`).toBeGreaterThan(0.02);
    });
});
