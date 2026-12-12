import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { PDFDocument } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { createMultiPageTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { openPdfInApp, waitForPdfLoaded, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

const execFileAsync = promisify(execFile);
const PDF_OPEN_TIMEOUT_MS = 45_000;

describe('Electron E2E - print native fallback', () => {
    const printDirectory = join(tmpdir(), `evb-print-native-fallback-${randomUUID()}`);
    const printedPath = join(printDirectory, 'printed.pdf');
    beforeAll(() => mkdir(printDirectory));
    afterAll(() => rm(printDirectory, { recursive: true, force: true }));
    const sessions = createElectronE2ESessionFixture({
        sessionName: 'e2e-print-native-fallback',
        extraEnv: {
            EVB_PDF_PAGE_OPS_PATH: join(printDirectory, 'missing-evb-pdf-page-ops.wasm'),
            EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
            EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
        },
    });

    it('prints single Auto when the native layout tool is unavailable', async () => {
        const { page } = sessions.getSession();
        const fixturePath = await createMultiPageTextFixturePdf('print-native-fallback.pdf', 1);
        await openPdfInApp(page, fixturePath, PDF_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, PDF_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(page, PDF_OPEN_TIMEOUT_MS);
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label="Print"]')).find(
                    (button) => !button.disabled && button.checkVisibility(),
                ),
            null,
            { description: 'Open print dialog' },
        );
        const submit = await page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(page, submit!);
        await expect
            .poll(
                async () => {
                    try {
                        return (await PDFDocument.load(await readFile(printedPath))).getPageCount();
                    } catch {
                        return null;
                    }
                },
                { timeout: 30_000 },
            )
            .toBe(1);
        const { stdout } = await execFileAsync(resolveExternalPdfOracle('pdftotext'), [printedPath, '-']);
        expect(stdout).toContain('Page 1 sample text');
    });
});
