import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { ANDROID_BRIDGE_METHODS } from '@contracts/androidBridge';
import { androidReleaseNames, androidVersionCode } from '@contracts/androidRelease';

const release = await import(new URL('../../../scripts/release/androidVersionCode.mjs', import.meta.url).href);

describe('Android release codes', () => {
    it.each([
        ['0.0.1', 10],
        ['v0.1.459', 104_590],
        ['v0.1.612', 106_120],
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
    it('uses the bare version in the asset names', () => {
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
    const started = { started: true };
    const samples = {
        pickDocuments: [{ multiple: true, accept: 'application/pdf', purpose: 'open' }, { files }],
        takeDocumentIntent: [{}, { files }],
        takeDocumentNotice: [{}, { notice: { kind: 'save-interrupted', name: 'book copy.pdf' } }],
        beginDocument: [{ name: 'book.pdf', mime: 'application/pdf', size: 300, purpose: 'save' }, { id: '' }],
        finishDocument: [{ id: 'doc', abort: false }, { ok: true }],
        openExternal: [{ url: 'https://example.org/' }, {}],
        markBundleHealthy: [{}, {}],
        getUpdateState: [{}, { phase: 'idle', origin: 'auto', version: null, percent: null, message: null }],
        checkUpdate: [{}, started],
        downloadUpdate: [{}, started],
        installUpdate: [{}, started],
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
});
