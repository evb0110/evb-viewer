import { execFile } from 'node:child_process';
import { join, resolve } from 'node:path';
import { promisify } from 'node:util';
import { describe, expect, it } from 'vitest';
import { scrubPackageDiagnostics } from '../../../scripts/release/rehearsal/nativeDrill';

const run = promisify(execFile);
const scripts = resolve('scripts/release/rehearsal');

describe('private release rehearsal', () => {
    it('refuses local builds through the hosted drill entry point', async () => {
        await expect(
            run(process.execPath, ['--import', 'tsx', join(scripts, 'nativeDrill.ts')], {
                env: { ...process.env, GITHUB_REF_PROTECTED: 'false' },
                timeout: 10000,
            }),
        ).rejects.toThrow(/requires a protected release run on a hosted runner/u);
    }, 15000);

    it('scrubs signing secrets while keeping package rejection reasons visible', () => {
        const fakePfx = 'A'.repeat(72);
        const scrubbed = scrubPackageDiagnostics(
            `Error: Missing bundled DLL dependency "gdiplus.dll" for evb-viewer-next.exe\nsigntool /p super-secret-pw WIN_CSC_LINK=${fakePfx}`,
            ['super-secret-pw', fakePfx],
        );
        expect(scrubbed).toContain('Missing bundled DLL dependency "gdiplus.dll"');
        expect(scrubbed).not.toContain('super-secret-pw');
        expect(scrubbed).not.toContain(fakePfx);
        expect(scrubbed).toContain('[REDACTED]');
    });
});
