import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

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
const { isNonV8NativeHelper, signOptionsForCodeFile } = requireScript('../../../scripts/afterSign.cjs') as IAfterSignModule;
const nativeTools = path.resolve('EVB Viewer.app/Contents/MacOS/native-tools');

describe('macOS executable entitlements', () => {
    it('uses the empty entitlement dictionary and hardened runtime for a native helper', () => {
        const executable = path.join(nativeTools, 'pdf-print-dialog/darwin-arm64/bin/pdf-print-dialog');
        const options = signOptionsForCodeFile(executable, 'Developer ID', isNonV8NativeHelper(nativeTools, executable));
        const entitlements = path.resolve('build/entitlements.mac.native-helper.plist');
        expect(options).toEqual({ entitlements, runtime: true });
        expect(readFileSync(entitlements, 'utf8')).toMatch(/<dict\/>/u);
    });

    it('preserves the V8 signing policy for a renderer helper', () => {
        const executable = path.join(
            nativeTools,
            '../../Frameworks/EVB Viewer Helper (Renderer).app/Contents/MacOS/EVB Viewer Helper (Renderer)',
        );
        const options = signOptionsForCodeFile(executable, 'Developer ID', isNonV8NativeHelper(nativeTools, executable));
        const entitlements = path.resolve('build/entitlements.mac.plist');
        expect(options).toEqual({ entitlements, runtime: true });
        expect(readFileSync(entitlements, 'utf8')).toMatch(/<key>com\.apple\.security\.cs\.allow-jit<\/key>\s*<true\/>/u);
    });

    it('uses fast zlib compression level 1 for the temporary notarization archive', () => {
        const afterSignSource = readFileSync(path.resolve('scripts/afterSign.cjs'), 'utf8');
        expect(afterSignSource).toContain("['-c', '-k', '--keepParent', '--zlibCompressionLevel', '1', appPath, zipPath]");
    });
});
