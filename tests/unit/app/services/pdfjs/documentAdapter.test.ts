import type {IPdfDocument} from '@app/types/pdfDocument';
import {describe, expect, it} from 'vitest';
import {isPdfDocumentOperational} from '@app/services/pdfjs/isPdfDocumentOperational';

function asPdfDocument(value: Record<string, unknown>): IPdfDocument {
    return Object.assign({} as IPdfDocument, value);
}

describe('documentAdapter', () => {
    it('returns false for destroyed documents even when transport exists', () => {
        const doc = asPdfDocument({
            destroyed: true,
            _transport: {messageHandler: {}},
        });

        expect(isPdfDocumentOperational(doc)).toBe(false);
    });

    it('returns true for live documents with usable transport', () => {
        const doc = asPdfDocument({_transport: {messageHandler: {postMessage: () => undefined}}});

        expect(isPdfDocumentOperational(doc)).toBe(true);
    });
});
