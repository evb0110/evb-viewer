import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import path from 'node:path';
import {describe, expect, it} from 'vitest';

interface IAfterSignModule {
    isNonV8NativeHelper: (nativeToolsRoot: string, executable: string) => boolean;
    signOptionsForCodeFile: (
        executable: string,
        identity: string,
        nonV8NativeHelper?: boolean,
    ) => {
        entitlements?: string;
        runtime?: boolean;
    };
}

const requireScript = createRequire(import.meta.url);
const {isNonV8NativeHelper, signOptionsForCodeFile} = requireScript('../../../scripts/afterSign.cjs') as IAfterSignModule;
const nativeTools = path.resolve('EVB Viewer.app/Contents/MacOS/native-tools');

describe('macOS executable entitlements', () => {
    it.each([
        'pdf-print-dialog/darwin-arm64/bin/pdf-print-dialog',
        'pdf-print-dialog/darwin-x64/bin/pdf-print-dialog',
        'windows-job-launcher/darwin-arm64/bin/evb-windows-job-launcher',
        'windows-job-launcher/darwin-x64/bin/evb-windows-job-launcher',
    ])('uses the empty entitlement dictionary and hardened runtime for %s', (relative) => {
        const executable = path.join(nativeTools, relative);
        const options = signOptionsForCodeFile(executable, 'Developer ID', isNonV8NativeHelper(nativeTools, executable));
        const entitlements = path.resolve('build/entitlements.mac.native-helper.plist');
        expect(options).toEqual({entitlements, runtime: true});
        expect(readFileSync(entitlements, 'utf8')).toMatch(/<dict\/>/u);
    });

    it.each([
        '../EVB Viewer',
        '../../Frameworks/EVB Viewer Helper (Renderer).app/Contents/MacOS/EVB Viewer Helper (Renderer)',
        '../../Frameworks/EVB Viewer Helper.app/Contents/MacOS/EVB Viewer Helper',
        'pdf-print-dialog/darwin-arm64/lib/pdf-print-dialog',
        'windows-job-launcher/darwin-ia32/bin/evb-windows-job-launcher',
        'other/darwin-arm64/bin/pdf-print-dialog',
        'pdf-print-dialog/darwin-arm64/bin/extra/pdf-print-dialog',
    ])('preserves the V8 signing policy for %s', (relative) => {
        const executable = path.join(nativeTools, relative);
        const options = signOptionsForCodeFile(executable, 'Developer ID', isNonV8NativeHelper(nativeTools, executable));
        const entitlements = path.resolve('build/entitlements.mac.plist');
        expect(options).toEqual({entitlements, runtime: true});
        expect(readFileSync(entitlements, 'utf8')).toMatch(/<key>com\.apple\.security\.cs\.allow-jit<\/key>\s*<true\/>/u);
    });

    it('keeps the ad-hoc and shared library options', () => {
        expect(signOptionsForCodeFile('pdf-print-dialog', '-', true)).toEqual({});
        expect(signOptionsForCodeFile('libnative.dylib', 'Developer ID')).toEqual({});
    });
});
