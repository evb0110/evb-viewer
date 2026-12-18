import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { BUNDLED_OCR_LANGUAGE_CODES, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';
import { TESSDATA_RUNTIME_DATA_ENTRY } from '@scripts/runtimeBinaryManifest';
import { pathToFileURL } from 'node:url';
import type { IExpectedTransfer } from '../../../scripts/wasm-transfer.mjs';
import {
    assertTransferredWasm,
    RELEASE_SHARED_ARCHIVE,
    restoreWasmTransfer,
    TRANSFER_REPOSITORY,
} from '../../../scripts/wasm-transfer.mjs';

const { assertStoreReleaseAsset } = await import(pathToFileURL(path.resolve('scripts/release/restore-store-inputs.mjs')).href);
const { buildExpectedRestoreTransfer } = (await import(pathToFileURL(path.resolve('scripts/run-wasm-transfer.mjs')).href)) as {
    buildExpectedRestoreTransfer: (options: {
        kind: 'browser' | 'release';
        commit: string;
        tree: string;
        tag: string | null;
        env?: Record<string, string | undefined>;
    }) => IExpectedTransfer;
};
const {
    BROWSER_WASM_PUBLIC_PATHS,
    DESKTOP_VIEWER_WASM,
    getPrebuiltWasmPublicPaths,
    PREBUILT_WASM_FILES,
    REQUIRED_WEB_WASM_ASSETS,
    WASM_ARTIFACTS,
} = (await import(pathToFileURL(path.resolve('scripts/wasm-artifacts.mjs')).href)) as {
    BROWSER_WASM_PUBLIC_PATHS: string[];
    DESKTOP_VIEWER_WASM: string[];
    getPrebuiltWasmPublicPaths: (pin: unknown) => string[];
    PREBUILT_WASM_FILES: unknown[];
    REQUIRED_WEB_WASM_ASSETS: unknown[];
    WASM_ARTIFACTS: { id: string; publicRelativePath: string }[];
};
const prebuiltWasmPathSet = new Set(PREBUILT_WASM_FILES.flatMap((pin) => getPrebuiltWasmPublicPaths(pin)));

const buildIdsPath = '.tmp/wasm-build-ids.json';
const simdOraclePath = '.tmp/wasm-tests/scan-primitives-simd-oracle.wasm';
const evbMlSimdOraclePath = '.tmp/wasm-tests/evb-ml-simd-oracle.wasm';
const simdOracleFixtureBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
const commit = 'a'.repeat(40);
const tree = 'b'.repeat(40);
const tag = 'v1.2.3';
const producer = { repository: TRANSFER_REPOSITORY, workflow: 'ci.yml', runId: '123', attempt: '2' };
const expected: IExpectedTransfer = { kind: 'browser', commits: [commit], tree, tag: null, runId: '123', attempt: '2' };
const sharedWasmPaths = [...BROWSER_WASM_PUBLIC_PATHS, buildIdsPath];
const browserPaths = [...sharedWasmPaths, simdOraclePath, evbMlSimdOraclePath];
const modelPaths = BUNDLED_OCR_LANGUAGE_CODES.map((code) => `resources/tesseract/tessdata/${code}.traineddata`);
const desktopViewerWasmPaths = DESKTOP_VIEWER_WASM.map((name) => `public/wasm/${name}`);
const releaseContents: Record<string, string | Uint8Array> = {
    'dist-electron/main.js': 'main',
    'dist-electron/preload.cjs': 'preload',
    'dist-electron/package.json': '{}',
    'nuxt-output/public/electron/index.html': '<html></html>',
};
const scratch = mkdtempSync(path.join(tmpdir(), 'evb-wasm-transfer-test-'));
const source = path.join(scratch, 'source');

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function write(root: string, relative: string, data: string | Uint8Array) {
    const target = path.join(root, relative);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, data);
}

function linkOrCopy(from: string, to: string) {
    mkdirSync(path.dirname(to), { recursive: true });
    try {
        linkSync(from, to);
    } catch {
        copyFileSync(from, to);
    }
}

const fileMetadataCache = new Map<string, { bytes: number; sha256: string }>();

function readFileMetadata(relative: string) {
    let cached = fileMetadataCache.get(relative);
    if (!cached) {
        const bytes = readFileSync(path.join(source, relative));
        cached = { bytes: bytes.length, sha256: sha256(bytes) };
        fileMetadataCache.set(relative, cached);
    }
    return cached;
}

function manifest(kind: 'browser' | 'release', relativePaths: string[]) {
    return {
        schemaVersion: 1,
        kind,
        commit,
        tree,
        tag: kind === 'release' ? tag : null,
        version: kind === 'release' ? tag.slice(1) : null,
        producer: { ...producer, workflow: kind === 'release' ? 'release.yml' : 'ci.yml' },
        toolchain: { rustc: 'rustc test', cargo: 'cargo test' },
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
        files: relativePaths.map((relative) => ({ path: relative, ...readFileMetadata(relative) })),
    };
}

function archive(name: string, transfer: ReturnType<typeof manifest>, { manifestOnly = false } = {}) {
    const output = path.join(scratch, `${name}.tar`);
    const manifestDir = path.join(scratch, `manifest-${name}`);
    mkdirSync(manifestDir, { recursive: true });
    write(manifestDir, 'transfer-manifest.json', JSON.stringify(transfer));
    if (manifestOnly) {
        execFileSync('tar', ['-cf', output, '-C', manifestDir, 'transfer-manifest.json']);
    } else {
        execFileSync('tar', ['-cf', output, '-C', manifestDir, 'transfer-manifest.json']);
        execFileSync('tar', ['-rf', output, '-C', source, ...transfer.files.map((file) => file.path)]);
    }
    return output;
}

const archiveDigestCache = new Map<string, string>();

function cachedArchiveSha256(file: string) {
    let digest = archiveDigestCache.get(file);
    if (!digest) {
        digest = sha256(readFileSync(file));
        archiveDigestCache.set(file, digest);
    }
    return digest;
}

function attest(file: string, digest = cachedArchiveSha256(file), invocation = { runId: '123', attempt: '2' }) {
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
                statement: { subject: [{ digest: { sha256: digest } }] },
            },
        },
    ];
}

function destination(name: string) {
    const root = path.join(scratch, name);
    mkdirSync(root, { recursive: true });
    return root;
}

let sharedBrowserArchive = '';
let sharedBrowserDigest = '';
let sharedReleaseArchive = '';
let sharedReleaseManifestOnlyArchive = '';

beforeAll(() => {
    const existingBuildIds = existsSync(buildIdsPath)
        ? (JSON.parse(readFileSync(buildIdsPath, 'utf8')) as Record<string, { buildId: string; sha256: string }>)
        : {};
    const buildIds: Record<string, { buildId: string; sha256: string }> = {};
    const artifactByPublicPath = new Map(WASM_ARTIFACTS.map((artifact) => [artifact.publicRelativePath, artifact]));
    for (const [index, relative] of BROWSER_WASM_PUBLIC_PATHS.entries()) {
        if (prebuiltWasmPathSet.has(relative)) {
            linkOrCopy(relative, path.join(source, relative));
            continue;
        }
        // Cargo WASM outputs are validated against .tmp/wasm-build-ids.json inside the
        // transfer; small synthetic WASM headers exercise full manifest, digest, and
        // staging verification without piping ~27 MB through tar on every call.
        const synthetic = new Uint8Array([...simdOracleFixtureBytes, index & 0xff]);
        write(source, relative, synthetic);
        const artifact = artifactByPublicPath.get(relative);
        if (artifact) {
            const existingBuildId = existingBuildIds[artifact.id]?.buildId;
            buildIds[artifact.id] = {
                buildId:
                    typeof existingBuildId === 'string' && /^[a-f0-9]{64}$/u.test(existingBuildId)
                        ? existingBuildId
                        : sha256(Buffer.from(`fixture-build-id:${artifact.id}`)),
                sha256: sha256(synthetic),
            };
        }
    }
    write(source, buildIdsPath, `${JSON.stringify(buildIds, null, 2)}\n`);
    write(source, simdOraclePath, simdOracleFixtureBytes);
    write(source, evbMlSimdOraclePath, simdOracleFixtureBytes);
    for (const relative of modelPaths) {
        linkOrCopy(relative, path.join(source, relative));
    }
    for (const relative of desktopViewerWasmPaths) {
        releaseContents['nuxt-output/' + relative] = readFileSync(path.join(source, relative));
    }
    for (const [relative, data] of Object.entries(releaseContents)) {
        write(source, relative, data);
    }
    sharedBrowserArchive = archive('browser-shared', manifest('browser', browserPaths));
    sharedBrowserDigest = cachedArchiveSha256(sharedBrowserArchive);
    const releaseTransferManifest = manifest('release', [...sharedWasmPaths, ...Object.keys(releaseContents), ...modelPaths]);
    sharedReleaseArchive = archive('release-shared', releaseTransferManifest);
    cachedArchiveSha256(sharedReleaseArchive);
    sharedReleaseManifestOnlyArchive = archive('release-manifest-only', releaseTransferManifest, { manifestOnly: true });
    cachedArchiveSha256(sharedReleaseManifestOnlyArchive);
});

afterAll(() => rmSync(scratch, { recursive: true, force: true }));

describe('WASM transfer verification', () => {
    it('restores a verified cohort and requires those same bytes when building', async () => {
        const file = sharedBrowserArchive;
        const root = destination('verified');
        await restoreWasmTransfer({
            archive: file,
            destination: root,
            expected,
            verify: (subject: string, workflow: string) => {
                expect(workflow).toBe('ci.yml');
                return attest(subject, sharedBrowserDigest);
            },
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();
        expect(existsSync(path.join(root, simdOraclePath))).toBe(true);
        expect(sha256(readFileSync(path.join(root, simdOraclePath)))).toBe(sha256(simdOracleFixtureBytes));
        expect(existsSync(path.join(root, evbMlSimdOraclePath))).toBe(true);
        expect(sha256(readFileSync(path.join(root, evbMlSimdOraclePath)))).toBe(sha256(simdOracleFixtureBytes));
        expect(BROWSER_WASM_PUBLIC_PATHS).toHaveLength(6);
        for (const browserWasmPath of BROWSER_WASM_PUBLIC_PATHS) {
            expect(sha256(readFileSync(path.join(root, browserWasmPath)))).toBe(readFileMetadata(browserWasmPath).sha256);
        }
        const engine = WASM_ARTIFACTS.find((artifact) => artifact.id === 'evb-engine')!;
        write(root, engine.publicRelativePath, 'stale');
        expect(() => assertTransferredWasm(root)).toThrow(/stale transferred WASM/u);
    });

    it('stops before staging when the checked archive digest is different', async () => {
        const file = sharedBrowserArchive;
        const root = destination('tampered-out');
        await expect(
            restoreWasmTransfer({ archive: file, destination: root, expected, verify: () => attest(file, '0'.repeat(64)) }),
        ).rejects.toThrow(/provenance.*digest/u);
        expect(existsSync(path.join(root, 'public'))).toBe(false);
    });

    it('stages pinned models and required Rust PDF release assets, and rejects PDF.js payloads or digest mismatches', async () => {
        const releasePaths = [...sharedWasmPaths, ...Object.keys(releaseContents), ...modelPaths];
        const root = destination('release-out');
        const release: IExpectedTransfer = { kind: 'release', commits: [commit], tree, tag };
        const manifestOnlyOptions = {
            archive: sharedReleaseManifestOnlyArchive,
            destination: root,
            verify: (subject: string) => attest(subject),
        };
        await expect(restoreWasmTransfer({ ...manifestOnlyOptions, expected: { ...release, tag: 'v1.2.4' } })).rejects.toThrow(
            /release tag/u,
        );
        await expect(restoreWasmTransfer({ ...manifestOnlyOptions, expected: { ...release, commits: ['0'.repeat(40)] } })).rejects.toThrow(
            /checkout/u,
        );
        await restoreWasmTransfer({
            archive: sharedReleaseArchive,
            destination: root,
            expected: release,
            verify: (subject: string) => attest(subject),
        });
        for (const [index, code] of BUNDLED_OCR_LANGUAGE_CODES.entries()) {
            const bytes = readFileSync(path.join(root, modelPaths[index]!));
            expect(bytes.length).toBe(OCR_LANGUAGE_MODEL_BYTES[code]);
            expect(sha256(bytes)).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
        }
        for (const relative of desktopViewerWasmPaths) {
            expect(sha256(readFileSync(path.join(root, 'nuxt-output', relative)))).toBe(readFileMetadata(relative).sha256);
        }
        expect(existsSync(path.join(root, simdOraclePath))).toBe(false);
        expect(existsSync(path.join(root, evbMlSimdOraclePath))).toBe(false);
        expect(existsSync(path.join(root, 'resources/tesseract/tessdata/deu.traineddata'))).toBe(false);

        for (const missingPath of [
            'dist-electron/main.js',
            'nuxt-output/public/electron/index.html',
            'nuxt-output/public/wasm/evb-pdf-reader.wasm',
            'nuxt-output/public/wasm/evb-pdf-tile.wasm',
            'nuxt-output/public/wasm/evb-pdf-search.wasm',
            'nuxt-output/public/wasm/evb-djvu.wasm',
        ]) {
            const incompleteArchive = archive(
                `release-missing-${path.basename(missingPath)}`,
                manifest(
                    'release',
                    releasePaths.filter((entry) => entry !== missingPath),
                ),
                { manifestOnly: true },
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

        for (const staleRendererPath of ['nuxt-output/public/wasm/evb-pdf-reader.wasm', 'nuxt-output/public/wasm/evb-pdf-tile.wasm']) {
            const mismatchedRenderer = manifest('release', releasePaths);
            mismatchedRenderer.files.find((entry) => entry.path === staleRendererPath)!.sha256 = '0'.repeat(64);
            const mismatchedRendererArchive = archive(`release-mismatched-${path.basename(staleRendererPath)}`, mismatchedRenderer, {
                manifestOnly: true,
            });
            await expect(
                restoreWasmTransfer({
                    archive: mismatchedRendererArchive,
                    destination: destination(`release-mismatched-${path.basename(staleRendererPath)}-out`),
                    expected: release,
                    verify: (subject: string) => attest(subject),
                }),
            ).rejects.toThrow(`Release renderer WASM differs from transferred public WASM: ${staleRendererPath}`);
        }

        for (const forbiddenReleasePath of [
            'nuxt-output/public/wasm/evb-engine.wasm',
            'nuxt-output/public/wasm/evb-engine-threads.wasm',
            'nuxt-output/public/pdf/assets.json',
            'nuxt-output/public/pdf/pdf.worker.min.mjs',
            'nuxt-output/public/pdfjs/web/viewer.mjs',
        ]) {
            write(source, forbiddenReleasePath, 'forbidden release member');
            const forbiddenArchive = archive(
                `release-forbidden-${path.basename(forbiddenReleasePath)}`,
                manifest('release', [...releasePaths, forbiddenReleasePath]),
                { manifestOnly: true },
            );
            await expect(
                restoreWasmTransfer({
                    archive: forbiddenArchive,
                    destination: destination(`release-forbidden-${path.basename(forbiddenReleasePath)}-out`),
                    expected: release,
                    verify: (subject: string) => attest(subject),
                }),
            ).rejects.toThrow(`Invalid or duplicate transfer member: ${forbiddenReleasePath}`);
        }

        const pollutedRelease = archive(
            'release-polluted',
            manifest('release', [...browserPaths, ...Object.keys(releaseContents), ...modelPaths]),
            { manifestOnly: true },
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
        const file = sharedBrowserArchive;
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
            verify: (subject: string) => attest(subject, sharedBrowserDigest),
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();

        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('cross-run-bad-tree'),
                expected: { ...crossRunExpected, tree: 'e'.repeat(40) },
                verify: (subject: string) => attest(subject, sharedBrowserDigest),
            }),
        ).rejects.toThrow(/expected checkout/u);

        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('cross-run-bad-run'),
                expected: { ...crossRunExpected, runId: '456' },
                verify: (subject: string) => attest(subject, sharedBrowserDigest),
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
                env: { EVB_WASM_PRODUCER_COMMIT: 'not-a-sha' },
            }),
        ).toThrow(/Invalid EVB_WASM_PRODUCER_COMMIT/u);
    });

    it('pins a same-run transfer to its producer digest without provenance lookup', async () => {
        const file = sharedBrowserArchive;
        const digest = sharedBrowserDigest;
        const sameRun = { GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '3', EVB_WASM_PRODUCER_ATTEMPT: '2' };
        const pinned = buildExpectedRestoreTransfer({
            kind: 'browser',
            commit,
            tree,
            tag: null,
            env: { ...sameRun, EVB_WASM_PRODUCER_RUN_ID: '123', EVB_WASM_ARCHIVE_SHA256: ` ${digest.toUpperCase()} ` },
        });
        expect(pinned).toEqual({ ...expected, archiveSha256: digest });
        const verify = () => {
            throw new Error('digest mode must not verify provenance');
        };

        const root = destination('digest-pinned-out');
        await restoreWasmTransfer({ archive: file, destination: root, expected: pinned, verify });
        expect(() => assertTransferredWasm(root)).not.toThrow();

        for (const archiveSha256 of ['0'.repeat(64), digest.slice(1), `${digest.slice(0, 63)}g`]) {
            const rejected = destination(`digest-rejected-${archiveSha256.slice(-4)}`);
            await expect(
                restoreWasmTransfer({ archive: file, destination: rejected, expected: { ...pinned, archiveSha256 }, verify }),
            ).rejects.toThrow(/digest differs from its producer job output/u);
            expect(existsSync(path.join(rejected, 'public'))).toBe(false);
        }

        const tampered = archive(
            'digest-pinned-bad-manifest',
            { ...manifest('browser', browserPaths), tree: 'e'.repeat(40) },
            { manifestOnly: true },
        );
        await expect(
            restoreWasmTransfer({
                archive: tampered,
                destination: destination('digest-pinned-bad-manifest-out'),
                expected: { ...pinned, archiveSha256: cachedArchiveSha256(tampered) },
                verify,
            }),
        ).rejects.toThrow(/expected checkout/u);

        expect(
            buildExpectedRestoreTransfer({ kind: 'browser', commit, tree, tag: null, env: { ...sameRun, EVB_WASM_ARCHIVE_SHA256: '' } }),
        ).not.toHaveProperty('archiveSha256');
        for (const env of [
            { ...sameRun, EVB_WASM_PRODUCER_RUN_ID: '456' },
            { ...sameRun, EVB_WASM_PRODUCER_COMMIT: 'd'.repeat(40) },
            { GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '3' },
            { ...sameRun, EVB_WASM_PRODUCER_ATTEMPT: '' },
            { EVB_WASM_PRODUCER_ATTEMPT: '2' },
            { GITHUB_RUN_ID: '0', EVB_WASM_PRODUCER_ATTEMPT: '2' },
            { GITHUB_RUN_ID: 'abc', EVB_WASM_PRODUCER_ATTEMPT: '2' },
        ]) {
            expect(() =>
                buildExpectedRestoreTransfer({
                    kind: 'browser',
                    commit,
                    tree,
                    tag: null,
                    env: { ...env, EVB_WASM_ARCHIVE_SHA256: digest },
                }),
            ).toThrow(/same-run transfer/u);
        }
        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('digest-missing-run'),
                expected: { ...pinned, runId: undefined },
                verify,
            }),
        ).rejects.toThrow(/producer run and attempt/u);
        expect(() =>
            buildExpectedRestoreTransfer({
                kind: 'browser',
                commit,
                tree,
                tag: null,
                env: { ...sameRun, EVB_WASM_ARCHIVE_SHA256: 'f'.repeat(63) },
            }),
        ).toThrow(/Invalid EVB_WASM_ARCHIVE_SHA256/u);
    });

    it('accepts provenance from the producer run in the producer attempt or a later one', async () => {
        const file = sharedBrowserArchive;
        const restore = (name: string, invocation: { runId: string; attempt: string }) =>
            restoreWasmTransfer({
                archive: file,
                destination: destination(name),
                expected,
                verify: (subject: string) => attest(subject, sharedBrowserDigest, invocation),
            });
        await restore('same-attempt', { runId: '123', attempt: '2' });
        await restore('later-attempt', { runId: '123', attempt: '3' });
        await restore('much-later-attempt', { runId: '123', attempt: '10' });
        for (const [name, invocation] of [
            ['earlier-attempt', { runId: '123', attempt: '1' }],
            ['other-run', { runId: '1234', attempt: '2' }],
            ['malformed-attempt', { runId: '123', attempt: '02' }],
            ['suffixed-attempt', { runId: '123', attempt: '3/extra' }],
        ] as const) {
            await expect(restore(name, invocation), name).rejects.toThrow(/producer invocation/u);
        }
    });

    it('verifies a published Store input attested by a later finalize attempt', async () => {
        const store: IExpectedTransfer = {
            kind: 'release',
            commits: [commit],
            tree,
            tag,
            sourceRefs: [`refs/tags/${tag}`, 'refs/heads/main'],
        };
        const restore = (name: string, attempt: string, archivePath = sharedReleaseArchive) => {
            const root = destination(name);
            return restoreWasmTransfer({
                archive: archivePath,
                destination: root,
                expected: store,
                verify: (subject: string, workflow: string) => {
                    expect(workflow).toBe('release.yml');
                    return attest(subject, undefined, { runId: '123', attempt });
                },
            });
        };
        await restore('store-same-attempt', '2');
        await restore('store-later-attempt', '4');
        await expect(restore('store-earlier-attempt', '1', sharedReleaseManifestOnlyArchive)).rejects.toThrow(/producer invocation/u);
    });

    it('restores archives with trailing tar zero-block padding without EPIPE', async () => {
        const paddedArchive = path.join(scratch, 'padded-browser.tar');
        writeFileSync(paddedArchive, Buffer.concat([readFileSync(sharedBrowserArchive), Buffer.alloc(128 * 1024)]));
        const paddedDigest = createHash('sha256').update(readFileSync(paddedArchive)).digest('hex');
        const root = destination('padded-browser-out');
        await restoreWasmTransfer({
            archive: paddedArchive,
            destination: root,
            expected: { ...expected, archiveSha256: paddedDigest },
            verify: () => {
                throw new Error('digest mode must not verify provenance');
            },
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();
    });
});

describe('Store release asset selection', () => {
    const asset = { name: RELEASE_SHARED_ARCHIVE, digest: `sha256:${'f'.repeat(64)}`, size: 32, state: 'uploaded' };
    const release = { tagName: tag, publishedAt: '2026-12-05', isDraft: false, assets: [asset] };
    it('requires the digest from the requested published cohort', () => {
        expect(assertStoreReleaseAsset(release, tag)).toBe(asset);
        expect(() => assertStoreReleaseAsset(release, 'v1.2.4')).toThrow(/published release/u);
        expect(() => assertStoreReleaseAsset({ ...release, isDraft: true }, tag)).toThrow(/published release/u);
    });
});
