import {describe, expect, it, vi} from 'vitest';
import {createDjvuLibreEngine} from '@djvu-core/djvuLibreEngine';
import {
    buildDjvuPageComponentMap,
    DJVU_OUTLINE_MAX_BYTES,
    normalizeDjvuOutlineTree,
    resolveDjvuOutlineUrlToPageIndex,
} from '@djvu-core/djvuOutline';
import type {IDjvuLibreEmscriptenModule, IDjvuOutlineRawItem, TDjvuLibreModuleFactory} from '@djvu-core/djvuLibreTypes';

describe('djvuOutline', () => {
    it('preserves Unicode and punctuation in bookmark titles', () => {
        const raw: IDjvuOutlineRawItem[] = [
            {
                title: 'Глава café 📖 続き',
                url: '#2',
                children: [],
            },
            {
                title: 'line\nnext\t"quoted" \\n \\folder',
                url: '#1',
                children: [],
            },
        ];

        expect(normalizeDjvuOutlineTree(raw)).toMatchObject([
            {
                title: 'Глава café 📖 続き',
                pageIndex: 1,
                items: [],
            },
            {
                title: 'line\nnext\t"quoted" \\n \\folder',
                pageIndex: 0,
                items: [],
            },
        ]);
    });

    it('preserves nested bookmark structure and page destinations', () => {
        const raw: IDjvuOutlineRawItem[] = [
            {
                title: 'Part',
                url: '#2',
                children: [
                    {
                        title: 'Chapter',
                        url: '#7',
                        children: [],
                    },
                ],
            },
        ];

        expect(normalizeDjvuOutlineTree(raw)).toEqual([
            {
                title: 'Part',
                pageIndex: 1,
                namedDest: null,
                bold: false,
                italic: false,
                color: null,
                items: [
                    {
                        title: 'Chapter',
                        pageIndex: 6,
                        namedDest: null,
                        bold: false,
                        italic: false,
                        color: null,
                        items: [],
                    },
                ],
            },
        ]);
    });

    it('resolves component ID targets through the DjVu document page map', () => {
        const pageComponents = buildDjvuPageComponentMap([
            {
                id: 'p0001.djvu',
                name: 'p0001.djvu',
                title: '',
                pageNumber: 1,
                size: 100,
                type: 'page',
            },
            {
                id: 'p0002.djvu',
                name: 'p0002.djvu',
                title: '',
                pageNumber: 2,
                size: 100,
                type: 'page',
            },
            {
                id: 'shared.djbz',
                name: 'shared.djbz',
                title: '',
                pageNumber: null,
                size: 50,
                type: 'include',
            },
            {
                id: 'nb0003.djvu',
                name: 'nb0003.djvu',
                title: '',
                pageNumber: 3,
                size: 100,
                type: 'page',
            },
        ]);

        expect(resolveDjvuOutlineUrlToPageIndex('#p0002.djvu', pageComponents)).toBe(1);
        expect(resolveDjvuOutlineUrlToPageIndex('#nb0003.djvu', pageComponents)).toBe(2);
        expect(resolveDjvuOutlineUrlToPageIndex('#shared.djbz', pageComponents)).toBeNull();
        expect(resolveDjvuOutlineUrlToPageIndex('#99', pageComponents, 3)).toBeNull();
    });

    it('rejects outlines deeper than the interactive nesting limit', () => {
        let node: IDjvuOutlineRawItem = {
            title: 'Leaf',
            url: '#1',
            children: [],
        };
        for (let depth = 0; depth < 65; depth += 1) {
            node = {
                title: `Level ${depth}`,
                url: '#1',
                children: [node],
            };
        }

        expect(() => normalizeDjvuOutlineTree([node])).toThrow('nesting is capped at 64');
    });

    it('accepts serialized outlines above 256 KiB up to 1 MiB and rejects payloads above 1 MiB', async () => {
        expect(DJVU_OUTLINE_MAX_BYTES).toBe(1 * 1024 * 1024);

        const releaseOutput = vi.fn();
        let currentPayload = new Uint8Array(0);
        const heap = new Uint8Array(2 * 1024 * 1024);
        const outputOffset = 4096;

        const fakeModule = {
            HEAPU8: heap,
            _malloc: () => 64,
            _free: () => undefined,
            _evb_djvu_open: () => 1,
            _evb_djvu_close: () => undefined,
            _evb_djvu_unpin_components: () => undefined,
            _evb_djvu_get_outline: () => {
                heap.set(currentPayload, outputOffset);
                return 0;
            },
            _evb_djvu_output_ptr: () => outputOffset,
            _evb_djvu_output_len: () => currentPayload.byteLength,
            _evb_djvu_release_output: releaseOutput,
        } as unknown as IDjvuLibreEmscriptenModule;

        const factory: TDjvuLibreModuleFactory = async () => fakeModule;
        const engine = createDjvuLibreEngine({
            loadEngine: async () => ({
                factory,
                module: {} as WebAssembly.Module,
            }),
        });

        const doc = await engine.openDocument({initBytes: new Uint8Array([0x41, 0x54, 0x26, 0x54])});
        try {
            // 2,000 catalogue entries (~330 KiB): above the former 256 KiB ceiling and within 1 MiB.
            const bookEntries: IDjvuOutlineRawItem[] = Array.from({length: 2_000}, (_unused, index) => ({
                title: `Entry ${String(index + 1).padStart(4, '0')} ${'Catalogue description '.repeat(5)}`,
                url: `#${index + 1}`,
                children: [],
            }));
            currentPayload = new TextEncoder().encode(JSON.stringify(bookEntries));
            expect(currentPayload.byteLength).toBeGreaterThan(262_144);
            expect(currentPayload.byteLength).toBeLessThanOrEqual(DJVU_OUTLINE_MAX_BYTES);

            const bookOutline = await doc.getOutline();
            expect(bookOutline).toHaveLength(2_000);
            expect(normalizeDjvuOutlineTree(bookOutline, undefined, 2_000)).toHaveLength(2_000);

            // Exact 1 MiB ceiling is accepted.
            const prefix = '[{"title":"';
            const suffix = '","url":"#1","children":[]}]';
            const exactTitleLength = DJVU_OUTLINE_MAX_BYTES - Buffer.byteLength(prefix + suffix, 'utf8');
            currentPayload = new TextEncoder().encode(`${prefix}${'a'.repeat(exactTitleLength)}${suffix}`);
            expect(currentPayload.byteLength).toBe(DJVU_OUTLINE_MAX_BYTES);
            const exactBoundary = await doc.getOutline();
            expect(exactBoundary).toHaveLength(1);
            expect(exactBoundary[0]?.title.length).toBe(exactTitleLength);

            // 1 byte over 1 MiB is rejected and releases WASM output buffer.
            releaseOutput.mockClear();
            currentPayload = new Uint8Array(DJVU_OUTLINE_MAX_BYTES + 1);
            await expect(doc.getOutline()).rejects.toThrow(`DjVu outline metadata exceeded ${DJVU_OUTLINE_MAX_BYTES} bytes`);
            expect(releaseOutput).toHaveBeenCalledTimes(1);
        } finally {
            doc.close();
            engine.dispose();
        }
    });
});
