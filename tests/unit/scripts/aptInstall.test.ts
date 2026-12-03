import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, resolve} from 'node:path';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';

const archiveName = 'poppler-utils.deb';
const packageManifest = 'poppler-utils\nqpdf\n';

function checksum(contents: string) {
    return `${createHash('sha256').update(contents).digest('hex')}  ${archiveName}\n`;
}

describe.skipIf(process.platform === 'win32')('apt archive cache', () => {
    let root: string;
    let cache: string;
    let archive: string;
    let checksums: string;

    beforeEach(() => {
        root = realpathSync(mkdtempSync(resolve(tmpdir(), 'evb-apt-install-')));
        cache = resolve(root, 'cache with spaces');
        archive = resolve(cache, archiveName);
        checksums = resolve(cache, 'checksums.sha256');
        mkdirSync(cache);
        writeFileSync(archive, 'cached payload');
        writeFileSync(checksums, checksum('cached payload'));
        writeFileSync(resolve(cache, 'packages.txt'), packageManifest);

        // Observe apt commands without touching real system sources or archives.
        const commands = {
            id: 'echo 1000',
            sudo: 'case "$1" in tee) cat >/dev/null ;; sed) : ;; *) exec "$@" ;; esac',
            sed: 'case "${*: -1}" in /etc/os-release) echo resolute ;; *) exec /usr/bin/sed "$@" ;; esac',
            timeout: 'shift; case "$1" in */apt-helper) exit 1 ;; *) exec "$@" ;; esac',
            dpkg: 'echo amd64',
            'apt-get': `
                printf '%s\\n' "$@"
                for arg in "$@"; do
                    case "$arg" in
                        Dir::Cache::archives=*) archives=\${arg#*=} ;;
                        --download-only) printf 'fresh payload' > "$archives/${archiveName}" ;;
                    esac
                done
            `,
        };
        for (const [name, command] of Object.entries(commands)) {
            writeFileSync(resolve(root, name), `#!/bin/bash\nset -eu\n${command}\n`, {mode: 0o700});
        }
    });

    afterEach(() => rmSync(root, {force: true, recursive: true}));

    function installCachedPackages() {
        const result = spawnSync('bash', ['scripts/ci/apt-install.sh', '--cache-dir', cache, 'qpdf', 'poppler-utils'], {
            encoding: 'utf8',
            env: {...process.env, PATH: `${root}${delimiter}${process.env.PATH}`, TMPDIR: root},
        });
        expect(result.status, result.stderr).toBe(0);
        return result;
    }

    it('installs the verified cached group without updating mirrors', () => {
        expect(installCachedPackages().stdout.trim().split('\n')).toEqual([
            '-o',
            expect.stringMatching(/^Dir::Etc::sourcelist=\/.*\/empty\.list$/u),
            '-o',
            expect.stringMatching(/^Dir::Etc::sourceparts=\/./u),
            'install',
            '-y',
            '--no-remove',
            '--no-install-recommends',
            'qpdf',
            'poppler-utils',
            archive,
        ]);
    });

    it.each(['corrupt payload', 'extra archive'])('refreshes a cache with %s before installing', (defect) => {
        const extraArchive = resolve(cache, 'unexpected.deb');
        if (defect === 'corrupt payload') {
            writeFileSync(archive, 'corrupt payload');
        } else {
            writeFileSync(extraArchive, 'unexpected payload');
        }

        const result = installCachedPackages();
        const args = result.stdout.trim().split('\n');
        const archiveDir = args[1]?.replace(/^Dir::Cache::archives=/u, '');
        expect(result.stderr).toContain('Cached apt archives failed verification');
        expect(args).toContain('update');
        expect(args).toContain('--download-only');
        expect(args).toContain('--no-download');
        expect(args).not.toContain(archive);
        expect(args).not.toContain(extraArchive);
        expect(archiveDir).toMatch(/^\//u);
        expect(args.filter((arg) => arg === `Dir::Cache::archives=${archiveDir}`)).toHaveLength(3);
        expect(args).toContain(`Dir::Cache::archives::partial=${archiveDir}/partial`);
        expect(existsSync(archiveDir!)).toBe(false);
        expect(existsSync(extraArchive)).toBe(false);
        expect(readFileSync(archive, 'utf8')).toBe('fresh payload');
        expect(readFileSync(checksums, 'utf8')).toBe(checksum('fresh payload'));
        expect(readFileSync(resolve(cache, 'packages.txt'), 'utf8')).toBe(packageManifest);
    });
});
