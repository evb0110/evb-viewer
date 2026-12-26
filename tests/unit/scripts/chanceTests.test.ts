import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it, onTestFinished } from 'vitest';

interface IFinding {
    kind: string;
    line: number;
}

interface IChanceTestsExports {
    findChanceTests: (file: string, source: string) => IFinding[];
    findNewChanceTests: (base: string, cwd?: string) => Array<IFinding & { file: string }>;
    findRustSleepAllowlistViolations: (
        cwd?: string,
        allowlist?: Record<string, number>,
    ) => Array<{ file: string; allowed: number; actual: number; findings: IFinding[] }>;
}

const script = fileURLToPath(new URL('../../../scripts/check-chance-tests.mjs', import.meta.url));
const { findChanceTests, findNewChanceTests, findRustSleepAllowlistViolations } = (await import(
    pathToFileURL(script).href
)) as IChanceTestsExports;

const kinds = (file: string, source: string) => findChanceTests(file, source).map(({ kind }) => kind);
const inTypeScript = (line: string) => kinds('tests/unit/a.test.ts', `it('works', async () => {\n    ${line}\n});\n`);
const inRust = (line: string) => kinds('desktop/src/a/tests.rs', `#[test]\nfn works() {\n    ${line}\n}\n`);

describe('findChanceTests', () => {
    it.each([
        ['sleep', 'await new Promise((resolve) => setTimeout(resolve, 250));'],
        ['sleep', 'await page.waitForTimeout(450);'],
        ['sleep', 'await delay(1_000);'],
        ['port', "server.listen(4173, '127.0.0.1');"],
        ['temp', "const folder = join(tmpdir(), 'shared');"],
        ['temp', "writeFileSync('/tmp/shared.pdf', bytes);"],
        ['clock', 'expect(Date.now() - startedAt).toBeLessThan(500);'],
        ['clock', 'expect(saved.at).toEqual(new Date());'],
    ])('refuses a %s in TypeScript: %s', (kind, line) => {
        expect(inTypeScript(line)).toEqual([kind]);
    });

    it.each([
        ['sleep', 'std::thread::sleep(Duration::from_secs(4));'],
        ['sleep', 'tokio::time::sleep(Duration::from_millis(50)).await;'],
        ['sleep', 'smol::Timer::after(Duration::from_millis(50)).await;'],
        ['sleep', 'Timer::after(Duration::from_millis(50)).await;'],
        ['sleep', 'for case in [1, 2] {\n        std::thread::sleep(Duration::from_millis(20));\n    }'],
        ['port', 'let listener = TcpListener::bind("127.0.0.1:8080").unwrap();'],
        ['port', 'let listener = TcpListener::bind(("127.0.0.1", 8080)).unwrap();'],
        ['temp', 'let path = std::env::temp_dir().join("shared.pdf");'],
        ['clock', 'assert!(start.elapsed() < Duration::from_secs(3));'],
        ['clock', 'assert!(\n        start.elapsed().as_secs() < 5,\n        "too slow"\n    );'],
    ])('refuses a %s in Rust: %s', (kind, line) => {
        expect(inRust(line)).toEqual([kind]);
    });

    it('catches imported bare sleep() and standalone #[test] / #[gpui::test] functions in Rust', () => {
        const source = [
            'use std::thread::sleep;',
            'fn app() {',
            '    sleep(PAUSE);',
            '}',
            '#[gpui::test]',
            'fn standalone() {',
            '    sleep(PAUSE);',
            '}',
        ].join('\n');
        expect(findChanceTests('desktop/src/a.rs', source).map(({ line, kind }) => `${line}:${kind}`)).toEqual(['7:sleep']);
    });

    it.each([
        'await new Promise((resolve) => setTimeout(resolve, 0));',
        "new Promise((_, reject) => setTimeout(() => reject(new Error('late')), 2000)),",
        "server.listen(0, '127.0.0.1');",
        "const folder = mkdtempSync(join(tmpdir(), 'own-'));",
        "const folder = await mkdtemp(\n        join(tmpdir(), 'own-'),\n    );",
        "open('/tmp/never-read.pdf');",
        'expect(save({ capturedAt: Date.now() })).toBe(true);',
        'expect(Date.now() - startedAt).toBeGreaterThanOrEqual(500);',
        '// await delay(1_000);',
    ])('accepts in TypeScript: %s', (line) => {
        expect(inTypeScript(line)).toEqual([]);
    });

    it.each([
        'let listener = TcpListener::bind("127.0.0.1:0").unwrap();',
        'let path = std::env::temp_dir().join(format!("own-{}", std::process::id()));',
        'assert!(start.elapsed() >= Duration::from_millis(50));',
    ])('accepts in Rust: %s', (line) => {
        expect(inRust(line)).toEqual([]);
    });

    it('accepts a pause between two looks at a condition', () => {
        const wait = `while Instant::now() < deadline
        && !ready()
    {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }`;
        expect(inRust(wait)).toEqual([]);
        expect(inTypeScript('while (!ready()) {\n        await new Promise((resolve) => setTimeout(resolve, 25));\n    }')).toEqual([]);
    });

    it('reads only the test module of a Rust source', () => {
        const pause = '    std::thread::sleep(PAUSE);\n';
        const source = `fn app() {\n${pause}}\n\n#[cfg(test)]\nmod tests {\n    fn works() {\n    ${pause}    }\n}\n\nfn more() {\n${pause}}\n`;
        expect(findChanceTests('desktop/src/a.rs', source).map(({ line }) => line)).toEqual([8]);
    });

    it('accepts a line that says why it needs the clock', () => {
        expect(inTypeScript('// chance-ok: the system gives no event for this\n    await delay(1_000);')).toEqual([]);
        expect(inTypeScript('await delay(1_000); // chance-ok: the system gives no event')).toEqual([]);
        expect(inTypeScript('await delay(1_000); // chance-ok:')).toEqual(['sleep']);
    });
});

it('refuses only what a change adds', () => {
    const repository = mkdtempSync(path.join(tmpdir(), 'chance-tests-'));
    onTestFinished(() => removeTemporaryDirectorySync(repository));
    const git = (...args: string[]) =>
        execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.invalid', ...args], { cwd: repository, encoding: 'utf8' });
    const write = (file: string, ...lines: string[]) => {
        mkdirSync(path.dirname(path.join(repository, file)), { recursive: true });
        writeFileSync(path.join(repository, file), `${lines.join('\n')}\n`);
    };
    git('init', '--quiet');
    write('tests/old.test.ts', 'await delay(100);', 'await delay(200);');
    git('add', '.');
    git('commit', '--quiet', '-m', 'base');

    write('tests/old.test.ts', 'await delay(200);', 'await delay(300);', 'await delay(100);');
    write('tests/new.test.ts', 'await delay(400);');
    write('app/new.ts', 'await delay(500);');

    expect(findNewChanceTests('HEAD', repository).map(({ file, line }) => `${file}:${line}`)).toEqual([
        'tests/old.test.ts:2',
        'tests/new.test.ts:1',
    ]);
});

describe('findRustSleepAllowlistViolations', () => {
    it('enforces the allow-list ceiling while letting counts shrink or use chance-ok', () => {
        const root = mkdtempSync(path.join(tmpdir(), 'rust-sleep-allowlist-'));
        onTestFinished(() => removeTemporaryDirectorySync(root));
        const write = (file: string, content: string) => {
            mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
            writeFileSync(path.join(root, file), content);
        };
        const testWithSleeps = (count: number) =>
            `#[test]\nfn works() {\n${'    std::thread::sleep(Duration::from_millis(10));\n'.repeat(count)}}\n`;

        write('desktop/src/legacy_tests.rs', testWithSleeps(1));
        write('desktop/src/ok_tests.rs', '#[test]\nfn ok() {\n    std::thread::sleep(PAUSE); // chance-ok: intentional\n}\n');
        write('native/crate/src/added_tests.rs', testWithSleeps(1));

        // Existing allow-listed file may shrink (2 -> 1); unlisted file with 1 sleep fails.
        expect(
            findRustSleepAllowlistViolations(root, { 'desktop/src/legacy_tests.rs': 2 }).map(({ file, allowed, actual }) => ({
                file,
                allowed,
                actual,
            })),
        ).toEqual([{ file: 'native/crate/src/added_tests.rs', allowed: 0, actual: 1 }]);

        // Exceeding an allow-listed file's count also fails.
        write('desktop/src/legacy_tests.rs', testWithSleeps(3));
        expect(
            findRustSleepAllowlistViolations(root, {
                'desktop/src/legacy_tests.rs': 2,
                'native/crate/src/added_tests.rs': 1,
            }).map(({ file, allowed, actual }) => ({ file, allowed, actual })),
        ).toEqual([{ file: 'desktop/src/legacy_tests.rs', allowed: 2, actual: 3 }]);
    });

    it('matches the repository baseline allow-list with zero violations', () => {
        expect(findRustSleepAllowlistViolations()).toEqual([]);
    });
});
