import { describe, expect, it } from 'vitest';
import {
    compareSemverTags,
    isNightlyVersion,
    isPrivateDrillVersion,
    isReleaseTagForChannel,
    parseNightlyTag,
    parseReleaseChannel,
} from '@contracts/releaseChannels.mjs';

describe('release channels', () => {
    it('accepts only explicit stable or nightly channels', () => {
        expect(parseReleaseChannel('stable')).toBe('stable');
        expect(parseReleaseChannel('nightly')).toBe('nightly');
        for (const other of [undefined, null, '', 'prod', 'Nightly', 'nightly ', ['stable', 'nightly']]) {
            expect(() => parseReleaseChannel(other)).toThrow('channel');
        }
    });

    it.each([
        'v01.0.0',
        'v1.00.0',
        'v1.0.01',
        '1.0.0',
        'v1.0.0-',
        'v1.0.0+123',
        'v1.0.0-rc.5',
        'v0.1.2-nightly.20251231.1',
        'v0.1.2-nightly.20260001.1',
        'v0.1.2-nightly.20260229.1',
        'v0.1.2-nightly.20260431.1',
        'v0.1.2-nightly.20261000.1',
        'v0.1.2-nightly.21000229.1',
        'v0.1.2-nightly.20261301.1',
        'v0.1.2-nightly.20261215.0',
        'v0.1.2-nightly.20261215.01',
        'v0.1.2-nightly.20261215.100',
        'v0.1.2-nightly.20261215.1+dev',
        'v0.1.2-nightly.20261215.1\n',
    ])('rejects non-distributable tag %s in both channels', (tag) => {
        expect(isReleaseTagForChannel(tag, 'stable')).toBe(false);
        expect(isReleaseTagForChannel(tag, 'nightly')).toBe(false);
        expect(() => compareSemverTags(tag, 'v1.0.0')).toThrow();
    });

    it('validates UTC calendar dates, inclusive bounds and bare versions', () => {
        expect(parseNightlyTag('v0.1.2-nightly.20260101.1')).toEqual({ baseVersion: '0.1.2', date: '20260101', sequence: 1 });
        expect(parseNightlyTag('v0.1.2-nightly.20280229.99')).toEqual({ baseVersion: '0.1.2', date: '20280229', sequence: 99 });
        expect(isNightlyVersion('0.1.2-nightly.20280229.99')).toBe(true);
        expect(isNightlyVersion('v0.1.2-nightly.20280229.99')).toBe(false);
        expect(isNightlyVersion('0.0.0-nightly.drill.54')).toBe(false);
    });

    it('keeps each drill restricted to its own channel and mode', () => {
        for (const [channel, live, drill] of [
            ['stable', 'v0.1.601', 'v0.0.0-drill.33'],
            ['nightly', 'v0.1.602-nightly.20261215.1', 'v0.0.0-nightly.drill.33'],
        ]) {
            const other = channel === 'stable' ? 'nightly' : 'stable';
            expect(isReleaseTagForChannel(drill, channel, true)).toBe(true);
            expect(isReleaseTagForChannel(drill, other, true)).toBe(false);
            expect(isReleaseTagForChannel(drill, channel)).toBe(false);
            expect(isReleaseTagForChannel(live, channel, true)).toBe(false);
            expect(isReleaseTagForChannel(live, channel)).toBe(true);
            expect(isReleaseTagForChannel(live, other)).toBe(false);
            expect(isReleaseTagForChannel(live, 'preview')).toBe(false);
        }
    });

    it('reserves drill versions above every release line, within the limits of a Windows version', () => {
        for (const version of ['999.0.1', '999.0.65535']) {
            expect(isPrivateDrillVersion(version)).toBe(true);
            expect(compareSemverTags(`v${version}`, 'v0.2.0')).toBeGreaterThan(0);
        }
        for (const version of [
            '0.1.638',
            '0.2.0',
            '0.2.1',
            '999.0.0',
            '999.0.01',
            '999.0.65536',
            '999.1.1',
            '999.0.1-nightly.20261226.1',
            null,
        ]) {
            expect(isPrivateDrillVersion(version), String(version)).toBe(false);
        }
    });

    it('orders the base version first, nightly date and numeric sequence next, and stable last', () => {
        const tags = [
            'v0.1.602',
            'v0.1.603-nightly.20261215.2',
            'v0.1.603-nightly.20261215.10',
            'v0.1.603-nightly.20261216.1',
            'v0.1.603',
            'v0.1.638-nightly.20261225.1',
            'v0.2.0-nightly.20260101.1',
            'v0.2.0',
            'v0.2.1-nightly.20261226.1',
            'v0.2.1',
            'v0.10.0',
            'v1.0.0',
            'v1.0.9007199254740992',
            'v1.0.9007199254740993',
        ];
        expect([...tags].reverse().sort(compareSemverTags)).toEqual(tags);
        for (const tag of tags) {
            expect(compareSemverTags(tag, tag)).toBe(0);
        }
    });
});
