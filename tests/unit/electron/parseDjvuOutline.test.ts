import { describe, expect, it } from 'vitest';
import { decodeDjvuOutline } from '@djvu-core/djvuEngine';
import {
    buildDjvuPageComponentMap,
    DJVU_OUTLINE_MAX_BYTES,
    normalizeDjvuOutlineTree,
    resolveDjvuOutlineUrlToPageIndex,
} from '@djvu-core/djvuOutline';
import type { IDjvuOutlineRawItem } from '@djvu-core/djvuTypes';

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
                bold: false,
                italic: false,
                items: [],
            },
            {
                title: 'line\nnext\t"quoted" \\n \\folder',
                pageIndex: 0,
                items: [],
            },
        ]);
    });

    it('resolves component IDs and aliases while preserving earlier aliases and IDs', () => {
        const pageComponents = buildDjvuPageComponentMap([
            {
                id: 'p0001.djvu',
                name: 'saved.djvu',
                title: '',
                pageNumber: 1,
                size: 100,
                type: 'page',
            },
            {
                id: 'p0002.djvu',
                name: 'saved.djvu',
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
                name: 'p0002.djvu',
                title: '',
                pageNumber: 3,
                size: 100,
                type: 'page',
            },
        ]);

        expect(pageComponents).toEqual(
            new Map([
                ['p0001.djvu', 0],
                ['saved.djvu', 0],
                ['p0002.djvu', 1],
                ['nb0003.djvu', 2],
            ]),
        );
        expect(resolveDjvuOutlineUrlToPageIndex('#saved.djvu', pageComponents)).toBe(0);
        expect(resolveDjvuOutlineUrlToPageIndex('#p0002.djvu', pageComponents)).toBe(1);
        expect(resolveDjvuOutlineUrlToPageIndex('#nb0003.djvu', pageComponents)).toBe(2);
        expect(resolveDjvuOutlineUrlToPageIndex('#shared.djbz', pageComponents)).toBeNull();
        expect(resolveDjvuOutlineUrlToPageIndex('#99', pageComponents, 3)).toBeNull();
    });

    it('accepts the final component index and rejects an index equal to the page count', () => {
        const pageComponents = new Map([
            ['last.djvu', 2],
            ['past-end.djvu', 3],
        ]);

        expect(resolveDjvuOutlineUrlToPageIndex('#last.djvu', pageComponents, 3)).toBe(2);
        expect(resolveDjvuOutlineUrlToPageIndex('#past-end.djvu', pageComponents, 3)).toBeNull();
    });

    it.each(['#+1', '#12tail', '#0', '#9007199254740992', '#', 'x2'])('rejects malformed destination %s', (url) => {
        const pageComponents = new Map([['', 0]]);
        expect(resolveDjvuOutlineUrlToPageIndex(url, pageComponents)).toBeNull();
    });

    it('accepts a decimal destination on the final page', () => {
        expect(resolveDjvuOutlineUrlToPageIndex('#12', undefined, 12)).toBe(11);
    });

    it('accepts a leaf at depth 64 and rejects depth 65', () => {
        let node: IDjvuOutlineRawItem = {
            title: 'Leaf',
            url: '#3',
            children: [],
        };
        for (let depth = 1; depth < 64; depth += 1) {
            node = {
                title: `Level ${depth}`,
                url: '#1',
                children: [node],
            };
        }

        let [leaf] = normalizeDjvuOutlineTree([node], undefined, 3);
        for (let depth = 1; depth < 64; depth += 1) {
            [leaf] = leaf!.items;
        }
        expect(leaf).toMatchObject({ title: 'Leaf', pageIndex: 2, items: [] });

        const deeper = { title: 'Root', url: '#1', children: [node] };
        expect(() => normalizeDjvuOutlineTree([deeper])).toThrow('DjVu outline nesting is capped at 64');
    });

    it('accepts 10,000 flat bookmarks and rejects 10,001', () => {
        const entries = Array.from({ length: 10_000 }, (_unused, index) => ({
            title: `Entry ${index + 1}`,
            url: '#2',
            children: [],
        }));
        const outline = normalizeDjvuOutlineTree(entries, undefined, 2);
        expect(outline).toHaveLength(10_000);
        expect(outline.at(-1)).toMatchObject({ title: 'Entry 10000', pageIndex: 1 });

        const extra = { title: 'Extra entry', url: '#1', children: [] };
        expect(() => normalizeDjvuOutlineTree([...entries, extra], undefined, 2)).toThrow(
            'DjVu outline node count exceeds the supported limit',
        );
    });

    it('accepts 1,000,000 UTF-16 units across titles and rejects 1,000,001', () => {
        const first = { title: '📖'.repeat(250_000), url: '#1', children: [] };
        const second = { title: 'a'.repeat(500_000), url: '#2', children: [] };
        const outline = normalizeDjvuOutlineTree([first, second]);
        expect(outline.map(({ title }) => title.length)).toEqual([500_000, 500_000]);

        const longer = { ...second, title: `${second.title}a` };
        expect(() => normalizeDjvuOutlineTree([first, longer])).toThrow('DjVu outline text exceeds the supported limit');
    });

    it('accepts serialized outlines above 256 KiB up to 1 MiB and rejects payloads above 1 MiB', () => {
        expect(DJVU_OUTLINE_MAX_BYTES).toBe(1 * 1024 * 1024);

        // 2,000 catalogue entries (~330 KiB): above the former 256 KiB ceiling and within 1 MiB.
        const bookEntries: IDjvuOutlineRawItem[] = Array.from({ length: 2_000 }, (_unused, index) => ({
            title: `Entry ${String(index + 1).padStart(4, '0')} ${'Catalogue description '.repeat(5)}`,
            url: `#${index + 1}`,
            children: [],
        }));
        let currentPayload = new TextEncoder().encode(JSON.stringify(bookEntries));
        expect(currentPayload.byteLength).toBeGreaterThan(262_144);
        expect(currentPayload.byteLength).toBeLessThanOrEqual(DJVU_OUTLINE_MAX_BYTES);

        const bookOutline = decodeDjvuOutline(currentPayload);
        expect(bookOutline).toHaveLength(2_000);
        expect(normalizeDjvuOutlineTree(bookOutline, undefined, 2_000)).toHaveLength(2_000);

        // Exact 1 MiB ceiling is accepted.
        const prefix = '[{"title":"';
        const suffix = '","url":"#1","children":[]}]';
        const exactTitleLength = DJVU_OUTLINE_MAX_BYTES - Buffer.byteLength(prefix + suffix, 'utf8');
        currentPayload = new TextEncoder().encode(`${prefix}${'a'.repeat(exactTitleLength)}${suffix}`);
        expect(currentPayload.byteLength).toBe(DJVU_OUTLINE_MAX_BYTES);
        const exactBoundary = decodeDjvuOutline(currentPayload);
        expect(exactBoundary).toHaveLength(1);
        expect(exactBoundary[0]?.title.length).toBe(exactTitleLength);

        expect(() => decodeDjvuOutline(new Uint8Array(DJVU_OUTLINE_MAX_BYTES + 1))).toThrow(
            `DjVu outline metadata exceeded ${DJVU_OUTLINE_MAX_BYTES} bytes`,
        );
    });
});
