import {readFileSync} from 'node:fs';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {afterEach, describe, expect, it} from 'vitest';
import {getBundledPdfjsSnapshot, resolvePdfjsBaseDir} from '@electron/pdf/pdfjsAssets';
import {PDFJS_SNAPSHOT_REQUIRED_ENTRIES, readPdfjsSnapshot} from '@electron/pdf/pdfjsSnapshot';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {resolveScanCleanupHostRasterProducerIdentity} from '@electron/features/scan-cleanup/scanCleanupHostRaster';

const ACTIVE_SNAPSHOT_ID = '48d452f9a556832710e339b2da7a529de4bba5315287242a6323d6470e5bd715';
const REPO_ROOT = resolve(import.meta.dirname, '..', '..', '..');
const tempDirs: string[] = [];

async function makeTempDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-pdfjs-assets-'));
    tempDirs.push(dir);
    return dir;
}

/** Writes the hash-only layout electron-builder packs: `assets.json` plus one snapshot. */
async function writeSnapshotLayout(pdfBase: string, options: {omit?: readonly string[]; version?: string} = {}) {
    const snapshotDir = join(pdfBase, ACTIVE_SNAPSHOT_ID);
    await mkdir(snapshotDir, {recursive: true});
    await writeFile(join(pdfBase, 'assets.json'), `${JSON.stringify([ACTIVE_SNAPSHOT_ID])}\n`, 'utf8');
    for (const entry of PDFJS_SNAPSHOT_REQUIRED_ENTRIES) {
        if (options.omit?.includes(entry)) {
            continue;
        }
        if (entry === '.pdfjs-version') {
            await writeFile(join(snapshotDir, entry), options.version ?? '6.3.322\n', 'utf8');
        } else if (entry === 'pdf.worker.min.mjs') {
            await writeFile(join(snapshotDir, entry), 'worker-v1', 'utf8');
        } else {
            await mkdir(join(snapshotDir, entry), {recursive: true});
        }
    }
    return snapshotDir;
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
    it('resolves each runtime mode to one pdf/ directory without reading cwd', () => {
        expect(resolvePdfjsBaseDir({mode: 'packaged', resourcesPath: '/Applications/EVB Viewer.app/Contents/Resources'})).toBe(
            join('/Applications/EVB Viewer.app/Contents/Resources', 'app.asar', 'nuxt-output', 'public', 'pdf'),
        );
        expect(resolvePdfjsBaseDir({mode: 'built-renderer', staticRoot: '/repo/nuxt-output/public'})).toBe(
            join('/repo/nuxt-output/public', 'pdf'),
        );
        expect(resolvePdfjsBaseDir({mode: 'dev', projectRoot: '/repo'})).toBe(join('/repo', 'public', 'pdf'));
    });

    it('reads the packaged hash-only snapshot under resourcesPath into an immutable descriptor', async () => {
        const resourcesPath = join(await makeTempDir(), 'Resources');
        const pdfBase = resolvePdfjsBaseDir({mode: 'packaged', resourcesPath});
        const snapshotDir = await writeSnapshotLayout(pdfBase);

        const snapshot = readPdfjsSnapshot(pdfBase);
        expect(snapshot).toEqual({
            baseDir: pdfBase,
            assetRoot: snapshotDir,
            snapshotId: ACTIVE_SNAPSHOT_ID,
            version: '6.3.322',
        });
        expect(Object.isFrozen(snapshot)).toBe(true);
    });

    it('selects the active snapshot over the flat copies a dev checkout also keeps', async () => {
        const pdfBase = join(await makeTempDir(), 'pdf');
        const snapshotDir = await writeSnapshotLayout(pdfBase, {version: 'snapshot-version\n'});
        await mkdir(join(pdfBase, 'standard_fonts'), {recursive: true});
        await writeFile(join(pdfBase, '.pdfjs-version'), 'flat-version\n', 'utf8');

        expect(readPdfjsSnapshot(pdfBase)).toMatchObject({assetRoot: snapshotDir, version: 'snapshot-version'});
    });

    it('rejects a missing, malformed or unnamed manifest and an incomplete snapshot instead of falling back', async () => {
        const root = await makeTempDir();

        const flatOnly = join(root, 'flat-only');
        await mkdir(join(flatOnly, 'standard_fonts'), {recursive: true});
        expect(() => readPdfjsSnapshot(flatOnly)).toThrow(/manifest is unreadable/u);

        const malformed = join(root, 'malformed');
        await writeSnapshotLayout(malformed);
        await writeFile(join(malformed, 'assets.json'), '{not-json', 'utf8');
        expect(() => readPdfjsSnapshot(malformed)).toThrow(/manifest is unreadable/u);

        const unnamed = join(root, 'unnamed');
        await writeSnapshotLayout(unnamed);
        for (const manifest of ['[]', '["not-a-digest"]', `"${ACTIVE_SNAPSHOT_ID}"`, '{}']) {
            await writeFile(join(unnamed, 'assets.json'), manifest, 'utf8');
            expect(() => readPdfjsSnapshot(unnamed)).toThrow(/names no active snapshot/u);
        }

        for (const entry of PDFJS_SNAPSHOT_REQUIRED_ENTRIES) {
            const incomplete = join(root, `without${entry}`);
            await writeSnapshotLayout(incomplete, {omit: [entry]});
            expect(() => readPdfjsSnapshot(incomplete)).toThrow(new RegExp(`is missing: ${entry.replace('.', '\\.')}$`, 'u'));
        }

        const blankVersion = join(root, 'blank-version');
        await writeSnapshotLayout(blankVersion, {version: '\n'});
        expect(() => readPdfjsSnapshot(blankVersion)).toThrow(/empty \.pdfjs-version/u);
    });

    it("resolves this checkout's active snapshot for unpackaged runs", () => {
        const snapshot = getBundledPdfjsSnapshot();
        const [activeId] = JSON.parse(readFileSync(join(REPO_ROOT, 'public', 'pdf', 'assets.json'), 'utf8')) as string[];

        expect(snapshot.baseDir).toBe(join(REPO_ROOT, 'public', 'pdf'));
        expect(snapshot.snapshotId).toBe(activeId);
        expect(snapshot.assetRoot).toBe(join(REPO_ROOT, 'public', 'pdf', activeId!));
        expect(getBundledPdfjsSnapshot()).toBe(snapshot);
    });

    it('builds PDF.js Node options from an explicit asset root and fails on a root without assets', async () => {
        const pdfBase = join(await makeTempDir(), 'pdf');
        const snapshotDir = await writeSnapshotLayout(pdfBase);

        const options = createPdfjsNodeDocumentOptions(snapshotDir);
        expect(options.standardFontDataUrl).toBe(`${join(snapshotDir, 'standard_fonts')}/`);
        expect(options.cMapUrl).toBe(`${join(snapshotDir, 'cmaps')}/`);
        expect(options.wasmUrl).toBe(`${join(snapshotDir, 'wasm')}/`);
        expect(options.iccUrl).toBe(`${join(snapshotDir, 'iccs')}/`);

        // The packaged pdf/ directory itself has no flat fonts: passing it is a wiring error.
        expect(() => createPdfjsNodeDocumentOptions(pdfBase)).toThrow(/PDF\.js asset directory is missing/u);
    });

    it('digests the Scan Cleanup raster producer from the active snapshot', async () => {
        const pdfBase = join(await makeTempDir(), 'pdf');
        const snapshotDir = await writeSnapshotLayout(pdfBase);

        const first = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsSnapshot: readPdfjsSnapshot(pdfBase),
            pageOpsWasmPath: null,
        });
        expect(first.pdfjsVersion).toBe('6.3.322');
        expect(first.pdfjsAssetDigest).toMatch(/^[a-f0-9]{64}$/u);

        await writeFile(join(snapshotDir, 'pdf.worker.min.mjs'), 'worker-v2-changed', 'utf8');
        const second = await resolveScanCleanupHostRasterProducerIdentity({
            pdfjsSnapshot: readPdfjsSnapshot(pdfBase),
            pageOpsWasmPath: null,
        });
        expect(second.pdfjsVersion).toBe('6.3.322');
        expect(second.pdfjsAssetDigest).not.toBe(first.pdfjsAssetDigest);
    });
});
