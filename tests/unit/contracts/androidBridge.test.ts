import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { ANDROID_BRIDGE_METHODS } from '@contracts/androidBridge';
import { ANDROID_NIGHTLY_SLOT_COUNT, androidNightlyVersionCode, androidReleaseNames, androidVersionCode } from '@contracts/androidRelease';

const release = await import(new URL('../../../scripts/release/androidVersionCode.mjs', import.meta.url).href);

describe('Android release codes', () => {
    it.each([
        ['0.0.1', 10],
        ['v0.1.459', 104_590],
        ['v0.1.612', 106_120],
        ['0.1.638', 106_380],
        ['0.2.0', 200_000],
        ['0.2.1', 200_010],
        ['1.0.0', 100_000_000],
        ['20.999.9999', 2_099_999_990],
    ] as const)('encodes %s identically in app and release CI', (version, expected) => {
        for (const encode of [androidVersionCode, release.androidVersionCode]) {
            expect(encode(version)).toBe(expected);
            expect(encode(version, true)).toBe(1);
        }
    });
    it.each(['0.0.0', '21.0.0', '1.1000.1', '0.0.10000', '-1.0.0', '0.01.1', '1.0.0-beta', '1.0.0\n'])('rejects %s', (version) => {
        expect(() => androidVersionCode(version)).toThrow();
        expect(() => release.androidVersionCode(version)).toThrow();
    });
    it.each([
        ['0.1.603-nightly.20260101.1', 106_021],
        ['v0.1.603-nightly.20261215.2', 106_022],
        ['0.1.603-nightly.20280229.9', 106_029],
        ['0.2.0-nightly.20280229.4', 199_994],
        ['0.2.1-nightly.20261227.1', 200_001],
        ['20.999.9999-nightly.20960229.9', 2_099_999_989],
    ] as const)('encodes %s only on the nightly channel', (version, code) => {
        expect(androidNightlyVersionCode(version)).toBe(code);
        for (const encode of [androidVersionCode, release.androidVersionCode]) {
            expect(encode(version, false, 'nightly')).toBe(code);
            expect(() => encode(version)).toThrow();
            expect(() => encode('0.1.603', false, 'nightly')).toThrow();
            expect(encode('0.0.0', true, 'nightly')).toBe(1);
            expect(encode(version, true, 'nightly')).toBe(1);
        }
    });
    it.each(['20251231.1', '20260229.2', '20260431.3', '20261215.0', '20261215.01', '20261215.10', '20261215.99', '20261215.100'])(
        'rejects invalid nightly suffix %s',
        (suffix) => {
            const version = `0.1.603-nightly.${suffix}`;
            expect(() => androidNightlyVersionCode(version)).toThrow();
            expect(() => androidReleaseNames(version)).toThrow();
        },
    );
    it('reserves exactly nine tag-derived codes between two unchanged Stable codes across dates', () => {
        const earlier = androidVersionCode('v0.1.611');
        const later = androidVersionCode('v0.1.612');
        expect(ANDROID_NIGHTLY_SLOT_COUNT).toBe(9);
        expect(release.ANDROID_NIGHTLY_SLOT_COUNT).toBe(9);
        const codes = Array.from({ length: ANDROID_NIGHTLY_SLOT_COUNT }, (_, index) =>
            androidNightlyVersionCode(`v0.1.612-nightly.${index % 2 ? '20290101' : '20281231'}.${index + 1}`),
        );
        expect([earlier, ...codes, later]).toEqual(Array.from({ length: 11 }, (_, index) => 106_110 + index));
        expect(androidNightlyVersionCode('v0.1.613-nightly.20290101.1')).toBeGreaterThan(later);
        expect(() => androidNightlyVersionCode('v0.0.1-nightly.20290101.1')).toThrow('drill code');
        expect(() => androidNightlyVersionCode('v0.1.10000-nightly.20290101.1')).toThrow('release version');
        expect(() => androidNightlyVersionCode('v21.0.0-nightly.20290101.1')).toThrow('release version');
    });
    it('uses the bare version in the asset names', () => {
        expect(androidReleaseNames('v0.1.603-nightly.20261215.2').apk).toBe('EVB-Viewer-0.1.603-nightly.20261215.2-android-arm64.apk');
        expect(() => androidReleaseNames('vv0.1.612')).toThrow();
        expect(androidReleaseNames('v0.1.612').apk).toBe('EVB-Viewer-0.1.612-android-arm64.apk');
    });
});

describe('EvbShell ABI', () => {
    const files = [{ id: 'doc', name: 'book.pdf', mime: 'application/pdf', size: 4294967296, persisted: true, modified: 12 }];
    it('accepts an opt-in temporary read receipt, never a path or retained grant', () => {
        const { input, output } = ANDROID_BRIDGE_METHODS.finishDocument;
        const request = { id: 'doc', abort: false, returnFile: true };
        const file = { ...files[0], id: '7b9c78ca-e3fd-4901-944e-9175dfbfecef', name: 'book (1).pdf', persisted: false };
        expect(v.parse(input, request)).toEqual(request);
        expect(v.parse(output, { ok: true, file })).toEqual({ ok: true, file });
        for (const changes of [{ persisted: true }, { id: 'content://downloads/document/1' }, { name: '/sdcard/book.pdf' }]) {
            expect(v.safeParse(output, { ok: true, file: { ...file, ...changes } }).success).toBe(false);
        }
    });
    it('rejects arbitrary channel input and unsolicited native response fields', () => {
        const { input, output } = ANDROID_BRIDGE_METHODS.setUpdateChannel;
        expect(v.safeParse(input, { channel: 'preview' }).success).toBe(false);
        expect(v.safeParse(input, { channel: 'nightly', url: 'http://localhost' }).success).toBe(false);
        expect(v.safeParse(output, { supported: true, channel: 'stable', buildChannel: 'unknown' }).success).toBe(false);
        expect(v.safeParse(output, { supported: true, channel: 'stable', buildChannel: 'nightly', token: 'unexpected' }).success).toBe(
            false,
        );
    });
    it('supports the pre-channel install call and bounds an explicit expected version', () => {
        const { input } = ANDROID_BRIDGE_METHODS.installUpdate;
        expect(v.parse(input, {})).toEqual({});
        for (const expectedVersion of ['', '0'.repeat(129), null, 42]) {
            expect(v.safeParse(input, { expectedVersion }).success).toBe(false);
        }
    });
    const started = { started: true };
    const key = { id: 'db794e0f-7635-4151-bf73-eea2df8b1914' };
    const samples = {
        submitEngine: [{ kind: 'images-to-pdf', options: { names: ['page.png'] }, inputs: ['7b9c78ca-e3fd-4901-944e-9175dfbfecef'] }, key],
        engineStatus: [{}, { visible: true, job: { ...key, kind: 'optimize', phase: 'complete', size: 0 }, report: { smaller: false } }],
        resumeEngine: [key, key],
        cancelEngine: [key, {}],
        acknowledgeEngine: [key, {}],
        promptEngine: [{ reason: 'thermal' }, { action: 'resume' }],
        pickDocuments: [{ multiple: true, accept: 'application/pdf', purpose: 'open' }, { files }],
        takeDocumentIntent: [{}, { files }],
        takeDocumentNotice: [{}, { notice: { kind: 'save-interrupted', name: 'book copy.pdf' } }],
        beginDocument: [{ name: 'book.pdf', mime: 'application/pdf', size: 300, purpose: 'save' }, { id: '' }],
        finishDocument: [{ id: 'doc', abort: false }, { ok: true }],
        statDocument: [
            { uri: 'content://media/external_primary/downloads/42' },
            {
                exists: true,
                witness: 'content-v2:5:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824',
                name: 'book.pdf',
            },
        ],
        openExternal: [{ url: 'https://example.org/' }, {}],
        markBundleHealthy: [{}, {}],
        getUpdateChannel: [{}, { supported: true, channel: 'stable', buildChannel: 'nightly' }],
        setUpdateChannel: [{ channel: 'nightly' }, { supported: true, channel: 'stable', buildChannel: 'stable' }],
        getUpdateState: [{}, { phase: 'idle', origin: 'auto', version: null, percent: null, message: null }],
        checkUpdate: [{}, started],
        downloadUpdate: [{}, started],
        installUpdate: [{ expectedVersion: '0.1.614-nightly.20261215.1' }, started],
        skipUpdateVersion: [{ version: '0.1.612' }, {}],
        deferUpdate: [{}, {}],
    } satisfies Record<keyof typeof ANDROID_BRIDGE_METHODS, [unknown, unknown]>;
    for (const [method, { input, output }] of Object.entries(ANDROID_BRIDGE_METHODS)) {
        it(`round-trips ${method} payloads`, () => {
            const [request, result] = new Map(Object.entries(samples)).get(method)!;
            expect(v.parse(input, JSON.parse(JSON.stringify(request)))).toEqual(request);
            expect(v.parse(output, JSON.parse(JSON.stringify(result)))).toEqual(result);
            expect(v.safeParse(input, { unexpected: true }).success).toBe(false);
            expect(v.safeParse(output, null).success).toBe(false);
        });
    }
    it('accepts direct Downloads in-place save and conflict responses', () => {
        const begin = ANDROID_BRIDGE_METHODS.beginDocument;
        const finish = ANDROID_BRIDGE_METHODS.finishDocument;
        const uri = 'content://media/external_primary/downloads/42';
        const witness = 'content-v2:5:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824';
        expect(
            v.parse(begin.input, {
                name: 'book.pdf',
                mime: 'application/pdf',
                size: 5,
                purpose: 'save-downloads',
                targetUri: uri,
                expectedWitness: witness,
            }),
        ).toEqual({
            name: 'book.pdf',
            mime: 'application/pdf',
            size: 5,
            purpose: 'save-downloads',
            targetUri: uri,
            expectedWitness: witness,
        });
        expect(v.parse(begin.output, { id: '', conflict: true })).toEqual({ id: '', conflict: true });
        expect(v.parse(begin.output, { id: 'tx-1', uri })).toEqual({ id: 'tx-1', uri });
        expect(v.parse(finish.output, { ok: true, savedUri: uri, savedName: 'book.pdf' })).toEqual({
            ok: true,
            savedUri: uri,
            savedName: 'book.pdf',
        });
        expect(
            v.safeParse(begin.input, {
                name: 'book.pdf',
                mime: 'application/pdf',
                size: 5,
                purpose: 'save-downloads',
                targetUri: 'file:///sdcard/a.pdf',
            }).success,
        ).toBe(false);
    });
});
