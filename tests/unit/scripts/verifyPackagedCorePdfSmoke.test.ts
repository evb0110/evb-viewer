import {spawnSync} from 'node:child_process';
import {chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, join, resolve} from 'node:path';
import {describe, expect, it} from 'vitest';
import {
    assertNoPackagedRendererFailures,
    assertNoRetiredNativeToolRequests,
    stripRetiredNativeToolEnv,
} from '@scripts/release/assertNoPackagedRendererFailures';

function writeFakeExecutable(dir: string, filename: string) {
    const filePath = join(dir, filename);
    writeFileSync(filePath, '#!/bin/sh\nexit 0\n', 'utf8');
    if (process.platform !== 'win32') {
        chmodSync(filePath, 0o755);
    }
}

describe('packaged core PDF smoke renderer failure policy', () => {
    it('accepts a renderer journey with no errors', () => {
        expect(() => assertNoPackagedRendererFailures([])).not.toThrow();
    });

    it('fails the packaged smoke for console and page errors', () => {
        expect(() =>
            assertNoPackagedRendererFailures([
                '[packaged-renderer:error] failed to load workspace',
                '[packaged-renderer:pageerror] Error: render crashed',
            ]),
        ).toThrow(/reported 2 error\(s\).*failed to load workspace.*render crashed/su);
    });

    it('strips retired native tool env vars and PATH directories while shadowing shared POSIX bins', () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-strip-retired-env-test-'));
        try {
            const cleanBin = join(root, 'clean-bin');
            const popplerOnlyBin = join(root, 'poppler-only-bin');
            const sharedPosixBin = join(root, 'shared-posix-bin');
            const shadowRoot = join(root, 'shadow-root');
            mkdirSync(cleanBin, {recursive: true});
            mkdirSync(popplerOnlyBin, {recursive: true});
            mkdirSync(sharedPosixBin, {recursive: true});

            writeFakeExecutable(cleanBin, 'custom-tool');
            writeFakeExecutable(popplerOnlyBin, 'pdftotext');
            writeFakeExecutable(popplerOnlyBin, 'evb-pdf-image-combine');
            writeFakeExecutable(sharedPosixBin, 'sh');
            writeFakeExecutable(sharedPosixBin, 'pdftoppm');
            writeFakeExecutable(sharedPosixBin, 'evb-scan-cleanup');

            const cleaned = stripRetiredNativeToolEnv(
                {
                    EVB_PDFTOPPM_PATH: '/opt/homebrew/bin/pdftoppm',
                    EVB_PDFTOTEXT_PATH: '/opt/homebrew/bin/pdftotext',
                    EVB_PDFINFO_PATH: '/opt/homebrew/bin/pdfinfo',
                    EVB_PDFIMAGES_PATH: '/opt/homebrew/bin/pdfimages',
                    EVB_SCAN_CLEANUP_PATH: '/tmp/evb-scan-cleanup',
                    EVB_NATIVE_TOOL_ALLOW_PACKAGED_DIAGNOSTIC_PATHS: '1',
                    PDFTOTEXT_PATH: '/usr/bin/pdftotext',
                    PATH: [cleanBin, popplerOnlyBin, sharedPosixBin].join(delimiter),
                },
                {shadowDirRoot: shadowRoot},
            );

            expect(cleaned.EVB_PDFTOPPM_PATH).toBeUndefined();
            expect(cleaned.EVB_PDFTOTEXT_PATH).toBeUndefined();
            expect(cleaned.EVB_PDFINFO_PATH).toBeUndefined();
            expect(cleaned.EVB_PDFIMAGES_PATH).toBeUndefined();
            expect(cleaned.EVB_SCAN_CLEANUP_PATH).toBeUndefined();
            expect(cleaned.EVB_NATIVE_TOOL_ALLOW_PACKAGED_DIAGNOSTIC_PATHS).toBeUndefined();
            expect(cleaned.PDFTOTEXT_PATH).toBeUndefined();

            const pathEntries = (cleaned.PATH ?? '').split(delimiter).filter(Boolean);
            expect(pathEntries).toContain(cleanBin);
            expect(pathEntries).not.toContain(popplerOnlyBin);
            expect(pathEntries).not.toContain(sharedPosixBin);
            if (process.platform !== 'win32') {
                const shadowedDir = pathEntries.find((entry) => entry.startsWith(shadowRoot));
                expect(shadowedDir).toBeDefined();
                expect(existsSync(join(shadowedDir!, 'sh'))).toBe(true);
                expect(existsSync(join(shadowedDir!, 'pdftoppm'))).toBe(false);
                expect(existsSync(join(shadowedDir!, 'evb-scan-cleanup'))).toBe(false);
            }
        } finally {
            rmSync(root, {recursive: true, force: true});
        }
    });

    it('rejects product logs referencing retired native tools while allowing shipped WASM modules', () => {
        expect(() =>
            assertNoRetiredNativeToolRequests([
                'loaded evb-scan-cleanup.wasm and evb-scan-cleanup-threads.wasm',
                'loaded evb-pdf-image-combine-host.wasm',
            ]),
        ).not.toThrow();
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftoppm ENOENT'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['exec evb-scan-cleanup --manifest foo.json'])).toThrow(/retired native tool/u);
        expect(() => assertNoRetiredNativeToolRequests(['spawn pdftotext.exe failed'])).toThrow(/retired native tool/u);
    });
});

// An absent payload exercises cleanup without starting an app or running a smoke journey.
describe.skipIf(process.platform === 'darwin')('packaged smoke fixture cleanup', () => {
    it('names a fixture directory that survived cleanup', () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-smoke-cleanup-test-'));
        try {
            const marker = join(root, 'fixture-path');
            mkdirSync(join(root, 'payload'));
            const preload = `
                import fs from 'node:fs';
                import {basename} from 'node:path';
                import {registerHooks, syncBuiltinESMExports} from 'node:module';
                // The absent payload never enters a renderer journey. Keep this
                // filesystem regression independent of that unused helper graph.
                const helpers = 'capturePackagedCorePdfFailureArtifacts assertOcrPdfSemanticOutput getActiveWorkspaceWorkingCopyPath readDocumentBytes runOcrSearchablePdf rotatePages clickVisibleToolbarButton openAnnotationsTab openPdfInApp saveViaWindowHandle waitForPdfLoaded waitForViewerInteractive createCanonicalTextBoxWithPointer installPageEvaluationShims getWorkspaceToolbarSnapshot readPdfAnnotationSummary readPdfCatalogWithPdfjs waitForFunctionInPage waitForRendererReady';
                const stub = 'data:text/javascript,' + encodeURIComponent(helpers.split(' ').map(name => 'export const ' + name + '=async()=>{};').join(''));
                registerHooks({resolve(specifier, context, next) {
                    return specifier.startsWith('@tests/e2e/electron/helpers/')
                        ? {url: stub, shortCircuit: true}
                        : next(specifier, context);
                }});
                const remove = fs.promises.rm;
                fs.promises.rm = async (directory, options) => {
                    if (basename(directory).startsWith('evb-packaged-core-fixtures-')) {
                        fs.writeFileSync(${JSON.stringify(marker)}, directory);
                        return;
                    }
                    return remove(directory, options);
                };
                syncBuiltinESMExports();
            `;
            const result = spawnSync(
                process.execPath,
                [
                    '--import',
                    'tsx',
                    '--import',
                    `data:text/javascript,${encodeURIComponent(preload)}`,
                    resolve('scripts/release/verifyPackagedCorePdfSmoke.ts'),
                    '--executable',
                    join(root, 'payload', 'missing-payload'),
                ],
                {
                    encoding: 'utf8',
                    env: {
                        ...process.env,
                        TMPDIR: root,
                        TEMP: root,
                        TMP: root,
                        EVB_PACKAGED_SMOKE_ARTIFACT_DIR: join(root, 'failure'),
                    },
                },
            );
            expect(result.status).toBe(1);
            expect(result.stderr).toContain('ENOENT');
            const fixtureDirectory = readFileSync(marker, 'utf8');
            expect(existsSync(fixtureDirectory)).toBe(true);
            expect(result.stderr).toContain(`Packaged smoke cleanup left temporary files at ${fixtureDirectory}:`);
        } finally {
            rmSync(root, {
                recursive: true,
                force: true,
            });
        }
    });
});
