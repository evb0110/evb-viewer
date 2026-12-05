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
const {BROWSER_WASM_PUBLIC_PATHS, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS} = (await import(
    pathToFileURL(path.resolve('scripts/wasm-artifacts.mjs')).href
)) as {
    BROWSER_WASM_PUBLIC_PATHS: string[];
    REQUIRED_WEB_WASM_ASSETS: unknown[];
    WASM_ARTIFACTS: {id: string; desktopRelativePath?: string; publicRelativePath: string}[];
};

const buildIdsPath = '.tmp/wasm-build-ids.json';
const commit = 'a'.repeat(40);
const tree = 'b'.repeat(40);
const tag = 'v1.2.3';
const activePdf = 'c'.repeat(64);
const producer = {repository: TRANSFER_REPOSITORY, workflow: 'ci.yml', runId: '123', attempt: '2'};
const expected: IExpectedTransfer = {kind: 'browser', commits: [commit], tree, tag: null, runId: '123', attempt: '2'};
const browserPaths = [...BROWSER_WASM_PUBLIC_PATHS, buildIdsPath];
const modelPaths = BUNDLED_OCR_LANGUAGE_CODES.map((code) => `resources/tesseract/tessdata/${code}.traineddata`);
const releaseContents = {
    'dist-electron/main.js': 'main',
    'dist-electron/preload.cjs': 'preload',
    'dist-electron/package.json': '{}',
    'nuxt-output/public/electron/index.html': '<html></html>',
    'nuxt-output/public/pdf/assets.json': JSON.stringify([activePdf]),
    [`nuxt-output/public/pdf/${activePdf}/pdf.worker.min.mjs`]: 'worker',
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

function archive(name: string, transfer: ReturnType<typeof manifest>, files = transfer.files.map((file) => file.path)) {
    const output = path.join(scratch, `${name}.tar`);
    write(source, 'transfer-manifest.json', JSON.stringify(transfer));
    execFileSync('tar', ['-cf', path.relative(source, output), 'transfer-manifest.json', ...files], {cwd: source});
    return output;
}

function attest(file: string, digest = sha256(readFileSync(file))) {
    return [
        {
            verificationResult: {
                signature: {
                    certificate: {
                        sourceRepositoryDigest: commit,
                        sourceRepositoryRef: `refs/tags/${tag}`,
                        runInvocationURI: `https://github.com/${TRANSFER_REPOSITORY}/actions/runs/123/attempts/2`,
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
        const host = WASM_ARTIFACTS.find((artifact) => artifact.desktopRelativePath)!;
        expect(sha256(readFileSync(path.join(root, host.desktopRelativePath!)))).toBe(sha256(readFileSync(host.publicRelativePath)));
        write(root, host.publicRelativePath, 'stale');
        expect(() => assertTransferredWasm(root)).toThrow(/stale transferred WASM/u);
    });

    it('restores the verified bytes from an archive in a separate directory', async () => {
        const file = archive('separate', manifest('browser', browserPaths));
        const root = destination('separate-out');
        await restoreWasmTransfer({
            archive: file,
            destination: root,
            expected,
            verify: (subject: string) => {
                const attestation = attest(subject);
                rmSync(subject);
                return attestation;
            },
        });
        expect(() => assertTransferredWasm(root)).not.toThrow();
    });

    it('stops before staging when the checked archive digest is different', async () => {
        const file = archive('tampered', manifest('browser', browserPaths));
        const root = destination('tampered-out');
        await expect(
            restoreWasmTransfer({archive: file, destination: root, expected, verify: () => attest(file, '0'.repeat(64))}),
        ).rejects.toThrow(/provenance.*digest/u);
        expect(existsSync(path.join(root, 'public'))).toBe(false);
    });

    it('rejects a producer stage record for different WASM bytes', async () => {
        const receipt = readFileSync(path.join(source, buildIdsPath));
        const records = JSON.parse(receipt.toString('utf8'));
        records[WASM_ARTIFACTS[0]!.id].sha256 = '0'.repeat(64);
        let file: string;
        try {
            write(source, buildIdsPath, JSON.stringify(records));
            file = archive('stale-stage-record', manifest('browser', browserPaths));
        } finally {
            write(source, buildIdsPath, receipt);
        }
        const root = destination('stale-stage-record-out');
        await expect(
            restoreWasmTransfer({archive: file, destination: root, expected, verify: (subject) => attest(subject)}),
        ).rejects.toThrow(/stage record does not match/u);
        expect(existsSync(path.join(root, 'public'))).toBe(false);
    });

    it('rejects an otherwise valid archive signed by the wrong producer run', async () => {
        const transfer = manifest('browser', browserPaths);
        transfer.producer.attempt = '3';
        const file = archive('bad-producer', transfer);
        await expect(
            restoreWasmTransfer({
                archive: file,
                destination: destination('bad-producer-out'),
                expected,
                verify: (subject: string) => attest(subject),
            }),
        ).rejects.toThrow(/provenance.*invocation/u);
    });

    it('rejects a missing archive member and a wrongly pinned Cargo recipe', async () => {
        const transfer = manifest('browser', browserPaths);
        const root = destination('missing-out');
        const missing = archive('missing', transfer, browserPaths.slice(1));
        await expect(
            restoreWasmTransfer({archive: missing, destination: root, expected, verify: (file: string) => attest(file)}),
        ).rejects.toThrow(/file set differs/u);
        transfer.recipe = [];
        const recipe = archive('recipe', transfer);
        await expect(
            restoreWasmTransfer({archive: recipe, destination: root, expected, verify: (file: string) => attest(file)}),
        ).rejects.toThrow(/different WASM recipe/u);
    });

    it('stages precisely the pinned bundled models and rejects another tag or commit', async () => {
        const transfer = manifest('release', [...browserPaths, ...Object.keys(releaseContents), ...modelPaths]);
        const file = archive('release', transfer);
        const root = destination('release-out');
        write(root, 'public/pdf/assets.json', JSON.stringify([activePdf]));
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
        expect(existsSync(path.join(root, 'resources/tesseract/tessdata/deu.traineddata'))).toBe(false);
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
    it('rejects expired, missing and unpinned assets', () => {
        expect(() => assertStoreReleaseAsset({...release, assets: [{...asset, expired: true}]}, tag)).toThrow(/expired/u);
        expect(() => assertStoreReleaseAsset({...release, assets: []}, tag)).toThrow(/Missing/u);
        expect(() => assertStoreReleaseAsset({...release, assets: [{...asset, digest: null}]}, tag)).toThrow(/unpinned/u);
    });
});
