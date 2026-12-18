import { describe, expect, it } from 'vitest';
import { parseBrowserSearchWorkerRequest } from '@app/platform/browser-api/browserSearchWorker.types';

describe('browser worker request parsers', () => {
    it('parses and rejects browser search worker requests', () => {
        const request = {
            id: 1,
            type: 'matchPageText',
            payload: {
                text: 'alpha beta',
                query: 'beta',
                options: {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                maxMatches: 2,
            },
        };
        expect(parseBrowserSearchWorkerRequest(request)).toEqual(request);

        expect(
            parseBrowserSearchWorkerRequest({
                ...request,
                payload: {
                    ...request.payload,
                    maxMatches: 0,
                },
            }),
        ).toBeNull();
        // The worker opens no documents.
        expect(
            parseBrowserSearchWorkerRequest({
                id: 3,
                type: 'streamDocumentText',
                payload: { pdfPath: '/tmp/stream.pdf' },
            }),
        ).toBeNull();
    });
});
