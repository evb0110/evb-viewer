import { createPdfCombineProgressHandler } from '@evb/scan-cleanup/core/createPdfCombineProgressHandler';
import { describe, expect, it, vi } from 'vitest';

describe('createPdfCombineProgressHandler', () => {
    it('parses chunked NDJSON progress frames using the shared combine progress contract', () => {
        const processedCalls: Array<[number, number]> = [];
        const malformedLines: string[] = [];
        const onStdout = createPdfCombineProgressHandler(
            4,
            (processed, total) => processedCalls.push([processed, total]),
            (line) => malformedLines.push(line),
        );

        onStdout('{"type":"progress","processed":1,"total":4,"percent":25,');
        onStdout('"elapsedMs":12,"estimatedRemainingMs":36}\r\n\n');
        onStdout('{"type":"progress","processed":4,"total":4,"percent":100,"elapsedMs":40}\n');

        expect(processedCalls).toEqual([
            [1, 4],
            [4, 4],
        ]);
        expect(malformedLines).toEqual([]);
    });

    it('reports invalid JSON and schema-invalid payloads to onMalformedLine without calling onProcessed', () => {
        const onProcessed = vi.fn();
        const malformedLines: string[] = [];
        const onStdout = createPdfCombineProgressHandler(4, onProcessed, (line) => malformedLines.push(line));

        const badLines = [
            '{not-json',
            'null',
            '{"processed":1,"total":4}',
            '{"type":"other","processed":1,"total":4,"percent":25,"elapsedMs":1}',
            '{"type":"progress","processed":-1,"total":4,"percent":0,"elapsedMs":1}',
            '{"type":"progress","processed":1,"total":4,"percent":101,"elapsedMs":1}',
            '{"type":"progress","processed":1,"total":4,"percent":25,"elapsedMs":-5}',
        ];
        onStdout(`${badLines.join('\n')}\n`);

        expect(onProcessed).not.toHaveBeenCalled();
        expect(malformedLines).toEqual(badLines);
    });
});
