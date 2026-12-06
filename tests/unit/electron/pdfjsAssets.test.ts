import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it} from 'vitest';
import {
    findPdfjsAssetRoot,
    getDefaultPdfjsBaseDirCandidates,
    readActivePdfjsSnapshotId,
    resolvePdfjsSnapshotFile,
    resolvePdfjsSnapshotInDir,
} from '@electron/pdf/pdfjsAssets';
import {resolveScanCleanupHostRasterProducerIdentity} from '@electron/features/scan-cleanup/scanCleanupHostRaster';

const ACTIVE_SNAPSHOT_ID = '48d452f9a556832710e339b2da7a529de4bba5315287242a6323d6470e5bd715';
const tempDirs: string[] = [];

async function makeTempDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-pdfjs-assets-'));
    tempDirs.push(dir);
    return dir;
}

afterEach(async () => {
    await Promise.all(
        tempDirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

describe('pdfjsAssets', () => {
    it('resolves the packaged snapshot-only layout under resourcesPath with cwd=/', async () => {
        const root = await makeTempDir();
        const resourcesPath = join(root, 'Resources');
        const pdfBase = join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf');
        const snapshotDir = join(pdfBase, ACTIVE_SNAPSHOT_ID);

        await mkdir(join(snapshotDir, 'standard_fonts'), {recursive: true});
        await writeFile(join(pdfBase, 'assets.json'), `${JSON.stringify([ACTIVE_SNAPSHOT_ID])}\n`, 'utf8');
        await writeFile(join(snapshotDir, '.pdfjs-version'), '6.3.322\n', 'utf8');
        await writeFile(join(snapshotDir, 'pdf.worker.min.mjs'), 'worker-v1', 'utf8');

        const candidates = getDefaultPdfjsBaseDirCandidates({
            resourcesPath,
            cwd: '/',
        });
        expect(findPdfjsAssetRoot(candidates)).toBe(snapshotDir);

        const snapshot = resolvePdfjsSnapshotInDir(pdfBase);
        expect(snapshot).toEqual({
            baseDir: pdfBase,
            assetRoot: snapshotDir,
            snapshotId: ACTIVE_SNAPSHOT_ID,
        });
        expect(resolvePdfjsSnapshotFile(snapshot, '.pdfjs-version')).toBe(join(snapshotDir, '.pdfjs-version'));
        expect(resolvePdfjsSnapshotFile(snapshot, 'pdf.worker.min.mjs')).toBe(join(snapshotDir, 'pdf.worker.min.mjs'));
    });

    it('prefers the active snapshot over flat files in dual dev layouts and falls back to flat layouts', async () => {
        const root = await makeTempDir();
        const dualDir = join(root, 'dual');
        const snapshotDir = join(dualDir, ACTIVE_SNAPSHOT_ID);
        await mkdir(join(dualDir, 'standard_fonts'), {recursive: true});
        await mkdir(join(snapshotDir, 'standard_fonts'), {recursive: true});
        await writeFile(join(dualDir, 'assets.json'), `${JSON.stringify([ACTIVE_SNAPSHOT_ID])}\n`, 'utf8');
        await writeFile(join(dualDir, '.pdfjs-version'), 'flat-version\n', 'utf8');
        await writeFile(join(snapshotDir, '.pdfjs-version'), 'snapshot-version\n', 'utf8');

        expect(findPdfjsAssetRoot([dualDir])).toBe(snapshotDir);
        expect(resolvePdfjsSnapshotFile(resolvePdfjsSnapshotInDir(dualDir), '.pdfjs-version')).toBe(join(snapshotDir, '.pdfjs-version'));

        const flatDir = join(root, 'flat');
        await mkdir(join(flatDir, 'standard_fonts'), {recursive: true});
        await writeFile(join(flatDir, '.pdfjs-version'), 'flat-only\n', 'utf8');

        expect(readActivePdfjsSnapshotId(flatDir)).toBeNull();
        expect(findPdfjsAssetRoot([flatDir])).toBe(flatDir);
        expect(resolvePdfjsSnapshotFile(resolvePdfjsSnapshotInDir(flatDir), '.pdfjs-version')).toBe(join(flatDir, '.pdfjs-version'));
    });

    it('returns null for malformed manifests or missing standard_fonts', async () => {
        const root = await makeTempDir();
        const badManifestDir = join(root, 'bad-manifest');
        await mkdir(badManifestDir, {recursive: true});
        await writeFile(join(badManifestDir, 'assets.json'), '{not-json', 'utf8');

        expect(readActivePdfjsSnapshotId(badManifestDir)).toBeNull();
        expect(findPdfjsAssetRoot([badManifestDir])).toBeNull();
    });

    it('resolves scan-cleanup raster producer PDF.js version and worker digest from snapshot-only layouts', async () => {
        const root = await makeTempDir();
        const pdfBase = join(root, 'pdf');
        const snapshotDir = join(pdfBase, ACTIVE_SNAPSHOT_ID);
        await mkdir(snapshotDir, {recursive: true});
        await writeFile(join(pdfBase, 'assets.json'), `${JSON.stringify([ACTIVE_SNAPSHOT_ID])}\n`, 'utf8');
        await writeFile(join(snapshotDir, '.pdfjs-version'), '6.3.322\n', 'utf8');
        await writeFile(join(snapshotDir, 'pdf.worker.min.mjs'), 'worker-v1', 'utf8');

        const first = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsAssetsDir: pdfBase,
            pageOpsWasmPath: null,
        });
        expect(first.pdfjsVersion).toBe('6.3.322');
        expect(first.pdfjsAssetDigest).toMatch(/^[a-f0-9]{64}$/u);

        await writeFile(join(snapshotDir, 'pdf.worker.min.mjs'), 'worker-v2-changed', 'utf8');
        const second = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsAssetsDir: pdfBase,
            pageOpsWasmPath: null,
        });
        expect(second.pdfjsVersion).toBe('6.3.322');
        expect(second.pdfjsAssetDigest).not.toBe(first.pdfjsAssetDigest);

        const flatDir = join(root, 'flat-pdf');
        await mkdir(flatDir, {recursive: true});
        await writeFile(join(flatDir, '.pdfjs-version'), '6.3.322\n', 'utf8');
        await writeFile(join(flatDir, 'pdf.worker.min.mjs'), 'flat-worker-v1', 'utf8');
        const flatFirst = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsAssetsDir: flatDir,
            pageOpsWasmPath: null,
        });
        expect(flatFirst.pdfjsVersion).toBe('6.3.322');
        expect(flatFirst.pdfjsAssetDigest).toMatch(/^[a-f0-9]{64}$/u);

        await writeFile(join(flatDir, 'pdf.worker.min.mjs'), 'flat-worker-v2', 'utf8');
        const flatSecond = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsAssetsDir: flatDir,
            pageOpsWasmPath: null,
        });
        expect(flatSecond.pdfjsAssetDigest).not.toBe(flatFirst.pdfjsAssetDigest);
    });
});
