import { PDFDocument } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import { A4_PORTRAIT_PAGE_SIZE, buildBlankPdf } from '@pdf-core/blankPdf';
import { isWhiteboardDocument, whiteboardBaseName } from '@pdf-core/whiteboard';

describe('buildBlankPdf', () => {
    it('writes blank A4 pages whose cross-reference table needs no repair', async () => {
        const bytes = buildBlankPdf(3);
        const text = new TextDecoder('latin1').decode(bytes);
        const xrefOffset = Number(/startxref\n(\d+)\n%%EOF\n$/u.exec(text)?.[1]);
        expect(text.slice(xrefOffset, xrefOffset + 4)).toBe('xref');
        for (const match of text.matchAll(/^(\d{10}) 00000 n $/gmu)) {
            expect(text.slice(Number(match[1])).match(/^\d+ 0 obj/u)).not.toBeNull();
        }

        const document = await PDFDocument.load(bytes, { throwOnInvalidObject: true });
        expect(document.getPageCount()).toBe(3);
        expect(document.getPage(0).getSize()).toEqual(A4_PORTRAIT_PAGE_SIZE);
    });

    it('refuses a document without pages', () => {
        expect(() => buildBlankPdf(0)).toThrow(RangeError);
    });
});

describe('whiteboard documents', () => {
    const name = `${whiteboardBaseName(new Date(2026, 11, 20, 9, 5))}.pdf`;

    it('names whiteboards by their local creation minute', () => {
        expect(name).toBe('Whiteboard 2026-12-20 09.05.pdf');
    });

    it('recognizes a whiteboard by its name and its place', () => {
        expect(isWhiteboardDocument({ originalPath: `/data/Whiteboards/${name}`, fileName: name })).toBe(true);
        expect(isWhiteboardDocument({ originalPath: `C:\\Data\\Whiteboards\\${name}`, fileName: name })).toBe(true);
        expect(isWhiteboardDocument({ originalPath: `browser://documents/abc/${name}`, fileName: name })).toBe(true);
        const second = 'Whiteboard 2026-12-20 09.05 (2).pdf';
        expect(isWhiteboardDocument({ originalPath: `/data/Whiteboards/${second}`, fileName: second })).toBe(true);
    });

    it('treats a saved-elsewhere copy or a renamed whiteboard as an ordinary PDF', () => {
        expect(isWhiteboardDocument({ originalPath: `/Users/example/Desktop/${name}`, fileName: name })).toBe(false);
        expect(isWhiteboardDocument({ originalPath: '/data/Whiteboards/Lecture.pdf', fileName: 'Lecture.pdf' })).toBe(false);
        expect(isWhiteboardDocument({ originalPath: null, fileName: name })).toBe(false);
    });
});
