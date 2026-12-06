import {mkdir, mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import path, {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterEach, describe, expect, it} from 'vitest';

interface IBuildBrowserExtensionModule {
    assertPackagedWasmAbi: (root: string, members: ReadonlyArray<{key: string; sourcePath: string; sha256: string}>) => void;
    assertStoreReadableScripts: (root: string) => void;
    copyWorkspaceOutput: (sourceRoot: string, targetRoot: string, wasmKeys?: ReadonlySet<string>) => void;
}

const {assertPackagedWasmAbi, assertStoreReadableScripts, copyWorkspaceOutput} = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/build-browser-extension.mjs')).href
)) as IBuildBrowserExtensionModule;

const currentId = 'a'.repeat(64);
const retainedId = 'b'.repeat(64);
const temporaryRoots: string[] = [];

async function createTemporaryRoot() {
    const root = await mkdtemp(path.join(tmpdir(), 'evb-browser-extension-'));
    temporaryRoots.push(root);
    return root;
}

async function writeTree(root: string, files: Record<string, string>) {
    for (const [file, contents] of Object.entries(files)) {
        await mkdir(path.dirname(path.join(root, file)), {recursive: true});
        await writeFile(path.join(root, file), contents);
    }
}

afterEach(async () => {
    await Promise.all(temporaryRoots.splice(0).map((root) => rm(root, {recursive: true, force: true})));
});

describe('build-browser-extension', () => {
    it('packages only the current browser WASM and PDF.js assets', async () => {
        const sourceRoot = await createTemporaryRoot();
        const targetRoot = path.join(await createTemporaryRoot(), 'unpacked');
        const currentKey = `wasm/by-content/${currentId}/evb-qpdf.wasm`;
        const retainedKey = `wasm/by-content/${retainedId}/evb-qpdf.wasm`;
        await writeTree(sourceRoot, {
            [currentKey]: 'current qpdf',
            [retainedKey]: 'older qpdf',
            'wasm/evb-qpdf.wasm': 'canonical qpdf',
            'index.html': '<!doctype html>',
            'robots.txt': 'excluded',
            'pdf/assets.json': `${JSON.stringify([currentId, retainedId])}\n`,
            'pdf/pdf.worker.min.mjs': 'export const root = true;',
            'pdf/wasm/openjpeg.wasm': 'WASM',
            [`pdf/${currentId}/wasm/openjpeg.wasm`]: 'WASM',
            [`pdf/${retainedId}/wasm/openjpeg.wasm`]: 'WASM',
            [`pdf/${currentId}/pdf.worker.min.mjs`]: 'export const current = true;',
            [`pdf/${retainedId}/pdf.worker.min.mjs`]: 'export const retained = true;',
        });

        copyWorkspaceOutput(sourceRoot, targetRoot, new Set([currentKey]));
        expect(await readdir(path.join(targetRoot, 'wasm'))).toEqual(['by-content']);
        expect(await readdir(path.join(targetRoot, 'wasm/by-content'))).toEqual([currentId]);
        expect(await readFile(path.join(targetRoot, currentKey), 'utf8')).toBe('current qpdf');

        expect((await readdir(path.join(targetRoot, 'pdf'))).sort()).toEqual([currentId, 'assets.json']);
        expect(JSON.parse(await readFile(path.join(targetRoot, 'pdf/assets.json'), 'utf8'))).toEqual([currentId]);
        expect(await readdir(targetRoot)).not.toContain('robots.txt');
        expect(await readFile(path.join(targetRoot, 'pdf', currentId, 'wasm/openjpeg.wasm'), 'utf8')).toBe('WASM');
        expect(await readFile(path.join(sourceRoot, 'pdf/wasm/openjpeg.wasm'), 'utf8')).toBe('WASM');
    });

    it('rejects a workspace build without a current PDF.js snapshot', async () => {
        const sourceRoot = await createTemporaryRoot();
        await writeTree(sourceRoot, {'pdf/assets.json': '[]\n'});

        expect(() => copyWorkspaceOutput(sourceRoot, path.join(sourceRoot, 'unpacked'))).toThrow(/no current PDF\.js snapshot/u);
    });

    it('rejects missing or ABI-incompatible WASM in the unpacked extension', async () => {
        const root = await createTemporaryRoot();
        const relativePath = `wasm/by-content/${currentId}/evb-pdf-image-combine.wasm`;
        const members = [{key: relativePath, sourcePath: 'public/wasm/evb-pdf-image-combine.wasm', sha256: currentId}];
        expect(() => assertPackagedWasmAbi(root, members)).toThrow(`Chrome extension asset ${relativePath}: expected a readable file`);

        await mkdir(path.dirname(path.join(root, relativePath)), {recursive: true});
        // Valid empty WASM module, such as one copied from a stale workspace build.
        await writeFile(path.join(root, relativePath), Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0));
        expect(() => assertPackagedWasmAbi(root, members)).toThrow(
            `Chrome extension asset ${relativePath}: export "memory" kind expected memory, got absent`,
        );
    });

    it('rejects packaged scripts that carry the core-js IE iframe polyfill', async () => {
        const root = await createTemporaryRoot();
        await writeTree(root, {
            'assets/app.js': 'export const readable = Object.create(null);',
            'pdf/pdf.worker.min.mjs': 'self.onmessage = () => {};',
            'notes.txt': 'ActiveXObject in a non-script file is not executed',
        });
        expect(() => assertStoreReadableScripts(root)).not.toThrow();

        await writeTree(root, {
            'assets/vendor-pdfjs.js': 'var IE_PROTO = sharedKey("IE_PROTO"); var doc = new ActiveXObject("htmlfile");',
        });
        expect(() => assertStoreReadableScripts(root)).toThrow('assets/vendor-pdfjs.js (ActiveXObject, IE_PROTO)');
    });
});
