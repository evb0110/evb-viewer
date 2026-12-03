import {spawnSync} from 'node:child_process';
import {mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, resolve} from 'node:path';
import {expect, it} from 'vitest';

it.skipIf(process.platform === 'win32')('installs the matching cached package group without probing or updating mirrors', () => {
    const root = realpathSync(mkdtempSync(resolve(tmpdir(), 'evb-apt-install-')));
    try {
        const cache = resolve(root, 'cache with spaces');
        const archive = resolve(cache, 'poppler-utils.deb');
        mkdirSync(cache);
        writeFileSync(archive, '');
        writeFileSync(resolve(cache, 'packages.txt'), 'poppler-utils\nqpdf\n');
        // Make the offline command observable without using sudo or a real apt database.
        const commands = {
            sudo: 'exec "$@"',
            timeout: 'shift; exec "$@"',
            'apt-get': 'printf "%s\\n" "$@"',
            dpkg: 'exit 99',
        };
        for (const [name, command] of Object.entries(commands)) {
            writeFileSync(resolve(root, name), `#!/bin/bash\n${command}\n`, {mode: 0o700});
        }
        const result = spawnSync('bash', ['scripts/ci/apt-install.sh', '--cache-dir', cache, 'qpdf', 'poppler-utils'], {
            encoding: 'utf8',
            env: {...process.env, PATH: `${root}${delimiter}${process.env.PATH}`},
        });

        expect(result.status, result.stderr).toBe(0);
        expect(result.stdout.trim().split('\n')).toEqual([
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
    } finally {
        rmSync(root, {force: true, recursive: true});
    }
});
