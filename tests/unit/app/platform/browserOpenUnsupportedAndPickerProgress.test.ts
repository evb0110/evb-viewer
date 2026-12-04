import {describe, expect, it} from 'vitest';
import {DocumentOpenRefusalError} from '@contracts/documentOpenErrors';
import {createBrowserDocumentRef} from '@app/platform/browser/browserDocumentRefs';
import {isSupportedBrowserOpenFileName} from '@app/platform/browser-api/browserFileName';
import {openDocumentPaths} from '@app/platform/browser-api/browserWorkingCopyService';
import {notifyDocumentPickerSelection, onDocumentPickerSelection, type IDocumentPickerSelection} from '@app/utils/documentPickerSelection';

describe('browser open file validation and picker selection signal', () => {
    it.each([
        ['report.pdf', true],
        ['SCAN.PDF', true],
        ['book.djvu', true],
        ['book.djv', true],
        ['photo.png', true],
        ['photo.jpeg', true],
        ['scan.tiff', true],
        ['image.jp2', true],
        ['notes.docx', false],
        ['sheet.xlsx', false],
        ['readme.txt', false],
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

    it('delivers picker selections to active subscribers and stops after unsubscribe', () => {
        const seen: IDocumentPickerSelection[] = [];
        const unsubscribe = onDocumentPickerSelection((selection) => {
            seen.push(selection);
        });
        notifyDocumentPickerSelection({fileName: 'report.pdf', fileCount: 1});
        unsubscribe();
        notifyDocumentPickerSelection({fileName: 'ignored.pdf', fileCount: 1});

        expect(seen).toEqual([{fileName: 'report.pdf', fileCount: 1}]);
    });
});
