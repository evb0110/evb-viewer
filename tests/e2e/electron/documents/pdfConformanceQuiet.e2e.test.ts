import { describe, expect, it, onTestFinished } from 'vitest';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { electronFileLogDir } from '@scripts/electron-run/electronRunSessionPaths';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { observeRendererErrors } from '@tests/e2e/electron/helpers/rendererErrorObservation';
import { openPdfInApp } from '@tests/e2e/electron/helpers/viewerCore';

const CONFORMANCE_WORKER_START_TIMEOUT_MS = 90_000;

function readAppLog(sessionName: string) {
    return readFileSync(resolve(electronFileLogDir(sessionName), 'app.ndjson'), 'utf8');
}

function readConformanceEvents(log: string) {
    return log
        .split(/\r?\n/u)
        .filter(Boolean)
        .map(
            (line) =>
                JSON.parse(line) as {
                    level?: string;
                    scope?: string;
                    msg?: string;
                },
        )
        .filter((entry) => entry.scope === 'documents-pdfConformance' || entry.scope === 'worker-task');
}

function hasConformanceMessage(log: string, message: string) {
    return readConformanceEvents(log).some((entry) => entry.scope === 'documents-pdfConformance' && entry.msg === message);
}

// Readers ignore bytes after the last %%EOF, so such a file opens normally.
// The Windows report that led here had them, and its conformance read failed.
function createPdfWithBytesAfterEof() {
    const evidenceDirectory = mkdtempSync(resolve(tmpdir(), 'evb-e2e-conformance-trailing-bytes-'));
    onTestFinished(() =>
        rmSync(evidenceDirectory, {
            recursive: true,
            force: true,
        }),
    );
    const filePath = resolve(evidenceDirectory, 'bytes-after-eof.pdf');
    writeFileSync(
        filePath,
        Buffer.concat([
            readFileSync(resolve('tests/fixtures/electron/generated-text.pdf')),
            Buffer.from('\0\0<html>download trailer</html>\n', 'latin1'),
        ]),
    );
    return filePath;
}

describe('Electron E2E - PDF Conformance', () => {
    const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-pdf-conformance-${Date.now()}` });

    it('reads conformance without an error report when a PDF has bytes after its EOF marker', async () => {
        const session = sessionFixture.getSession();
        const pdf = createPdfWithBytesAfterEof();
        const initialLog = readAppLog(session.name);
        const observer = await observeRendererErrors(session.page);
        try {
            await openPdfInApp(session.page, pdf);
            const readAnalysisLog = () => readAppLog(session.name).slice(initialLog.length);
            await expect
                .poll(
                    () =>
                        hasConformanceMessage(readAnalysisLog(), 'PDF conformance analysis completed') ||
                        readConformanceEvents(readAnalysisLog()).some(
                            (entry) => entry.scope === 'documents-pdfConformance' && entry.level === 'warn',
                        ),
                    { timeout: CONFORMANCE_WORKER_START_TIMEOUT_MS },
                )
                .toBe(true);
            const visibleErrors = (await observer.collect()).visibleErrorSurfaces;
            const conformanceErrors = readConformanceEvents(readAnalysisLog()).filter((entry) => entry.level === 'error');
            expect({
                visibleErrors,
                conformanceErrors,
            }).toEqual({
                visibleErrors: [],
                conformanceErrors: [],
            });
            expect(hasConformanceMessage(readAnalysisLog(), 'PDF conformance analysis completed')).toBe(true);
        } finally {
            observer.dispose();
        }
    });
});
