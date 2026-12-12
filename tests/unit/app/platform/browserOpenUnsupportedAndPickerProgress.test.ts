import { describe, expect, it } from 'vitest';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { isSupportedBrowserOpenFileName } from '@app/platform/browser-api/browserFileName';
import { openDocumentPaths } from '@app/platform/browser-api/browserWorkingCopyService';

describe('browser open file validation and picker selection signal', () => {
    it.each([
        ['SCAN.PDF', true],
        ['book.djvu', true],
        ['notes.docx', false],
        ['no-extension', false],
    ])('classifies %s support as %s', (fileName, expected) => {
        expect(isSupportedBrowserOpenFileName(fileName)).toBe(expected);
    });

    it('refuses unsupported files like .docx with a typed unsupported-file-type error naming the file', async () => {
        const ref = createBrowserDocumentRef('Барский1.docx', 'unsupported-docx');
        let caught: unknown;
        try {
            await openDocumentPaths([ref]);
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeInstanceOf(DocumentOpenRefusalError);
        expect(caught).toMatchObject({
            code: 'unsupported-file-type',
            fileName: 'Барский1.docx',
        });
    });
});
