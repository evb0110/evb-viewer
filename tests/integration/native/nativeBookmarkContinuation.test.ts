import { spawnSync } from 'node:child_process';
import {
    copyFile,
    mkdtemp,
    readFile,
    rm,
    writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    PDFDict,
    PDFDocument,
    PDFHexString,
    PDFName,
    PDFRef,
    PDFString,
} from 'pdf-lib';
import {
    afterAll,
    afterEach,
    describe,
    expect,
    it,
} from 'vitest';
import { normalizePdfNativeMutationSet } from '@contracts/nativePdfMutations';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { splitPdfNativeMutationSetIntoBoundedChunks } from '@pdf-core/nativePdfMutationPolicy';

const NATIVE_BOOKMARK_TIMEOUT_MS = 180_000;

function decodePdfText(value: unknown) {
    return value instanceof PDFString || value instanceof PDFHexString
        ? value.decodeText()
        : null;
}

function checkWithExternalQpdf(filePath: string) {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

describe('native bookmark continuation integration', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
            tempRoot = '';
        }
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it('saves and reopens 10,001 flat bookmarks through bounded native appends', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-native-bookmarks-'));
        const inputPath = join(tempRoot, 'input.pdf');
        const workingPath = join(tempRoot, 'working.pdf');
        const source = await PDFDocument.create();
        source.addPage([
            612,
            792,
        ]);
        await writeFile(inputPath, await source.save());
        await copyFile(inputPath, workingPath);

        const mutations = normalizePdfNativeMutationSet({ bookmarks: {
            totalPages: 1,
            untitledLabel: 'Untitled',
            items: Array.from({ length: 10_001 }, (_, index) => ({
                title: `Bookmark ${index}`,
                pageIndex: 0,
                pageYRatio: null,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [],
            })),
        } }, 'mutations');
        const chunks = splitPdfNativeMutationSetIntoBoundedChunks(mutations);
        expect(chunks).toHaveLength(3);

        for (const chunk of chunks) {
            const { output, report } = await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'saveMutations',
                        payload: {
                            modifiedAt: "D:20260829120500+04'00'",
                            mutations: chunk,
                        },
                    },
                },
                [workingPath],
                { outputPath: workingPath },
            );
            expect(output).toBe(workingPath);
            expect(report.appended).toBe(true);
        }

        const structure = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [workingPath]);
        expect(structure.report).toEqual({ pageCount: 1, warnings: [] });
        checkWithExternalQpdf(workingPath);

        const reopened = await PDFDocument.load(await readFile(workingPath), { updateMetadata: false });
        const outlines = reopened.catalog.lookup(PDFName.of('Outlines'), PDFDict);
        expect(outlines.get(PDFName.of('Count'))?.toString()).toBe('10001');
        let current = outlines.get(PDFName.of('First'));
        let count = 0;
        let firstTitle: string | null = null;
        let lastTitle: string | null = null;
        while (current instanceof PDFRef) {
            const item = reopened.context.lookup(current, PDFDict);
            const title = decodePdfText(item.get(PDFName.of('Title')));
            firstTitle ??= title;
            lastTitle = title;
            count += 1;
            current = item.get(PDFName.of('Next'));
        }
        expect({
            count,
            firstTitle,
            lastTitle,
        }).toEqual({
            count: 10_001,
            firstTitle: 'Bookmark 0',
            lastTitle: 'Bookmark 10000',
        });
    }, NATIVE_BOOKMARK_TIMEOUT_MS);
});
