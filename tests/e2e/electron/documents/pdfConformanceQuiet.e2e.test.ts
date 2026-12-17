import { describe, expect, it, onTestFinished } from 'vitest';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import type { TDocumentRef } from '@contracts/documentRef';
import { electronFileLogDir } from '@scripts/electron-run/electronRunSessionPaths';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { getActiveWorkspaceWorkingCopyPath } from '@tests/e2e/electron/helpers/electronApiHelpers';
import { observeRendererErrors } from '@tests/e2e/electron/helpers/rendererErrorObservation';
import { openPdfInApp, waitForPdfLoaded } from '@tests/e2e/electron/helpers/viewerCore';

const CONFORMANCE_OPEN_TIMEOUT_MS = 90_000;

function readAppLog(sessionName: string) {
    return readFileSync(resolve(electronFileLogDir(sessionName), 'app.ndjson'), 'utf8');
}

function readConformanceErrorEvents(log: string) {
    return log
        .split(/\r?\n/u)
        .filter(Boolean)
        .map(
            (line) =>
                JSON.parse(line) as {
                    level?: string;
                    scope?: string;
                    msg?: string;
                    data?: { channel?: string };
                },
        )
        .filter(
            (entry) =>
                (entry.level === 'error' || entry.level === 'warn') &&
                (entry.scope === 'documents-pdfConformance' ||
                    entry.scope === 'worker-task' ||
                    (entry.msg === 'IPC handler rejected' && entry.data?.channel === 'pdf:analyzeConformance')),
        );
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
            await openPdfInApp(session.page, pdf, CONFORMANCE_OPEN_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, CONFORMANCE_OPEN_TIMEOUT_MS);
            const workingCopyPath = await getActiveWorkspaceWorkingCopyPath(session.page);
            const profile = await session.page.evaluate(async (path: TDocumentRef) => {
                const analyze = (window as IE2EWindow).electronAPI?.documentPdf?.analyzePdfConformance;
                if (!analyze) {
                    throw new Error('electronAPI.documentPdf.analyzePdfConformance is unavailable');
                }
                return analyze(path);
            }, workingCopyPath);
            expect(profile).toMatchObject({
                isSigned: false,
                isEncrypted: false,
                hasXfa: false,
                canIncrementalSave: true,
                saveRestrictions: [],
            });
            const readAnalysisLog = () => readAppLog(session.name).slice(initialLog.length);
            const visibleErrors = (await observer.collect()).visibleErrorSurfaces;
            const conformanceErrors = readConformanceErrorEvents(readAnalysisLog());
            expect({
                visibleErrors,
                conformanceErrors,
            }).toEqual({
                visibleErrors: [],
                conformanceErrors: [],
            });
        } finally {
            observer.dispose();
        }
    });
});
