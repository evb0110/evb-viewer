import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { describe, expect, it } from 'vitest';

describe.skipIf(process.platform === 'win32')('Nightly Mac signing continuity', () => {
    it('requires the actual signed bundle identifier and verified Stable Developer ID team', () => {
        const d = mkdtempSync(join(tmpdir(), 'evb-mac-team-pin-'));
        try {
            const release = join(d, 'release');
            mkdirSync(join(release, 'mac-arm64', 'EVB Viewer.app'), { recursive: true });
            writeFileSync(
                join(d, 'codesign'),
                '#!/bin/bash\ncase "$1" in -dv) printf "%s\\n" "$CODESIGN_METADATA" >&2;; --verify) exit "$CODESIGN_VERIFY";; *) exit 2;; esac\n',
                { mode: 0o755 },
            );
            writeFileSync(join(d, 'spctl'), '#!/bin/bash\nexit "$GATEKEEPER_ASSESS"\n', { mode: 0o755 });
            const good = 'Identifier=com.evb.viewer\nTeamIdentifier=ABCDEFGHIJ\nAuthority=Developer ID Application: Fixture\n';
            const verify = (overrides: Record<string, string> = {}) =>
                spawnSync('bash', ['scripts/release/verify-macos-signature.sh', release, '--app-only'], {
                    encoding: 'utf8',
                    env: {
                        PATH: d + delimiter + (process.env.PATH ?? ''),
                        EVB_RELEASE_CHANNEL: 'nightly',
                        MAC_EXPECT_DEVELOPER_TEAM_ID: 'ABCDEFGHIJ',
                        MAC_EXPECT_DEVELOPER_ID: 'true',
                        CODESIGN_METADATA: good,
                        CODESIGN_VERIFY: '0',
                        GATEKEEPER_ASSESS: '0',
                        ...overrides,
                    },
                });
            expect(verify().status).toBe(0);
            for (const invalid of [
                { CODESIGN_METADATA: good.replace('ABCDEFGHIJ', 'HIJKLMNOPQ') },
                { CODESIGN_METADATA: good.replace('com.evb.viewer', 'com.evb.viewer.nightly') },
                { CODESIGN_METADATA: good.replace('Developer ID Application: Fixture', 'Apple Development: Fixture') },
                { MAC_EXPECT_DEVELOPER_ID: 'false' },
                { MAC_EXPECT_DEVELOPER_TEAM_ID: '' },
                { CODESIGN_VERIFY: '1' },
                { GATEKEEPER_ASSESS: '1' },
            ]) {
                expect(verify(invalid).status).toBe(1);
            }
            expect(verify({ EVB_RELEASE_CHANNEL: 'stable', MAC_EXPECT_DEVELOPER_TEAM_ID: '' }).status).toBe(0);
        } finally {
            rmSync(d, { recursive: true, force: true });
        }
    });
});
