import { spawnSync } from 'node:child_process';
import { globSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

// The repository is public. Test data must not carry a developer's home
// directory or the provenance of private source documents: fixtures are named
// by the trait they exercise, and private corpus paths stay in machine-local
// config under ~/.config/evb-viewer/.

const ROOT = process.cwd();
const TEXT_EXTENSIONS = [
    'cjs',
    'css',
    'js',
    'json',
    'kt',
    'md',
    'mjs',
    'mts',
    'py',
    'rs',
    'sh',
    'toml',
    'ts',
    'tsv',
    'txt',
    'vue',
    'yaml',
    'yml',
];

// Home-directory names that are plainly placeholders. Anything else in a
// `/Users/<name>`, `/home/<name>`, or `C:\Users\<name>` path is treated as a
// real account name.
const PLACEHOLDER_HOME_NAMES = new Set([
    '[redacted',
    'a',
    'ada',
    'alice',
    'example',
    'jane',
    'reader',
    'runner',
    'runneradmin',
    'shadow',
    'someone',
    'test',
    'tester',
    'user',
    'viewer',
    'work',
]);

// Fixture manifest keys that record where a fixture came from on a private
// machine. Provenance for public-domain sources belongs in the fixture README.
const PRIVATE_PROVENANCE_KEYS = ['relativePdf', 'sourceNote', 'localPath', 'sourcePath'];

function trackedTextFiles() {
    const patterns = TEXT_EXTENSIONS.map((extension) => `*.${extension}`);
    const git = spawnSync('git', ['ls-files', '-z', '--', ...patterns], { cwd: ROOT, encoding: 'utf8' });
    if (git.status === 0) {
        return git.stdout.split('\0').filter(Boolean);
    }
    return globSync(
        TEXT_EXTENSIONS.map((extension) => `**/*.${extension}`),
        {
            cwd: ROOT,
            exclude: ['.git', '.devkit', '.nuxt', '.output', '**/node_modules', '**/target', '**/dist', '**/dist-electron'],
        },
    ).sort();
}

const files = trackedTextFiles();

function readText(file: string) {
    try {
        return readFileSync(file, 'utf8');
    } catch {
        return '';
    }
}

describe('private provenance policy', () => {
    it('keeps real home-directory account names out of tracked files', () => {
        const homePath = /(?:\/Users\/|\/home\/|[A-Za-z]:\\+Users\\+)([A-Za-z0-9._[-]+)/gu;
        const offenders: string[] = [];
        for (const file of files) {
            for (const match of readText(file).matchAll(homePath)) {
                const name = match[1]?.toLowerCase() ?? '';
                if (!PLACEHOLDER_HOME_NAMES.has(name)) {
                    offenders.push(`${file}: ${match[0]} (use a placeholder such as /Users/example)`);
                }
            }
        }
        expect(offenders).toEqual([]);
    });

    it('keeps private source provenance keys out of fixture manifests', () => {
        const keyPattern = new RegExp(`"(${PRIVATE_PROVENANCE_KEYS.join('|')})"\\s*:`, 'u');
        const offenders = files
            .filter((file) => file.endsWith('.json') && /(?:^|\/)fixtures\//u.test(file))
            .filter((file) => keyPattern.test(readText(file)));
        expect(offenders).toEqual([]);
    });
});
