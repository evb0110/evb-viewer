import {
    createScanCleanupFacingFixture,
    facingInk,
    FACING_FIXTURE_INDEX,
    FACING_FIXTURE_PLATE,
    isScanCleanupFacingPreviewReady,
    readScanCleanupFacingPreview,
} from '@tests/helpers/createScanCleanupFacingFixture';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { encodePng as encode } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument } from 'pdf-lib';
import { describe, expect, it, onTestFinished } from 'vitest';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import {
    clickVisibleToolbarButton,
    openPdfInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { type IWorkspaceExposeProbeWindow, readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';

const FIXTURE_DPI = 150;
const FIXTURE_WIDTH_PX = 825;
const FIXTURE_HEIGHT_PX = 1_275;

const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-scan-cleanup-ink-placement-${Date.now()}` });

/**
 * A scanned page: one leaf, or a spread of two leaves with a fold shadow
 * between them. Each leaf carries a text block whose ink starts at the given
 * top, in pixels at 150 DPI; a spread's right block is `rightColumns` wide.
 */
async function createScannedBookPdf(path: string, pages: ReadonlyArray<readonly number[]>, rightColumns = 26) {
    const doc = await PDFDocument.create();
    for (const leafTops of pages) {
        const widthPx = FIXTURE_WIDTH_PX * leafTops.length;
        const pixels = new Uint8Array(widthPx * FIXTURE_HEIGHT_PX).fill(245);
        for (const [leaf, top] of leafTops.entries()) {
            for (let line = 0; line < 12; line += 1) {
                for (let column = 0; column < (leaf === 1 ? rightColumns : 26); column += 1) {
                    const left = leaf * FIXTURE_WIDTH_PX + 150 + column * 20;
                    const glyphTop = top + line * 40;
                    for (let y = glyphTop; y < glyphTop + 15; y += 1) {
                        pixels.fill(40, y * widthPx + left, y * widthPx + left + 12);
                    }
                }
            }
        }
        if (leafTops.length === 2) {
            for (let y = 0; y < FIXTURE_HEIGHT_PX; y += 1) {
                for (let x = FIXTURE_WIDTH_PX - 12; x < FIXTURE_WIDTH_PX + 12; x += 1) {
                    pixels[y * widthPx + x] = 150 + Math.abs(x - FIXTURE_WIDTH_PX) * 4;
                }
            }
        }
        const image = await doc.embedPng(
            encode({
                width: widthPx,
                height: FIXTURE_HEIGHT_PX,
                channels: 1,
                data: pixels,
            }),
        );
        const width = (widthPx / FIXTURE_DPI) * 72;
        const height = (FIXTURE_HEIGHT_PX / FIXTURE_DPI) * 72;
        doc.addPage([width, height]).drawImage(image, {
            x: 0,
            y: 0,
            width,
            height,
        });
    }
    writeFileSync(path, await doc.save());
}

/** Opens a generated book in Scan cleanup and, unless told not to, waits until it can run. */
async function openInScanCleanup(pages: ReadonlyArray<readonly number[]> | 'facing', rightColumns?: number, waitForDetection = true) {
    const session = sessionFixture.getSession();
    await session.command('windowResize', [1280, 900]);
    const sourceDirectory = mkdtempSync(join(tmpdir(), 'evb-e2e-cleanup-ink-placement-'));
    onTestFinished(() => rm(sourceDirectory, { recursive: true, force: true }));
    const sourcePath = join(sourceDirectory, 'scanned-book.pdf');
    if (pages === 'facing') {
        writeFileSync(sourcePath, await createScanCleanupFacingFixture());
    } else {
        await createScannedBookPdf(sourcePath, pages, rightColumns);
    }
    await openPdfInApp(session.page, sourcePath, 90_000);
    await waitForPdfLoaded(session.page, 90_000);
    await waitForViewerInteractive(session.page, 90_000);

    for (const toast of await session.page.$$('button[aria-label="Dismiss"]')) {
        if (await toast.isVisible()) {
            await clickAsUser(session.page, toast);
        }
    }
    await clickVisibleToolbarButton(session.page, 'Clean up scan…');
    await session.page.waitForSelector('.scan-cleanup-surface', {
        visible: true,
        timeout: 20_000,
    });
    if (waitForDetection) {
        await waitForFunctionInPage(
            session.page,
            () => {
                const action = document.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action');
                if (!action || action.disabled || action.getAttribute('aria-disabled') === 'true') {
                    return false;
                }
                const rect = action.getBoundingClientRect();
                const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                return (
                    (hit === action || action.contains(hit)) &&
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed' &&
                    !/Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(document.body.innerText)
                );
            },
            { timeout: 120_000 },
        );
    }
    return {
        session,
        sourceDirectory,
        sourcePath,
    };
}

async function runCleanup({ session, sourcePath }: Awaited<ReturnType<typeof openInScanCleanup>>) {
    await clickAsUser(session.page, '.scan-cleanup-toolbar-primary-action');
    await waitForFunctionInPage(
        session.page,
        (source: string) => {
            const active = (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath']);
            return (
                typeof active?.originalPath === 'string' && active.originalPath !== source && active.originalPath.endsWith('— cleaned.pdf')
            );
        },
        { timeout: 180_000 },
        sourcePath,
    );
    const { originalPath: outputPath } = await readWorkspaceStateValues(session.page, ['originalPath']);
    expect(typeof outputPath).toBe('string');
    return outputPath as string;
}

async function selectFacingPage(session: ReturnType<typeof sessionFixture.getSession>, sourcePage: number) {
    await clickAsUser(
        session.page,
        `.scan-thumbnail-list [data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="${sourcePage}"])`,
    );
    await waitForFunctionInPage(session.page, isScanCleanupFacingPreviewReady, { timeout: 60_000 }, sourcePage);
}

function renderSavedInk(pdf: string, pageNumber: number, prefix: string, dpi: number) {
    execFileSync(resolveExternalPdfOracle('pdftoppm'), [
        '-f',
        String(pageNumber),
        '-l',
        String(pageNumber),
        '-singlefile',
        '-gray',
        '-png',
        '-r',
        String(dpi),
        pdf,
        prefix,
    ]);
    return facingInk(readFileSync(`${prefix}.png`), dpi);
}

describe('scan cleanup ink placement', () => {
    it('places the facing index in the preview and saved raster while removing the rail and preserving the plate border', async () => {
        const opened = await openInScanCleanup('facing', undefined, false);
        const { page } = opened.session;
        await clickAsUser(page, '[data-document-output]');
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(
                    (option) => option.textContent?.trim() === 'Black and white',
                ),
            undefined,
            { description: 'Black and white' },
        );
        await waitForFunctionInPage(
            page,
            () => document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed',
            { timeout: 90_000 },
        );
        await selectFacingPage(opened.session, FACING_FIXTURE_INDEX);
        const previews = (await page.evaluate(readScanCleanupFacingPreview)).map(({ half, png, dpi }) => ({
            half,
            dpi,
            ink: facingInk(Buffer.from(png, 'base64'), dpi),
        }));
        expect(previews.map(({ half }) => half)).toEqual(['left', 'right']);
        for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
            expect(previews[0]!.ink[landmark]).not.toBeNull();
            expect(previews[1]!.ink[landmark]).not.toBeNull();
            expect(Math.abs(previews[0]!.ink[landmark]! - previews[1]!.ink[landmark]!)).toBeLessThan((2 * 72) / 25.4);
        }
        const output = await runCleanup(opened);
        for (const [index, preview] of previews.entries()) {
            const saved = renderSavedInk(
                output,
                FACING_FIXTURE_INDEX * 2 - 1 + index,
                join(opened.sourceDirectory, preview.half!),
                preview.dpi,
            );
            expect(saved.tallestColumnShare).toBeLessThan(0.42);
            for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
                expect(saved[landmark]).not.toBeNull();
                expect(Math.abs(saved[landmark]! - preview.ink[landmark]!)).toBeLessThanOrEqual(72 / preview.dpi + 0.01);
            }
        }
        const plate = renderSavedInk(output, FACING_FIXTURE_PLATE * 2, join(opened.sourceDirectory, 'plate'), FIXTURE_DPI);
        expect(plate.tallestColumnShare).toBeGreaterThan(0.5);
        expect(plate.bodyX).not.toBeNull();
    });

    it('keeps the Original images plate and clips source text outside its placed crop', async () => {
        const opened = await openInScanCleanup('facing', undefined, false);
        const { page } = opened.session;
        await clickAsUser(page, '[data-document-output]');
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(
                    (option) => option.textContent?.trim() === 'Original images',
                ),
            undefined,
            { description: 'Original images' },
        );
        await waitForFunctionInPage(
            page,
            () => document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed',
            { timeout: 90_000 },
        );
        const output = await runCleanup(opened);
        const ordinal = String(FACING_FIXTURE_PLATE * 2);
        const text = execFileSync(resolveExternalPdfOracle('pdftotext'), ['-bbox', '-f', ordinal, '-l', ordinal, output, '-'], {
            encoding: 'utf8',
        });
        const caption = /<word xMin="([\d.]+)" yMin="([\d.]+)"[^>]+>Vat\.<\/word>/u.exec(text);
        expect(caption).not.toBeNull();
        // Caption follows the plate within the matched page's physical margins.
        const pageSize = (await PDFDocument.load(readFileSync(output))).getPage(Number(ordinal) - 1).getSize();
        expect(Number(caption?.[1])).toBeGreaterThanOrEqual((5 * 72) / 25.4 - 1);
        expect(Number(caption?.[2])).toBeLessThan(pageSize.height - (5 * 72) / 25.4);
        expect(text).not.toContain('Outside');
        expect(
            renderSavedInk(output, Number(ordinal), join(opened.sourceDirectory, 'original-plate'), FIXTURE_DPI).tallestColumnShare,
        ).toBeGreaterThan(0.5);
    });
});
