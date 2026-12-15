import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { readPdfAnnotationIndex } from '@tests/e2e/electron/helpers/readPdfAnnotationIndex';
import { readToolbarPageIndicator } from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import { waitForActiveDocumentSource, waitForDjvuLoaded, waitForPdfLoaded } from '@tests/e2e/electron/helpers/viewerCore';

// Page 1 is encoded at 72 DPI and page 2 at 300 DPI.
const mixedDpiPath = resolve('tests/fixtures/djvu/sources/mixed-dpi.djvu');

// Export scratch is directly inside the app namespace. Do not descend into
// unrelated scratch: annotation parsing can remove it during a recursive scan.
function listExportScratch(tempRoot: string) {
    return readdirSync(tempRoot, { withFileTypes: true })
        .filter((entry) => entry.isDirectory() && entry.name.startsWith('evb-viewer-'))
        .flatMap((namespace) =>
            readdirSync(join(tempRoot, namespace.name))
                .filter((entry) => entry.startsWith('djvu-export-'))
                .map((entry) => join(namespace.name, entry)),
        );
}

// The conversion dialog's source resolution, found by its rendered label.
function readSourceResolution(page: Page) {
    return page.evaluate(
        () =>
            Array.from(document.querySelectorAll('[role="dialog"] .convert-info-row'))
                .find((row) => row.querySelector('.convert-info-label')?.textContent?.trim() === 'Source resolution')
                ?.querySelector('.convert-info-value')
                ?.textContent?.trim() ?? null,
    );
}

async function confirmConversion(page: Page) {
    await clickFoundAsUser(
        page,
        () =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                (button) => button.textContent?.trim() === 'Convert' && !button.disabled,
            ),
        null,
        {
            description: 'Convert DjVu to PDF',
            timeoutMs: 60_000,
        },
    );
}

describe('DjVu conversion scratch', () => {
    // Each test's app gets its own temp root, so one test's leftovers cannot
    // satisfy or fail the next. The fixture boots the first test's session.
    const suiteRoot = join(tmpdir(), `evb-e2e-djvu-scratch-${Date.now()}`);
    const cancelRoot = join(suiteRoot, 'cancel');
    const longPathRoot = join(suiteRoot, 'long-path');
    const scratchEnv = (tempRoot: string) => ({
        TMPDIR: tempRoot,
        TMP: tempRoot,
        TEMP: tempRoot,
        EVB_APP_STATE_DIR: tempRoot,
        EVB_E2E_SAVE_DIALOG_PATH: join(tempRoot, 'converted.pdf'),
        EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
    });
    beforeAll(() => {
        mkdirSync(cancelRoot, { recursive: true });
        mkdirSync(longPathRoot, { recursive: true });
    });
    const sessions = createElectronE2ESessionFixture({
        sessionName: () => `e2e-djvu-convert-scratch-${Date.now()}`,
        restartBeforeEach: false,
        extraEnv: scratchEnv(cancelRoot),
    });

    // The session's processes write to the temp root until they stop.
    afterAll(async () => {
        await sessions.stop();
        rmSync(suiteRoot, {
            recursive: true,
            force: true,
        });
    });

    // Issue 987: DjVuLibre on Windows cannot read a source path of 260 or more characters.
    it('opens, converts and saves a DjVu whose path is longer than 260 characters', async () => {
        const longSourcePath = join(
            longPathRoot,
            ...Array.from({ length: 4 }, (_, index) => `long-djvu-source-folder-${index}-${'x'.repeat(40)}`),
            `mixed-dpi-${'y'.repeat(20)}.djvu`,
        );
        expect(longSourcePath.length).toBeGreaterThan(260);
        mkdirSync(join(longSourcePath, '..'), { recursive: true });
        copyFileSync(mixedDpiPath, longSourcePath);
        const sourceHash = () => createHash('sha256').update(readFileSync(longSourcePath)).digest('hex');
        const hashBefore = sourceHash();
        const savePath = join(longPathRoot, 'converted.pdf');
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-convert-long-path-${Date.now()}`,
            extraEnv: {
                ...scratchEnv(longPathRoot),
                EVB_E2E_OPEN_DIALOG_PATH: longSourcePath,
            },
        });
        await session.page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 60_000 });
        await session.page.waitForSelector('.start-open-panel .open-panel-cta', { visible: true });
        await clickAsUser(session.page, '.start-open-panel .open-panel-cta');
        await waitForActiveDocumentSource(session.page, longSourcePath, 120_000);
        await waitForDjvuLoaded(session.page, 120_000);
        expect((await readToolbarPageIndicator(session.page)).totalPagesText).toContain('2');

        await clickAsUser(session.page, '[data-focus-restore="djvu-convert"]');
        await expect.poll(() => readSourceResolution(session.page), { timeout: 60_000 }).toBe('72 DPI');
        // An empty leading slot still consumes its width and the button's flex gap.
        const insets = await session.page.evaluate(() => {
            const label = Array.from(document.querySelectorAll('[role="dialog"] button [data-slot="label"]')).find(
                (element) => element.textContent?.trim() === 'Convert',
            );
            const button = label?.closest('button')?.getBoundingClientRect();
            if (!label || !button?.width) {
                throw new Error('Convert action is not visible');
            }
            const bounds = label.getBoundingClientRect();
            return { left: bounds.left - button.left, right: button.right - bounds.right };
        });
        expect(insets.left).toBeCloseTo(insets.right, 0);
        await confirmConversion(session.page);

        // The tab adopts the saved PDF once the conversion finishes.
        await waitForActiveDocumentSource(session.page, savePath, 180_000);
        await waitForPdfLoaded(session.page, 120_000);
        expect((await readToolbarPageIndicator(session.page)).totalPagesText).toContain('2');
        expect((await readPdfAnnotationIndex(savePath)).pageCount).toBe(2);
        expect(listExportScratch(longPathRoot)).toEqual([]);
        expect(sourceHash()).toBe(hashBefore);
    });
});
