import { describe, expect, it } from 'vitest';
import { getCliErrorMessage } from '../../../scripts/lib/cli-error.mjs';

describe('getCliErrorMessage', () => {
    it('names the transport cause behind a bare fetch failure', () => {
        const reset = Object.assign(new Error('read ECONNRESET'), { code: 'ECONNRESET' });
        const fetchError = new TypeError('fetch failed', { cause: reset });
        const upload = new Error(`Yandex PUT _nuxt/app.js: ${getCliErrorMessage(fetchError)}`, { cause: fetchError });

        expect(getCliErrorMessage(fetchError)).toBe('fetch failed (cause: ECONNRESET read ECONNRESET)');
        expect(getCliErrorMessage(upload)).toBe('Yandex PUT _nuxt/app.js: fetch failed (cause: ECONNRESET read ECONNRESET)');
    });

    it('keeps plain messages and non-errors unchanged', () => {
        expect(getCliErrorMessage(new Error('HTTP 503'))).toBe('HTTP 503');
        expect(getCliErrorMessage('stopped')).toBe('stopped');
    });
});
