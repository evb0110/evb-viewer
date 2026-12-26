import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it, onTestFinished } from 'vitest';

interface IFinding {
    line: number;
    name: string;
}

interface ISizeLimitsExports {
    findUndocumentedSizeLimits: (file: string, source: string) => IFinding[];
    findNewUndocumentedSizeLimits: (base: string, cwd?: string) => Array<IFinding & { file: string }>;
}

const script = fileURLToPath(new URL('../../../scripts/check-size-limits.mjs', import.meta.url));
const { findUndocumentedSizeLimits, findNewUndocumentedSizeLimits } = (await import(pathToFileURL(script).href)) as ISizeLimitsExports;

describe('findUndocumentedSizeLimits', () => {
    it.each([
        ['MAX_EDGE', 'const MAX_EDGE: i64 = 4096;\n'],
        ['MAX_RECORDS', 'pub(super) const MAX_RECORDS: usize = 10_000;\n'],
        ['PDF_BYTE_CEILING', 'pub const PDF_BYTE_CEILING: u64 = 512 << 20;\n'],
        ['CAPTURE_MAX_BYTES', '// packages/contracts/capture.ts\nconst CAPTURE_MAX_BYTES: usize = 16 << 20;\n'],
        ['MAX_ITEMS', '// TODO\nconst MAX_ITEMS: usize = 256;\n'],
    ])('refuses undocumented Rust limit %s', (name, source) => {
        expect(findUndocumentedSizeLimits('desktop/src/example.rs', source).map((f) => f.name)).toEqual([name]);
    });

    it.each([
        ['MAX_UPLOAD_BYTES', 'export const MAX_UPLOAD_BYTES = 32 * 1024 * 1024;\n'],
        ['PAGE_COUNT_LIMIT', 'const PAGE_COUNT_LIMIT = 10_000;\n'],
        ['CAPTURE_MAX_EDGE_PX', 'export const CAPTURE_MAX_EDGE_PX: number = 4096;\n'],
    ])('refuses undocumented TypeScript limit %s', (name, source) => {
        expect(findUndocumentedSizeLimits('packages/contracts/example.ts', source).map((f) => f.name)).toEqual([name]);
    });

    it.each([
        '// Bounds offscreen RGBA capture memory to 256 MiB.\nconst MAX_EDGE: i64 = 8192;\n',
        '/// Caps macOS pasteboard PNG payload to 128 MiB.\n#[cfg(target_os = "macos")]\nconst MAX_PNG: usize = 128 << 20;\n',
        'const MAX_ITEMS: usize = 1024; // Bounds single IPC batch memory.\n',
        'const MAX_LABEL: &str = "not a size limit";\n',
        'const A4_WIDTH: f64 = 595.0;\n',
    ])('accepts documented or non-limit Rust declarations', (source) => {
        expect(findUndocumentedSizeLimits('desktop/src/example.rs', source)).toEqual([]);
    });

    it.each([
        '/** Bounds decoded attachment payload in worker memory. */\nexport const MAX_ATTACHMENT_BYTES = 64 * 1024 * 1024;\n',
        '// Caps single IPC chunk size to keep main thread responsive.\nconst CHUNK_LIMIT = 1024;\n',
        'export const MAX_ERROR_CODE = "too-large";\n',
        'const MAX_PATTERN = /^foo/u;\n',
    ])('accepts documented or non-limit TypeScript declarations', (source) => {
        expect(findUndocumentedSizeLimits('app/utils/example.ts', source)).toEqual([]);
    });

    it('ignores #[cfg(test)] modules in Rust files', () => {
        const source = [
            '// Bounds production cache entries in RAM.',
            'const MAX_CACHE: usize = 64;',
            '',
            '#[cfg(test)]',
            'mod tests {',
            '    const MAX_TEST_ROWS: usize = 10;',
            '}',
            '',
        ].join('\n');
        expect(findUndocumentedSizeLimits('desktop/src/example.rs', source)).toEqual([]);
    });
});

it('checks only newly added or changed limit constants against the base revision', () => {
    const repository = mkdtempSync(path.join(tmpdir(), 'size-limits-'));
    onTestFinished(() => removeTemporaryDirectorySync(repository));
    const git = (...args: string[]) =>
        execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.invalid', ...args], { cwd: repository, encoding: 'utf8' });
    const write = (file: string, ...lines: string[]) => {
        mkdirSync(path.dirname(path.join(repository, file)), { recursive: true });
        writeFileSync(path.join(repository, file), `${lines.join('\n')}\n`);
    };
    git('init', '--quiet');
    write('desktop/src/existing.rs', 'const MAX_OLD: usize = 100;', 'const MAX_MOVED: usize = 200;');
    git('add', '.');
    git('commit', '--quiet', '-m', 'base');

    write(
        'desktop/src/existing.rs',
        'const MAX_MOVED: usize = 200;',
        'const MAX_OLD: usize = 100;',
        'const MAX_ADDED_BAD: usize = 512;',
        '// Bounds worker scratch disk usage per job.',
        'const MAX_ADDED_GOOD: usize = 1024;',
    );
    write('packages/contracts/newLimit.ts', 'export const MAX_IPC_BYTES = 1024;');
    write('tests/unit/newLimit.test.ts', 'const MAX_TEST_ONLY = 10;');

    expect(findNewUndocumentedSizeLimits('HEAD', repository).map(({ file, line, name }) => `${file}:${line}:${name}`)).toEqual([
        'desktop/src/existing.rs:3:MAX_ADDED_BAD',
        'packages/contracts/newLimit.ts:1:MAX_IPC_BYTES',
    ]);
});
