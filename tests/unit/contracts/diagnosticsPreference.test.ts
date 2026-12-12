import { describe, expect, it } from 'vitest';
import { parseClientDiagnosticsPreference } from '@contracts/diagnostics/diagnosticsPreference';

describe('client diagnostics preference', () => {
    it.each([undefined, 'enabled'])('maps %j to unknown', (value) => {
        expect(parseClientDiagnosticsPreference(value)).toBe('unknown');
    });
});
