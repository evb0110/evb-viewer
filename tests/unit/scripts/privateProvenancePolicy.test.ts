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

// Directories of committed raster crops from printed books. Each image must be
// named in the directory README together with its public-domain source or its
// synthetic origin, so copyrighted pages cannot slip in undocumented.
const RASTER_FIXTURE_DIRECTORIES = [
    'native/evb-image-codecs/tests/fixtures',
    'native/scan-cleanup/tests/fixtures/blank',
    'native/scan-cleanup/tests/fixtures/content-box',
    'native/scan-cleanup/tests/fixtures/glyphs',
    'native/scan-cleanup/tests/fixtures/leaf-edge',
    'native/scan-cleanup/tests/fixtures/pencil',
    'native/scan-cleanup/tests/fixtures/phone-form',
    'native/scan-cleanup/tests/fixtures/rescue',
    'native/scan-cleanup/tests/fixtures/split',
];
const RASTER_EXTENSIONS = ['jpeg', 'jpg', 'png'];
const LICENSE_BASIS = /public\s+domain|synthetic|generated|no\s+printed\s+matter/iu;

// Lists tracked files matching the git pathspecs, or the working tree when the
// checkout has no git metadata (source snapshots).
function trackedFiles(patterns: string[]) {
    const git = spawnSync('git', ['ls-files', '-z', '--', ...patterns.map((pattern) => `:(glob)${pattern}`)], {
        cwd: ROOT,
        encoding: 'utf8',
    });
    if (git.status === 0) {
        return git.stdout.split('\0').filter(Boolean);
    }
    return globSync(
        patterns.map((pattern) => (pattern.includes('/') ? pattern : `**/${pattern}`)),
        {
            cwd: ROOT,
            exclude: ['.git', '.devkit', '.nuxt', '.output', '**/node_modules', '**/target', '**/dist', '**/dist-electron'],
        },
    ).sort();
}

const files = trackedFiles(TEXT_EXTENSIONS.map((extension) => `**/*.${extension}`));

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

    it('documents the source and license of every committed scan raster fixture', () => {
        const rasterFiles = trackedFiles(
            RASTER_FIXTURE_DIRECTORIES.flatMap((directory) => RASTER_EXTENSIONS.map((extension) => `${directory}/*.${extension}`)),
        );
        expect(rasterFiles.length).toBeGreaterThan(0);
        const offenders: string[] = [];
        for (const directory of RASTER_FIXTURE_DIRECTORIES) {
            const readme = readText(`${directory}/README.md`);
            const images = rasterFiles.filter((file) => file.slice(0, file.lastIndexOf('/')) === directory);
            if (images.length > 0 && !LICENSE_BASIS.test(readme)) {
                offenders.push(`${directory}/README.md: state the license basis (public domain, synthetic, or no printed matter)`);
            }
            for (const image of images) {
                const name = image.slice(image.lastIndexOf('/') + 1);
                if (!readme.includes(`\`${name}\``)) {
                    offenders.push(`${image}: name it in ${directory}/README.md with its source`);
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
