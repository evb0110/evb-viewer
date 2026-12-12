import { beforeEach, describe, expect, it, vi } from 'vitest';
import { Readable } from 'node:stream';
import { createAbortError } from '@electron/utils/abort';

const mocks = vi.hoisted(() => ({ createReadStream: vi.fn() }));

vi.mock('fs', () => ({ createReadStream: mocks.createReadStream }));

const { hashFileSha256 } = await import('@electron/utils/hashFileSha256');

describe('OCR worker result hashing', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('stops hashing when cancellation arrives between streamed chunks', async () => {
        const controller = new AbortController();
        mocks.createReadStream.mockReturnValue(
            Readable.from(
                (async function* () {
                    yield Buffer.from('first');
                    controller.abort(createAbortError('cancel result hashing'));
                    yield Buffer.from('second');
                })(),
            ),
        );

        await expect(hashFileSha256('/tmp/ocr-result.pdf', controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
            message: 'cancel result hashing',
        });
    });
});
