import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import { ANDROID_BRIDGE_METHODS } from '@contracts/androidBridge';

describe('Android update status contract', () => {
    const validStatus = {
        phase: 'downloading',
        origin: 'manual',
        version: '2.0.0',
        percent: 50,
        message: null,
    } as const;

    it('rejects non-Android update reasons and out-of-range status payloads', () => {
        expect(v.safeParse(ANDROID_BRIDGE_METHODS.getUpdateState.output, validStatus).success).toBe(true);
        expect(
            v.safeParse(ANDROID_BRIDGE_METHODS.getUpdateState.output, {
                ...validStatus,
                phase: 'error',
                percent: null,
                reason: 'install-not-confirmed',
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(ANDROID_BRIDGE_METHODS.getUpdateState.output, {
                ...validStatus,
                percent: 101,
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(ANDROID_BRIDGE_METHODS.getUpdateState.output, {
                ...validStatus,
                reason: 'arbitrary English',
            }).success,
        ).toBe(false);
        expect(
            v.safeParse(ANDROID_BRIDGE_METHODS.getUpdateState.output, {
                ...validStatus,
                phase: 'future',
            }).success,
        ).toBe(false);
    });
});
