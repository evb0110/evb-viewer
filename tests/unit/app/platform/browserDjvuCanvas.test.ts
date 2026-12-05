import {describe, expect, it} from 'vitest';
import {toOwnedArrayBuffer} from '@app/platform/browser-api/browserDjvuCanvas';

describe('toOwnedArrayBuffer', () => {
    it('copies when the view is a window into a larger buffer', () => {
        const backing = new Uint8Array([1, 2, 3, 4, 5]);
        const view = backing.subarray(1, 4);
        const owned = toOwnedArrayBuffer(view);
        expect(owned).not.toBe(backing.buffer);
        expect([...new Uint8Array(owned)]).toEqual([2, 3, 4]);
        // The copy must be detached from the source buffer.
        backing[2] = 99;
        expect([...new Uint8Array(owned)]).toEqual([2, 3, 4]);
    });
});
