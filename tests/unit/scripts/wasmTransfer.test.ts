import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {BUNDLED_OCR_LANGUAGE_CODES, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256} from '@contracts/ocrLanguages';
import {TESSDATA_RUNTIME_DATA_ENTRY} from '@scripts/runtimeBinaryManifest';
import {pathToFileURL} from 'node:url';
import type {IExpectedTransfer} from '../../../scripts/wasm-transfer.mjs';
import {assertTransferredWasm, RELEASE_SHARED_ARCHIVE, restoreWasmTransfer, TRANSFER_REPOSITORY} from '../../../scripts/wasm-transfer.mjs';

const {assertStoreReleaseAsset} = await import(pathToFileURL(path.resolve('scripts/release/restore-store-inputs.mjs')).href);
const {buildExpectedRestoreTransfer} = (await import(pathToFileURL(path.resolve('scripts/run-wasm-transfer.mjs')).href)) as {
    buildExpectedRestoreTransfer: (options: {
        kind: 'browser' | 'release';
        commit: string;
        tree: string;
        tag: string | null;
        env?: Record<string, string | undefined>;
    }) => IExpectedTransfer;
};
const {BROWSER_WASM_PUBLIC_PATHS, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS} = (await import(
    pathToFileURL(path.resolve('scripts/wasm-artifacts.mjs')).href
)) as {
    BROWSER_WASM_PUBLIC_PATHS: string[];
    REQUIRED_WEB_WASM_ASSETS: unknown[];
    WASM_ARTIFACTS: {id: string; desktopRelativePath?: string; publicRelativePath: string}[];
};

const buildIdsPath = '.tmp/wasm-build-ids.json';
const simdOraclePath = '.tmp/wasm-tests/scan-primitives-simd-oracle.wasm';
const evbMlSimdOraclePath = '.tmp/wasm-tests/evb-ml-simd-oracle.wasm';
const simdOracleFixtureBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
const commit = 'a'.repeat(40);
const tree = 'b'.repeat(40);
const tag = 'v1.2.3';
const producer = {repository: TRANSFER_REPOSITORY, workflow: 'ci.yml', runId: '123', attempt: '2'};
const expected: IExpectedTransfer = {kind: 'browser', commits: [commit], tree, tag: null, runId: '123', attempt: '2'};
const sharedWasmPaths = [...BROWSER_WASM_PUBLIC_PATHS, buildIdsPath];
const browserPaths = [...sharedWasmPaths, simdOraclePath, evbMlSimdOraclePath];
const modelPaths = BUNDLED_OCR_LANGUAGE_CODES.map((code) => `resources/tesseract/tessdata/${code}.traineddata`);
const releaseContents: Record<string, string | Uint8Array> = {
    'dist-electron/main.js': 'main',
    'dist-electron/preload.cjs': 'preload',
    'dist-electron/package.json': '{}',
    'dist-electron/pdf-raster/rangePdf.worker.js': 'range-pdf-worker',
    'nuxt-output/public/electron/index.html': '<html></html>',
    'nuxt-output/public/wasm/evb-pdf-page-ops.wasm': readFileSync('public/wasm/evb-pdf-page-ops.wasm'),
    'nuxt-output/public/wasm/evb-pdf-tile.wasm': readFileSync('public/wasm/evb-pdf-tile.wasm'),
};
const scratch = mkdtempSync(path.join(tmpdir(), 'evb-wasm-transfer-test-'));
const source = path.join(scratch, 'source');

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function write(root: string, relative: string, data: string | Uint8Array) {
    const target = path.join(root, relative);
    mkdirSync(path.dirname(target), {recursive: true});
    writeFileSync(target, data);
}

function manifest(kind: 'browser' | 'release', relativePaths: string[]) {
    return {
        schemaVersion: 1,
        kind,
        commit,
        tree,
        tag: kind === 'release' ? tag : null,
        version: kind === 'release' ? tag.slice(1) : null,
        producer: {...producer, workflow: kind === 'release' ? 'release.yml' : 'ci.yml'},
        toolchain: {rustc: 'rustc test', cargo: 'cargo test'},
        recipe: WASM_ARTIFACTS,
        abi: REQUIRED_WEB_WASM_ASSETS,
        buildIds: JSON.parse(readFileSync(path.join(source, buildIdsPath), 'utf8')),
        sourceArchive:
            kind === 'release'
                ? {
                      bytes: TESSDATA_RUNTIME_DATA_ENTRY.archiveBytes,
                      sha256: TESSDATA_RUNTIME_DATA_ENTRY.archiveSha256,
                  }
                : null,
        files: relativePaths.map((relative) => {
            const bytes = readFileSync(path.join(source, relative));
            return {path: relative, bytes: bytes.length, sha256: sha256(bytes)};
        }),
    };
}

function archive(name: string, transfer: ReturnType<typeof manifest>) {
    const output = path.join(scratch, `${name}.tar`);
    write(source, 'transfer-manifest.json', JSON.stringify(transfer));
    execFileSync('tar', ['-cf', path.relative(source, output), 'transfer-manifest.json', ...transfer.files.map((file) => file.path)], {
        cwd: source,
    });
    return output;
}

function attest(file: string, digest = sha256(readFileSync(file)), invocation = {runId: '123', attempt: '2'}) {
    return [
        {
            verificationResult: {
                signature: {
                    certificate: {
                        sourceRepositoryDigest: commit,
                        sourceRepositoryRef: `refs/tags/${tag}`,
                        runInvocationURI: `https://github.com/${TRANSFER_REPOSITORY}/actions/runs/${invocation.runId}/attempts/${invocation.attempt}`,
                    },
                },
                statement: {subject: [{digest: {sha256: digest}}]},
            },
        },
    ];
}

function destination(name: string) {
    const root = path.join(scratch, name);
    mkdirSync(root, {recursive: true});
    return root;
}

beforeAll(() => {
    for (const relative of BROWSER_WASM_PUBLIC_PATHS) {
        write(source, relative, readFileSync(relative));
    }
    write(source, buildIdsPath, readFileSync(buildIdsPath));
    write(source, simdOraclePath, simdOracleFixtureBytes);
    write(source, evbMlSimdOraclePath, simdOracleFixtureBytes);
    for (const relative of modelPaths) {
        mkdirSync(path.dirname(path.join(source, relative)), {recursive: true});
        copyFileSync(relative, path.join(source, relative));
    }
    for (const [relative, data] of Object.entries(releaseContents)) {
        write(source, relative, data);
    }
});

afterAll(() => rmSync(scratch, {recursive: true, force: true}));

describe('WASM transfer verification', () => {
    it('restores a verified cohort and requires those same bytes when building', async () => {
        const file = archive('valid', manifest('browser', browserPaths));
        const root = destination('verified');
        await restoreWasmTransfer({
            archive: file,
            destination: root,
            expected,
            desktop: true,
            verify: (subject: string, workflow: string) => {
                expect(workflow).toBe('ci.yml');
                return attest(subject);
            },
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();
        expect(existsSync(path.join(root, simdOraclePath))).toBe(true);
        expect(sha256(readFileSync(path.join(root, simdOraclePath)))).toBe(sha256(simdOracleFixtureBytes));
        expect(existsSync(path.join(root, evbMlSimdOraclePath))).toBe(true);
        expect(sha256(readFileSync(path.join(root, evbMlSimdOraclePath)))).toBe(sha256(simdOracleFixtureBytes));
        for (const rustPdfWasm of ['public/wasm/evb-pdf-tile.wasm', 'public/wasm/evb-pdf-page-ops.wasm']) {
            expect(sha256(readFileSync(path.join(root, rustPdfWasm)))).toBe(sha256(readFileSync(rustPdfWasm)));
        }
        const host = WASM_ARTIFACTS.find((artifact) => artifact.desktopRelativePath)!;
        expect(sha256(readFileSync(path.join(root, host.desktopRelativePath!)))).toBe(sha256(readFileSync(host.publicRelativePath)));
        write(root, host.publicRelativePath, 'stale');
        expect(() => assertTransferredWasm(root)).toThrow(/stale transferred WASM/u);
    });

    it('stops before staging when the checked archive digest is different', async () => {
        const file = archive('tampered', manifest('browser', browserPaths));
        const root = destination('tampered-out');
        await expect(
            restoreWasmTransfer({archive: file, destination: root, expected, verify: () => attest(file, '0'.repeat(64))}),
        ).rejects.toThrow(/provenance.*digest/u);
        expect(existsSync(path.join(root, 'public'))).toBe(false);
    });

    it('stages pinned models and required Rust PDF release assets, and rejects PDF.js payloads or digest mismatches', async () => {
        const releasePaths = [...sharedWasmPaths, ...Object.keys(releaseContents), ...modelPaths];
        const transfer = manifest('release', releasePaths);
        const file = archive('release', transfer);
        const root = destination('release-out');
        const release: IExpectedTransfer = {kind: 'release', commits: [commit], tree, tag};
        const options = {archive: file, destination: root, verify: (subject: string) => attest(subject)};
        await expect(restoreWasmTransfer({...options, expected: {...release, tag: 'v1.2.4'}})).rejects.toThrow(/release tag/u);
        await expect(restoreWasmTransfer({...options, expected: {...release, commits: ['0'.repeat(40)]}})).rejects.toThrow(/checkout/u);
        await restoreWasmTransfer({...options, expected: release});
        for (const [index, code] of BUNDLED_OCR_LANGUAGE_CODES.entries()) {
            const bytes = readFileSync(path.join(root, modelPaths[index]!));
            expect(bytes.length).toBe(OCR_LANGUAGE_MODEL_BYTES[code]);
            expect(sha256(bytes)).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
        }
        expect(readFileSync(path.join(root, 'dist-electron/pdf-raster/rangePdf.worker.js'), 'utf8')).toBe('range-pdf-worker');
        expect(sha256(readFileSync(path.join(root, 'nuxt-output/public/wasm/evb-pdf-tile.wasm')))).toBe(
            sha256(readFileSync('public/wasm/evb-pdf-tile.wasm')),
        );
        expect(sha256(readFileSync(path.join(root, 'nuxt-output/public/wasm/evb-pdf-page-ops.wasm')))).toBe(
            sha256(readFileSync('public/wasm/evb-pdf-page-ops.wasm')),
        );
        expect(existsSync(path.join(root, simdOraclePath))).toBe(false);
        expect(existsSync(path.join(root, evbMlSimdOraclePath))).toBe(false);
        expect(existsSync(path.join(root, 'resources/tesseract/tessdata/deu.traineddata'))).toBe(false);

        for (const missingPath of [
            'dist-electron/pdf-raster/rangePdf.worker.js',
            'nuxt-output/public/wasm/evb-pdf-tile.wasm',
            'nuxt-output/public/wasm/evb-pdf-page-ops.wasm',
        ]) {
            const incompleteArchive = archive(
                `release-missing-${path.basename(missingPath)}`,
                manifest(
                    'release',
                    releasePaths.filter((entry) => entry !== missingPath),
                ),
            );
            await expect(
                restoreWasmTransfer({
                    archive: incompleteArchive,
                    destination: destination(`release-missing-${path.basename(missingPath)}-out`),
                    expected: release,
                    verify: (subject: string) => attest(subject),
                }),
            ).rejects.toThrow(`Transfer is missing required members: ${missingPath}`);
        }

        const staleTilePath = 'nuxt-output/public/wasm/evb-pdf-tile.wasm';
        const originalTileBytes = readFileSync(path.join(source, staleTilePath));
        write(source, staleTilePath, 'stale-tile');
        const mismatchedTileArchive = archive('release-mismatched-tile', manifest('release', releasePaths));
        write(source, staleTilePath, originalTileBytes);
        await expect(
            restoreWasmTransfer({
                archive: mismatchedTileArchive,
                destination: destination('release-mismatched-tile-out'),
                expected: release,
                verify: (subject: string) => attest(subject),
            }),
        ).rejects.toThrow(`Release renderer WASM differs from transferred public WASM: ${staleTilePath}`);

        for (const forbiddenPdfjsPath of [
            'nuxt-output/public/pdf/assets.json',
            'nuxt-output/public/pdf/pdf.worker.min.mjs',
            'nuxt-output/public/pdfjs/web/viewer.mjs',
        ]) {
            write(source, forbiddenPdfjsPath, 'legacy pdfjs');
            const pdfjsArchive = archive(
                `release-pdfjs-${path.basename(forbiddenPdfjsPath)}`,
                manifest('release', [...releasePaths, forbiddenPdfjsPath]),
            );
            await expect(
                restoreWasmTransfer({
                    archive: pdfjsArchive,
                    destination: destination(`release-pdfjs-${path.basename(forbiddenPdfjsPath)}-out`),
                    expected: release,
                    verify: (subject: string) => attest(subject),
                }),
            ).rejects.toThrow(`Invalid or duplicate transfer member: ${forbiddenPdfjsPath}`);
        }

        const pollutedRelease = archive(
            'release-polluted',
            manifest('release', [...browserPaths, ...Object.keys(releaseContents), ...modelPaths]),
        );
        const pollutedRoot = destination('release-polluted-out');
        await expect(
            restoreWasmTransfer({
                archive: pollutedRelease,
                destination: pollutedRoot,
                expected: release,
                verify: (subject: string) => attest(subject),
            }),
        ).rejects.toThrow(/Invalid or duplicate transfer member/u);
    });

    it('restores a cross-run same-tree browser transfer and rejects tree or producer run mismatches', async () => {
        const headCommit = 'd'.repeat(40);
        const file = archive('cross-run-same-tree', manifest('browser', browserPaths));
        const crossRunExpected = buildExpectedRestoreTransfer({
            kind: 'browser',
            commit: headCommit,
            tree,
            tag: null,
            env: {
                GITHUB_RUN_ID: '999',
                GITHUB_RUN_ATTEMPT: '1',
                EVB_WASM_PRODUCER_RUN_ID: '123',
                EVB_WASM_PRODUCER_ATTEMPT: '2',
                EVB_WASM_PRODUCER_COMMIT: commit,
            },
        });
        expect(crossRunExpected).toEqual({
            kind: 'browser',
            commits: [headCommit, commit],
            tree,
            tag: null,
            runId: '123',
            attempt: '2',
        });

        const root = destination('cross-run-ok');
        await restoreWasmTransfer({
            archive: file,
            destination: root,
            expected: crossRunExpected,
            desktop: true,
            verify: (subject: string) => attest(subject),
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();

        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('cross-run-bad-tree'),
                expected: {...crossRunExpected, tree: 'e'.repeat(40)},
                desktop: true,
                verify: (subject: string) => attest(subject),
            }),
        ).rejects.toThrow(/expected checkout/u);

        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('cross-run-bad-run'),
                expected: {...crossRunExpected, runId: '456'},
                desktop: true,
                verify: (subject: string) => attest(subject),
            }),
        ).rejects.toThrow(/producer run/u);

        expect(
            buildExpectedRestoreTransfer({
                kind: 'browser',
                commit: headCommit,
                tree,
                tag: null,
                env: {
                    GITHUB_RUN_ID: '999',
                    GITHUB_RUN_ATTEMPT: '3',
                    EVB_WASM_PRODUCER_RUN_ID: '123',
                    EVB_WASM_PRODUCER_ATTEMPT: '',
                },
            }),
        ).toEqual({
            kind: 'browser',
            commits: [headCommit],
            tree,
            tag: null,
            runId: '123',
            attempt: '',
        });

        expect(() =>
            buildExpectedRestoreTransfer({
                kind: 'browser',
                commit: headCommit,
                tree,
                tag: null,
                env: {EVB_WASM_PRODUCER_COMMIT: 'not-a-sha'},
            }),
        ).toThrow(/Invalid EVB_WASM_PRODUCER_COMMIT/u);
    });

    it('pins a same-run transfer to its producer digest without provenance lookup', async () => {
        const file = archive('digest-pinned', manifest('browser', browserPaths));
        const digest = sha256(readFileSync(file));
        const sameRun = {GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '3', EVB_WASM_PRODUCER_ATTEMPT: '2'};
        const pinned = buildExpectedRestoreTransfer({
            kind: 'browser',
            commit,
            tree,
            tag: null,
            env: {...sameRun, EVB_WASM_PRODUCER_RUN_ID: '123', EVB_WASM_ARCHIVE_SHA256: ` ${digest.toUpperCase()} `},
        });
        expect(pinned).toEqual({...expected, archiveSha256: digest});
        const verify = () => {
            throw new Error('digest mode must not verify provenance');
        };

        const root = destination('digest-pinned-out');
        await restoreWasmTransfer({archive: file, destination: root, expected: pinned, desktop: true, verify});
        expect(() => assertTransferredWasm(root)).not.toThrow();

        for (const archiveSha256 of ['0'.repeat(64), digest.slice(1), `${digest.slice(0, 63)}g`]) {
            const rejected = destination(`digest-rejected-${archiveSha256.slice(-4)}`);
            await expect(
                restoreWasmTransfer({archive: file, destination: rejected, expected: {...pinned, archiveSha256}, verify}),
            ).rejects.toThrow(/digest differs from its producer job output/u);
            expect(existsSync(path.join(rejected, 'public'))).toBe(false);
        }

        const tampered = archive('digest-pinned-bad-manifest', {...manifest('browser', browserPaths), tree: 'e'.repeat(40)});
        await expect(
            restoreWasmTransfer({
                archive: tampered,
                destination: destination('digest-pinned-bad-manifest-out'),
                expected: {...pinned, archiveSha256: sha256(readFileSync(tampered))},
                verify,
            }),
        ).rejects.toThrow(/expected checkout/u);

        expect(
            buildExpectedRestoreTransfer({kind: 'browser', commit, tree, tag: null, env: {...sameRun, EVB_WASM_ARCHIVE_SHA256: ''}}),
        ).not.toHaveProperty('archiveSha256');
        for (const env of [
            {...sameRun, EVB_WASM_PRODUCER_RUN_ID: '456'},
            {...sameRun, EVB_WASM_PRODUCER_COMMIT: 'd'.repeat(40)},
            {GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '3'},
            {...sameRun, EVB_WASM_PRODUCER_ATTEMPT: ''},
            {EVB_WASM_PRODUCER_ATTEMPT: '2'},
            {GITHUB_RUN_ID: '0', EVB_WASM_PRODUCER_ATTEMPT: '2'},
            {GITHUB_RUN_ID: 'abc', EVB_WASM_PRODUCER_ATTEMPT: '2'},
        ]) {
            expect(() =>
                buildExpectedRestoreTransfer({kind: 'browser', commit, tree, tag: null, env: {...env, EVB_WASM_ARCHIVE_SHA256: digest}}),
            ).toThrow(/same-run transfer/u);
        }
        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('digest-missing-run'),
                expected: {...pinned, runId: undefined},
                verify,
            }),
        ).rejects.toThrow(/producer run and attempt/u);
        expect(() =>
            buildExpectedRestoreTransfer({
                kind: 'browser',
                commit,
                tree,
                tag: null,
                env: {...sameRun, EVB_WASM_ARCHIVE_SHA256: 'f'.repeat(63)},
            }),
        ).toThrow(/Invalid EVB_WASM_ARCHIVE_SHA256/u);
    });

    it('accepts provenance from the producer run in the producer attempt or a later one', async () => {
        const file = archive('later-attempt', manifest('browser', browserPaths));
        const restore = (name: string, invocation: {runId: string; attempt: string}) =>
            restoreWasmTransfer({
                archive: file,
                destination: destination(name),
                expected,
                verify: (subject: string) => attest(subject, undefined, invocation),
            });
        await restore('same-attempt', {runId: '123', attempt: '2'});
        await restore('later-attempt', {runId: '123', attempt: '3'});
        await restore('much-later-attempt', {runId: '123', attempt: '10'});
        for (const [name, invocation] of [
            ['earlier-attempt', {runId: '123', attempt: '1'}],
            ['other-run', {runId: '1234', attempt: '2'}],
            ['malformed-attempt', {runId: '123', attempt: '02'}],
            ['suffixed-attempt', {runId: '123', attempt: '3/extra'}],
        ] as const) {
            await expect(restore(name, invocation), name).rejects.toThrow(/producer invocation/u);
        }
    });

    it('verifies a published Store input attested by a later finalize attempt', async () => {
        const file = archive('store', manifest('release', [...sharedWasmPaths, ...Object.keys(releaseContents), ...modelPaths]));
        const store: IExpectedTransfer = {
            kind: 'release',
            commits: [commit],
            tree,
            tag,
            sourceRefs: [`refs/tags/${tag}`, 'refs/heads/main'],
        };
        const restore = (name: string, attempt: string) => {
            const root = destination(name);
            return restoreWasmTransfer({
                archive: file,
                destination: root,
                expected: store,
                verify: (subject: string, workflow: string) => {
                    expect(workflow).toBe('release.yml');
                    return attest(subject, undefined, {runId: '123', attempt});
                },
            });
        };
        await restore('store-same-attempt', '2');
        await restore('store-later-attempt', '4');
        await expect(restore('store-earlier-attempt', '1')).rejects.toThrow(/producer invocation/u);
    });
});

describe('Store release asset selection', () => {
    const asset = {name: RELEASE_SHARED_ARCHIVE, digest: `sha256:${'f'.repeat(64)}`, size: 32, state: 'uploaded'};
    const release = {tagName: tag, publishedAt: '2026-12-05', isDraft: false, assets: [asset]};
    it('requires the digest from the requested published cohort', () => {
        expect(assertStoreReleaseAsset(release, tag)).toBe(asset);
        expect(() => assertStoreReleaseAsset(release, 'v1.2.4')).toThrow(/published release/u);
        expect(() => assertStoreReleaseAsset({...release, isDraft: true}, tag)).toThrow(/published release/u);
    });
});
