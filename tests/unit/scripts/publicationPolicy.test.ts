import { execFile, spawn } from 'node:child_process';
import { appendFile, cp, mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { removeTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

const execFileAsync = promisify(execFile);

interface IViolation {
    matches: string[];
    subject: string;
}

interface IPrePushWork {
    commits: string[];
    nestedTagRefs: string[];
    rejectedRefs: string[];
}

interface IPublicationPolicyModule {
    collectPrePushWork: (input: string, remoteTargets: string[], cwd?: string) => IPrePushWork;
    collectPushedRangeCommits: (beforeOid: string, headOid: string, cwd?: string) => string[];
    findPushPolicyViolations: (commits: string[], cwd?: string, work?: Partial<IPrePushWork>) => IViolation[];
    findStagedArtifactViolations: (cwd?: string) => string[];
}

const policyScript = path.resolve('scripts/check-publication-policy.mjs');
const checker = (await import(pathToFileURL(policyScript).href)) as IPublicationPolicyModule;

interface IAddedChecksModule {
    findAddedChecks: (
        entries: Array<{
            path: string;
            status: string;
        }>,
        readAddedLines: (path: string) => Map<number, string>,
        readSource: (path: string) => string,
    ) => string[];
    findStagedAddedChecks: (cwd: string) => string[];
    readCommitMetadata: (
        commits: string[],
        cwd: string,
    ) => Map<
        string,
        {
            body: string;
            committedAt: number;
            oid: string;
            parents: string[];
            subject: string;
        }
    >;
}

const addedChecks = (await import(pathToFileURL(path.resolve(process.cwd(), 'scripts/lib/added-checks.mjs')).href)) as IAddedChecksModule;

const ZERO_OID = '0'.repeat(40);
const UNREACHABLE_OID = 'f'.repeat(40);

async function runGit(cwd: string, arguments_: string[], input?: string | Buffer): Promise<string> {
    if (input === undefined) {
        const { stdout } = await execFileAsync('git', arguments_, {
            cwd,
            encoding: 'utf8',
            maxBuffer: 16 * 1024 * 1024,
        });
        return stdout.trim();
    }
    return new Promise<string>((resolveOutput, reject) => {
        const child = spawn('git', arguments_, {
            cwd,
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const stdoutChunks: Buffer[] = [];
        const stderrChunks: Buffer[] = [];
        child.stdout.on('data', (chunk: Buffer) => stdoutChunks.push(chunk));
        child.stderr.on('data', (chunk: Buffer) => stderrChunks.push(chunk));
        child.on('error', reject);
        child.on('close', (code) => {
            if (code !== 0) {
                reject(new Error(`git ${arguments_.join(' ')} failed: ${Buffer.concat(stderrChunks).toString('utf8')}`));
                return;
            }
            resolveOutput(Buffer.concat(stdoutChunks).toString('utf8').trim());
        });
        child.stdin.end(input);
    });
}

let repositoryTemplate: string | undefined;
let bareRepositoryTemplate: string | undefined;

beforeAll(async () => {
    [repositoryTemplate, bareRepositoryTemplate] = await Promise.all([
        createRepository('evb-policy-template-'),
        createRepository('evb-policy-bare-template-', ['--bare']),
    ]);
});

afterAll(async () => {
    await Promise.all(
        [repositoryTemplate, bareRepositoryTemplate].map(async (repository) => {
            if (repository) {
                await removeRepository(repository);
            }
        }),
    );
});

async function createRepository(prefix: string, extraArguments: string[] = []): Promise<string> {
    const repository = await mkdtemp(join(getAbsoluteOsTemporaryDirectory(), prefix));
    const template = extraArguments.includes('--bare') ? bareRepositoryTemplate : repositoryTemplate;
    if (template) {
        await cp(template, repository, { recursive: true });
        return repository;
    }
    await runGit(repository, ['init', '--initial-branch=main', ...extraArguments, '.']);
    await appendFile(
        join(repository, extraArguments.includes('--bare') ? 'config' : '.git/config'),
        '\n[user]\n\tname = Test User\n\temail = test@example.test\n',
    );
    return repository;
}

function getAbsoluteOsTemporaryDirectory() {
    const configuredDirectory = tmpdir();
    if (path.isAbsolute(configuredDirectory)) {
        return configuredDirectory;
    }

    if (process.platform === 'win32') {
        const systemRoot = process.env.SystemRoot;
        return join(systemRoot && path.isAbsolute(systemRoot) ? systemRoot : 'C:\\Windows', 'Temp');
    }

    return '/tmp';
}

async function removeRepository(repository: string) {
    await removeTemporaryDirectory(repository);
}

async function writeFiles(repository: string, files: Record<string, string>) {
    for (const [filePath, contents] of Object.entries(files)) {
        const absolutePath = join(repository, filePath);
        await mkdir(path.dirname(absolutePath), { recursive: true });
        await writeFile(absolutePath, contents, 'utf8');
    }
}

async function commit(repository: string, message: string, files: Record<string, string> = {}) {
    await writeFiles(repository, files);
    await runGit(repository, ['add', '--all']);
    await runGit(repository, ['commit', '--allow-empty', '-m', message]);
    const headRef = (await readFile(join(repository, '.git/HEAD'), 'utf8')).trim().slice('ref: '.length);
    return (await readFile(join(repository, '.git', headRef), 'utf8')).trim();
}

function updateLine(remoteRef: string, localOid: string, remoteOid = ZERO_OID, localRef = remoteRef) {
    return `${localRef} ${localOid} ${remoteRef} ${remoteOid}\n`;
}

function violationSubjects(violations: IViolation[]) {
    return violations.map(({ subject }) => subject);
}

async function runPolicyCli(arguments_: string[], cwd: string): Promise<number | null> {
    try {
        await execFileAsync(process.execPath, [policyScript, ...arguments_], { cwd });
        return 0;
    } catch (error) {
        const code = (error as { code?: unknown }).code;
        return typeof code === 'number' ? code : 1;
    }
}

describe('publication policy', () => {
    it.concurrent('checks every commit in a range, not only the tip', async () => {
        const repository = await createRepository('evb-attribution-repo-');
        try {
            const base = await commit(repository, 'Clean base');
            const middle = await commit(repository, 'Add harness notes', { 'docs/AGENTS.md': '# local rules\n' });
            const head = await commit(repository, 'Clean tip');

            const commits = checker.collectPushedRangeCommits(base, head, repository);

            expect(commits).toHaveLength(2);
            expect(checker.findPushPolicyViolations(commits, repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: middle,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    // Every check above is reachable only through a hook. A hook that lost its
    // invocation, or kept it in the wrong mode, disables the gate silently: the
    // commit or push simply succeeds. Assert the exact wiring per hook.
    it.each([
        ['pre-commit', '--staged'],
        ['pre-push', '--pre-push'],
        ['commit-msg', '--message-file'],
    ])('wires the %s hook to the publication check with %s', async (hook, mode) => {
        const script = await readFile(path.join(process.cwd(), '.husky', hook), 'utf8');
        const invocations = script
            .split(/\r?\n/u)
            .map((line) => line.trim())
            .filter((line) => line.includes('check-publication-policy.mjs'));

        expect(invocations).toHaveLength(1);
        expect(invocations[0]).toMatch(new RegExp(`^node scripts/check-publication-policy\\.mjs ${mode}(\\s|$)`, 'u'));
    });
});

describe('added check and flake tolerance detection', () => {
    function findAddedChecks(entries: Array<{ path: string; status: string }>, lines: string[]) {
        return addedChecks.findAddedChecks(
            entries,
            () => new Map(lines.map((line, index) => [index + 1, line])),
            () => lines.join('\n'),
        );
    }

    function findInAddedLines(filePath: string, addedLines: string[]) {
        return findAddedChecks(
            [
                {
                    path: filePath,
                    status: 'M',
                },
            ],
            addedLines,
        );
    }

    it.each([
        ['tests/unit/a.test.ts', 'await new Promise(resolve => setTimeout(resolve, 500));', 'wall-clock sleep in a test'],
        ['tests/unit/a.test.ts', 'await new Promise((resolveDelay) => setTimeout(resolveDelay, 20));', 'wall-clock sleep in a test'],
        ['tests/unit/a.test.ts', 'await new Promise<void>((resolveDelay) => setTimeout(resolveDelay, 20));', 'wall-clock sleep in a test'],
        ['tests/unit/a.test.ts', '    await sleep(250);', 'wall-clock sleep in a test'],
        ['tests/unit/a.test.ts', "it('x', {retry: 3}, async () => {", 'test retry'],
        ['tests/e2e/electron/b.e2e.test.ts', '    }, 120_000);', 'test timeout override'],
        ['tests/unit/a.test.ts', "describe('x', {retry: 0, timeout: 20_000}, () => {});", 'test timeout override'],
        ['tests/unit/a.test.ts', "it('x', {retry: {count: 0}, timeout: 20_000}, () => {});", 'test timeout override'],
        ['tests/unit/a.test.ts', "it.runIf(hasModels('eng'))('x', {timeout: 120_000}, async () => {});", 'test timeout override'],
        ['tests/unit/a.test.ts', "it.each([1, 2])('x %d', {timeout: 60_000}, async () => {});", 'test timeout override'],
        ['tests/helpers/session.ts', "throw new Error('[INFRA] session boot failed');", 'infrastructure retry marker'],
        ['vitest.shared.config.ts', '            retry: 2,', 'test retry'],
        ['vitest.shared.config.ts', '            testTimeout: 180_000,', 'test timeout raised'],
        ['.github/workflows/ci.yml', '        continue-on-error: true', 'step allowed to fail'],
        ['.github/workflows/ci.yml', '          bash scripts/release/run-with-retries.sh 3 20 "Packaging" \\', 'retried step'],
        ['.github/workflows/ci.yml', '    timeout-minutes: 90', 'job timeout changed'],
    ])('flags %s line %j as %s', (filePath, line, label) => {
        expect(findInAddedLines(filePath, [line])).toEqual([`${label}: ${filePath} (${line.trim()})`]);
    });

    it('ignores ordinary assertions, zero retries, and removed lines', () => {
        expect(
            findInAddedLines('tests/unit/a.test.ts', [
                '    expect(await run()).toBe(3);',
                '    }, 3);',
                '    await expect.poll(() => count(), {timeout: 5_000}).toBe(1);',
                "    it('tagged', {tags: ['note, timeout: 5_000']}, () => {});",
                "    it('with metadata', {meta: {timeout: 5_000}}, () => {});",
            ]),
        ).toEqual([]);
        expect(findInAddedLines('vitest.shared.config.ts', ['            retry: 0,'])).toEqual([]);
        expect(findInAddedLines('.github/workflows/ci.yml', ['        continue-on-error: false'])).toEqual([]);
        expect(
            findAddedChecks(
                [
                    {
                        path: 'tests/unit/a.test.ts',
                        status: 'D',
                    },
                ],
                ['await new Promise(resolve => setTimeout(resolve, 500));'],
            ),
        ).toEqual([]);
    });

    it.concurrent('requires a trailer for Vitest object timeouts and forced garbage collection in E2E tests', async () => {
        const repository = await createRepository('evb-anti-flake-policy-');
        const timeoutPath = 'tests/unit/timeout.test.ts';
        const gcPath = 'tests/e2e/electron/smoke/helpers.ts';
        const multilineTest = (timeout: string) =>
            [
                'it.concurrent(',
                "    'multiline test (with punctuation)',",
                '    {',
                '        retry: 0,',
                '        concurrent: true,',
                '        shuffle: false,',
                '        timeout:',
                `            ${timeout},`,
                '    },',
                '    () => {},',
                ');',
            ].join('\n');
        try {
            await commit(repository, 'Clean base', {
                [timeoutPath]: multilineTest('defaultTimeout'),
                [gcPath]: 'export const helper = true;\n',
            });
            const waits = await commit(repository, 'Add local waits', {
                'tests/e2e/electron/smoke/waits.e2e.test.ts': [
                    "it('waits for visible state (once)', async () => {",
                    '    await waitFor({timeout: 5_000});',
                    "    await page.waitForSelector('.ready', {timeout: 5_000});",
                    '    await locator.waitFor({timeout: 5_000});',
                    '    await expect.poll(() => count(), {timeout: 5_000}).toBe(1);',
                    '});',
                    "it('polls', () => expect.poll(() => count(), {timeout: 5_000}).toBe(1));",
                    'service.test("request", {timeout: 5_000}, () => {});',
                ].join('\n'),
                'tests/unit/protocol.test.ts': "expect(command).toBe('HeapProfiler.collectGarbage');\n",
            });
            const itTimeout = await commit(repository, 'Add an it timeout', {
                'tests/unit/it.test.ts': "it('slow test', {timeout: 60_000}, () => {});\n",
            });
            const testTimeout = await commit(repository, 'Add a test timeout', {
                'tests/unit/test.test.ts': "test('slow test', {timeout: 30000}, () => {});\n",
            });
            const multilineTimeout = await commit(repository, 'Change only the multiline timeout value', {
                [timeoutPath]: multilineTest('60_000'),
            });
            const sameTimeout = await commit(repository, 'Change an unrelated option', {
                [timeoutPath]: `${multilineTest('60_000')}\nvi.waitFor(run, {timeout: 500});\n`,
            });
            const multilineCurriedPath = 'tests/unit/curried.test.ts';
            const multilineCurriedBase = [
                'it.each([',
                "    ['first', 1],",
                "    ['second', 2],",
                "])('runs %s', {",
                '    retry: 0,',
                '    timeout: defaultTimeout,',
                '}, () => {});',
            ].join('\n');
            await commit(repository, 'Add multiline curried base', {
                [multilineCurriedPath]: `${multilineCurriedBase}\n`,
            });
            const multilineCurriedTimeout = await commit(repository, 'Raise multiline curried timeout', {
                [multilineCurriedPath]: `${multilineCurriedBase.replace('defaultTimeout', '60_000')}\n`,
            });
            const multilineSleep = await commit(repository, 'Add multiline typed Promise sleep', {
                'tests/unit/sleep.test.ts': [
                    'it("sleeps", async () => {',
                    '    await new Promise<void>((resolveDelay) => {',
                    '        setTimeout(resolveDelay, 20);',
                    '    });',
                    '});',
                ].join('\n'),
            });
            const forcedGc = await commit(repository, 'Force garbage collection', {
                [gcPath]: "await cdp.send('HeapProfiler.collectGarbage');\n",
            });
            const authorized = await commit(repository, 'Add authorized timeouts\n\nAdds-Checks: owner requested these timeouts', {
                'tests/unit/authorized.test.ts': [
                    "it('authorized slow test', {timeout: 60_000}, () => {});",
                    "test('authorized slow test', {timeout: 30000}, () => {});",
                ].join('\n'),
            });

            const violations = checker.findPushPolicyViolations(
                [
                    waits,
                    itTimeout,
                    testTimeout,
                    multilineTimeout,
                    sameTimeout,
                    multilineCurriedTimeout,
                    multilineSleep,
                    forcedGc,
                    authorized,
                ],
                repository,
            );
            expect(violationSubjects(violations)).toEqual([
                itTimeout,
                testTimeout,
                multilineTimeout,
                multilineCurriedTimeout,
                multilineSleep,
                forcedGc,
            ]);
            expect(violations[0]?.matches.join('\n')).toContain('test timeout override: tests/unit/it.test.ts');
            expect(violations[1]?.matches.join('\n')).toContain('test timeout override: tests/unit/test.test.ts');
            expect(violations[2]?.matches.join('\n')).toContain(`test timeout override: ${timeoutPath} (60_000,)`);
            expect(violations[3]?.matches.join('\n')).toContain(`test timeout override: ${multilineCurriedPath} (timeout: 60_000,)`);
            expect(violations[4]?.matches.join('\n')).toContain(
                'wall-clock sleep in a test: tests/unit/sleep.test.ts (setTimeout(resolveDelay, 20);)',
            );
            expect(violations[5]?.matches.join('\n')).toContain(`forced garbage collection in an E2E test: ${gcPath}`);
        } finally {
            await removeRepository(repository);
        }
    });

    describe.concurrent('infrastructure vs test files', () => {
        it.each([
            ['.github/workflows/extra.yml', 'A', [], 'new workflow or action: .github/workflows/extra.yml'],
            ['.github/actions/extra/action.yml', 'A', [], 'new workflow or action: .github/actions/extra/action.yml'],
            ['.husky/post-commit', 'A', [], 'new git hook: .husky/post-commit'],
            ['scripts/ci/extra.sh', 'A', [], 'new CI script: scripts/ci/extra.sh'],
            ['.github/workflows/ci.yml', 'M', ['  extra_job:'], 'new workflow job or trigger: .github/workflows/ci.yml (extra_job:)'],
            [
                'package.json',
                'M',
                ['    "check:extra": "node scripts/extra.mjs",'],
                'new check script: package.json ("check:extra": "node scripts/extra.mjs",)',
            ],
            [
                'vitest.config.ts',
                'M',
                ["createExtraTestProject({name: 'extra'})"],
                "new vitest project: vitest.config.ts (createExtraTestProject({name: 'extra'}))",
            ],
            [
                'oxlint-plugin-invariants.mjs',
                'M',
                ["    'no-extra': noExtraRule,"],
                "new custom lint rule: oxlint-plugin-invariants.mjs ('no-extra': noExtraRule,)",
            ],
            ['.oxlintrc.json', 'M', ['    "no-console": "error",'], 'newly enabled lint rule: .oxlintrc.json ("no-console": "error",)'],
            [
                'stylelint.config.mjs',
                'M',
                ['    stylelint.createPlugin(EXTRA_RULE, extraRule),'],
                'new Stylelint plugin: stylelint.config.mjs (stylelint.createPlugin(EXTRA_RULE, extraRule),)',
            ],
            [
                'stylelint.config.mjs',
                'M',
                ['        [EXTRA_RULE]: true,'],
                'new Stylelint rule: stylelint.config.mjs ([EXTRA_RULE]: true,)',
            ],
            [
                '.dependency-cruiser.cjs',
                'M',
                ["addZone('app', 'server');"],
                "new dependency boundary: .dependency-cruiser.cjs (addZone('app', 'server');)",
            ],
            [
                'scripts/release/policy.mjs',
                'M',
                ["            id: 'extra',"],
                "new gate policy entry: scripts/release/policy.mjs (id: 'extra',)",
            ],
        ])('flags check infrastructure addition %s (%s)', (filePath, status, lines, expected) => {
            expect(
                findAddedChecks(
                    [
                        {
                            path: filePath,
                            status,
                        },
                    ],
                    lines,
                ),
            ).toEqual([expected]);
        });

        it.each([
            {
                filePath: 'stylelint.config.mjs',
                base: [
                    'const options = {',
                    "    'font-size': ['14px'],",
                    '};',
                    'const plugins = [',
                    '    stylelint.createPlugin(EXISTING_RULE, oldImplementation),',
                    '];',
                    'export default {',
                    '    plugins,',
                    '    rules: {',
                    '        [EXISTING_RULE]: true,',
                    "        'color-hex-length': 'short',",
                    "        'selector-max-id': 0,",
                    '    },',
                    '};',
                ].join('\n'),
                edit: (source: string) =>
                    source
                        .replace("    'font-size': ['14px'],", "    'line-height': [1.5],")
                        .replace('oldImplementation', 'updatedImplementation')
                        .replace('[EXISTING_RULE]: true', '[EXISTING_RULE]: null')
                        .replace("'color-hex-length': 'short'", '"color-hex-length": "long"')
                        .replace("        'selector-max-id': 0,\n", '')
                        .replace('    rules: {', "    rules: {\n        /*\n        'commented-rule': true,\n        */")
                        .replace(
                            '    },\n};',
                            [
                                '    },',
                                '    overrides: [',
                                '        {',
                                "            files: ['**/*.vue'],",
                                '            rules: {',
                                "                'color-hex-length': null,",
                                '            },',
                                '        },',
                                '    ],',
                                '};',
                            ].join('\n'),
                        ),
                add: (source: string) =>
                    source
                        .replace('const plugins = [', 'const plugins = [\n    stylelint.createPlugin(EXTRA_RULE, extraRule),')
                        .replace('    rules: {', "    rules: {\n        'number-max-precision': 3,"),
                expectedRules: [
                    'new Stylelint plugin: stylelint.config.mjs (stylelint.createPlugin(EXTRA_RULE, extraRule),)',
                    "new Stylelint rule: stylelint.config.mjs ('number-max-precision': 3,)",
                ],
            },
        ])('distinguishes additions from edits and deletions in $filePath', async ({ filePath, base, edit, add, expectedRules }) => {
            const repository = await createRepository('evb-config-checks-');
            try {
                const source = `${base}\n`;
                await commit(repository, 'Existing config', { [filePath]: source });
                const edits = await commit(repository, 'Edit existing config', { [filePath]: edit(source) });
                const addition = add(edit(source));
                await writeFiles(repository, { [filePath]: addition });
                await runGit(repository, ['add', '--all']);
                const staged = addedChecks.findStagedAddedChecks(repository);
                expect(staged).toEqual(expectedRules);

                const unauthorized = await commit(repository, 'Add config checks');
                const authorized = await runGit(repository, [
                    'commit-tree',
                    `${unauthorized}^{tree}`,
                    '-p',
                    edits,
                    '-m',
                    'Add config checks\n\nAdds-Checks: owner asked for these rules',
                ]);
                const violations = checker.findPushPolicyViolations([edits, unauthorized, authorized], repository);
                expect(violationSubjects(violations)).toEqual([unauthorized]);
                expect(violations[0]?.matches[0]).toContain(staged.join('; '));
            } finally {
                await removeRepository(repository);
            }
        });

        it('enforces infrastructure, new Electron E2E lanes, quoted paths, and flake-tolerance rules through committed history', async () => {
            const repository = await createRepository('evb-added-checks-history-');
            try {
                const base = await commit(repository, 'Clean base', {
                    'app/index.ts': 'export const app = true;\n',
                    'tests/e2e/electron/smoke/existing.e2e.test.ts': 'export const existing = true;\n',
                });
                const cleanTest = await commit(repository, 'Add regression test in existing lane', {
                    'tests/unit/regression.test.ts': 'export const ok = true;\n',
                    'tests/e2e/electron/smoke/regression.e2e.test.ts': 'export const smokeOk = true;\n',
                });
                const newLane = await commit(repository, 'Create a brand new Electron lane', {
                    'tests/e2e/electron/brand-new/first.e2e.test.ts': 'export const lane = true;\n',
                });
                const flakyTest = await commit(repository, 'Add flaky test', {
                    'tests/unit/flaky.test.ts': 'await new Promise(resolve => setTimeout(resolve, 500));\n',
                });
                const newCiScript = await commit(repository, 'Add CI script', {
                    'scripts/ci/helper.sh': '#!/usr/bin/env bash\n',
                });
                const authorizedCiScript = await commit(
                    repository,
                    'Add authorized CI script\n\nAdds-Checks: owner asked for this helper',
                    { 'scripts/ci/authorized.sh': '#!/usr/bin/env bash\n' },
                );

                const commits = checker.collectPushedRangeCommits(base, authorizedCiScript, repository);
                const metadata = addedChecks.readCommitMetadata(commits, repository);
                expect(metadata.size).toBe(5);
                expect(metadata.get(cleanTest)?.parents).toEqual([base]);
                expect(metadata.get(authorizedCiScript)?.body).toContain('Adds-Checks: owner asked for this helper');

                const violations = checker.findPushPolicyViolations(commits, repository);
                expect(violationSubjects(violations)).toEqual([newLane, flakyTest, newCiScript]);
                expect(violations[0]?.matches.join('\n')).toContain('new Electron E2E lane: tests/e2e/electron/brand-new');
                expect(violations[1]?.matches.join('\n')).toContain('wall-clock sleep in a test: tests/unit/flaky.test.ts');
                expect(violations[2]?.matches.join('\n')).toContain('new CI script: scripts/ci/helper.sh');
            } finally {
                await removeRepository(repository);
            }
        });

        it.skipIf(process.platform === 'win32')(
            'detects flake tolerance in C-quoted filenames with tabs, emoji, and newlines, plus nightly and replaced-file lanes',
            async () => {
                const repository = await createRepository('evb-added-checks-quoted-');
                try {
                    await commit(repository, 'Clean base', {
                        'app/index.ts': 'export const app = true;\n',
                        'tests/e2e/electron/nightly/existing/existing.e2e.test.ts': 'export const existing = true;\n',
                        'tests/e2e/electron/replaced': 'placeholder file\n',
                    });
                    const emojiTabFlaky = await commit(repository, 'Add flaky test with emoji and tab', {
                        'tests/unit/emoji😀\tname.test.ts': 'await sleep(250);\n',
                    });
                    const newNightlyLane = await commit(repository, 'Add new nightly lane', {
                        'tests/e2e/electron/nightly/new-nightly/first.e2e.test.ts': 'export const ok = true;\n',
                    });
                    await runGit(repository, ['rm', '-q', 'tests/e2e/electron/replaced']);
                    const replacedFileLane = await commit(repository, 'Replace tracked file with lane directory', {
                        'tests/e2e/electron/replaced/first.e2e.test.ts': 'export const ok = true;\n',
                    });

                    // Commit a test file with a newline in its name directly into a Git tree.
                    const flakySleepPayload = ['await', 'sleep(250);\n'].join(' ');
                    const blob = await runGit(repository, ['hash-object', '-w', '--stdin'], flakySleepPayload);
                    const unitTree = await runGit(
                        repository,
                        ['hash-object', '-t', 'tree', '-w', '--stdin', '--literally'],
                        Buffer.concat([Buffer.from('100644 line\nname.test.ts\0'), Buffer.from(blob, 'hex')]),
                    );
                    const testsTree = await runGit(repository, ['mktree'], `040000 tree ${unitTree}\tunit\n`);
                    const rootTree = await runGit(repository, ['mktree'], `040000 tree ${testsTree}\ttests\n`);
                    const newlineFlaky = await runGit(repository, [
                        'commit-tree',
                        rootTree,
                        '-p',
                        replacedFileLane,
                        '-m',
                        'Add flaky test with newline in filename',
                    ]);

                    const commits = [emojiTabFlaky, newNightlyLane, replacedFileLane, newlineFlaky];
                    const violations = checker.findPushPolicyViolations(commits, repository);
                    expect(violationSubjects(violations)).toEqual(commits);
                    expect(violations[0]?.matches.join('\n')).toContain('wall-clock sleep in a test: tests/unit/emoji😀\tname.test.ts');
                    expect(violations[1]?.matches.join('\n')).toContain('new Electron E2E lane: tests/e2e/electron/nightly/new-nightly');
                    expect(violations[2]?.matches.join('\n')).toContain('new Electron E2E lane: tests/e2e/electron/replaced');
                    expect(violations[3]?.matches.join('\n')).toContain('wall-clock sleep in a test: tests/unit/line\nname.test.ts');
                } finally {
                    await removeRepository(repository);
                }
            },
        );
    });
});

describe('forbidden artifact detection in history', () => {
    it.concurrent('detects a non-ASCII path that the default quoted output would hide', async () => {
        const repository = await createRepository('evb-artifact-unicode-');
        try {
            const introducing = await commit(repository, 'Add localized harness notes', {
                'docs/тест/AGENTS.md': '# local rules\n',
                'docs/тест/overview.md': '# overview\n',
            });

            // Reproduces the evasion: git quotes the path unless asked for NUL
            // separated output, so basename matching sees `AGENTS.md"`.
            expect(await runGit(repository, ['show', '--name-only', '--format=', introducing])).toContain('\\321');

            expect(checker.findPushPolicyViolations([introducing], repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/тест/AGENTS.md'],
                    subject: introducing,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('flags the root commit of an orphan history', async () => {
        const repository = await createRepository('evb-artifact-root-');
        try {
            const root = await commit(repository, 'Initial harness setup', { '.claude/settings.json': '{}\n' });

            expect(violationSubjects(checker.findPushPolicyViolations([root], repository))).toEqual([root]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('flags an artifact introduced by the merge commit itself', async () => {
        const repository = await createRepository('evb-artifact-merge-');
        try {
            await commit(repository, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(repository, ['checkout', '-q', '-b', 'side']);
            const side = await commit(repository, 'Clean side work', { 'app/side.ts': 'export const side = 1;\n' });
            await runGit(repository, ['checkout', '-q', 'main']);
            await runGit(repository, ['merge', '--no-ff', '--no-commit', side]);
            const merge = await commit(repository, 'Merge side work');
            await writeFiles(repository, { 'docs/AGENTS.md': '# local rules\n' });
            await runGit(repository, ['add', '--all']);
            await runGit(repository, ['commit', '--amend', '--no-edit']);
            const evilMerge = await runGit(repository, ['rev-parse', 'HEAD']);

            expect(merge).not.toBe(evilMerge);
            expect(checker.findPushPolicyViolations([side, evilMerge], repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: evilMerge,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('allows a purge commit that only deletes the artifacts', async () => {
        const repository = await createRepository('evb-artifact-purge-');
        try {
            await commit(repository, 'Legacy history with harness notes', {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            await runGit(repository, ['rm', '--quiet', 'docs/AGENTS.md']);
            const purge = await commit(repository, 'Remove local harness notes');

            expect(checker.findPushPolicyViolations([purge], repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });

    // `.devkit/` is ignored working material, so entering the index at all takes a
    // forced add. The gate has to reject it deterministically anyway, and must not
    // catch similarly named product paths.
    it.concurrent('rejects a forced add of local working material', async () => {
        const repository = await createRepository('evb-artifact-devkit-');
        try {
            await commit(repository, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await writeFiles(repository, {
                '.devkit/plans/ledger.md': '# ledger\n',
                'docs/devkit-notes.md': '# notes\n',
            });
            await runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual([
                'local working directory .devkit/ at .devkit/plans/ledger.md',
            ]);
            expect(await runPolicyCli(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    // The first commit of a repository has no HEAD to diff against; `git diff
    // --cached` compares with the empty tree there, so the gate still applies.
    it.concurrent('rejects staged artifacts in a repository with no commits yet', async () => {
        const repository = await createRepository('evb-artifact-unborn-');
        try {
            await writeFiles(repository, {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            await runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual(['agent instruction file AGENTS.md at docs/AGENTS.md']);
            expect(await runPolicyCli(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('pre-push publication scope', () => {
    async function createRemoteAndWorkspace() {
        const [remote, workspace] = await Promise.all([
            createRepository('evb-push-remote-', ['--bare']),
            createRepository('evb-push-work-'),
        ]);
        await runGit(workspace, ['remote', 'add', 'origin', remote]);
        return {
            remote,
            workspace,
        };
    }

    it.concurrent('scans history the remote no longer advertises, ignoring stale tracking refs', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const root = await commit(workspace, 'Legacy harness setup', { '.codex/config.toml': 'x = 1\n' });
            const tip = await commit(workspace, 'Legacy work', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main:refs/heads/legacy']);
            await runGit(workspace, ['fetch', '--quiet', 'origin']);
            // Purge the branch on the remote without letting the client prune
            // its tracking ref, exactly as a force history rewrite leaves it.
            await runGit(remote, ['update-ref', '-d', 'refs/heads/legacy']);

            // The stale tracking ref still names the purged history.
            expect(await runGit(workspace, ['rev-parse', 'refs/remotes/origin/legacy'])).toBe(tip);

            const work = checker.collectPrePushWork(updateLine('refs/heads/resurrected', tip), [remote], workspace);

            expect(work.commits).toEqual([root, tip]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['agent harness directory .codex/ at .codex/config.toml'],
                    subject: root,
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('skips commits the remote already advertises', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const base = await commit(workspace, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            const head = await commit(workspace, 'Clean follow-up', { 'app/next.ts': 'export const next = 1;\n' });

            const work = checker.collectPrePushWork(updateLine('refs/heads/main', head, base), [remote], workspace);

            expect(work.commits).toEqual([head]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    // `--not A --not B` toggles the sense of every later revision instead of
    // repeating the exclusion, so the second advertised head came back as a
    // positive tip and dragged its already-public history into the scan.
    it.concurrent('excludes every advertised head when the remote advertises disjoint histories', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['checkout', '-q', '--orphan', 'detached-history']);
            await runGit(workspace, ['rm', '-rq', '--cached', '.']);
            // Published on an unrelated root, so it shares no ancestry with the
            // branch being pushed and can only be excluded by name.
            const publicOrphan = await commit(workspace, 'Published orphan work', { 'app/orphan.ts': 'export const orphan = 1;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main', 'detached-history']);
            await runGit(workspace, ['checkout', '-q', 'main']);
            const head = await commit(workspace, 'Clean follow-up', { 'app/next.ts': 'export const next = 1;\n' });

            const advertised = checker.collectPrePushWork(updateLine('refs/heads/feature', head), [remote], workspace);

            expect(advertised.commits).toEqual([head]);
            expect(advertised.commits).not.toContain(publicOrphan);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('fails closed when the remote advertisement cannot be read', async () => {
        const workspace = await createRepository('evb-push-noremote-');
        try {
            const head = await commit(workspace, 'Clean base');

            expect(() =>
                checker.collectPrePushWork(updateLine('refs/heads/main', head), [join(workspace, 'missing-remote.git')], workspace),
            ).toThrow(/remote ref advertisement/u);
        } finally {
            await removeRepository(workspace);
        }
    });

    it.concurrent('rejects destinations outside refs/heads and refs/tags', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const head = await commit(workspace, 'Clean base');

            const work = checker.collectPrePushWork(updateLine('refs/notes/commits', head), [remote], workspace);

            expect(work.commits).toEqual([]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['destination outside refs/heads/* and refs/tags/*'],
                    subject: 'refs/notes/commits',
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    // A tag of a tag is legal in Git but this project never publishes one, and
    // the inner objects would go unscanned. Reject it rather than walking a
    // chain that only an evasion would produce.
    it.concurrent('rejects a tag that points at another tag instead of scanning past it', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            await runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            await runGit(workspace, ['tag', '--annotate', 'inner', '-m', 'Inner tag']);
            await runGit(workspace, ['tag', '--annotate', 'outer', 'inner', '-m', 'Outer tag']);
            const outerOid = await runGit(workspace, ['rev-parse', 'refs/tags/outer']);

            const work = checker.collectPrePushWork(updateLine('refs/tags/outer', outerOid), [remote], workspace);

            expect(work.nestedTagRefs).toEqual(['refs/tags/outer']);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['tag object points at another tag; this project publishes tags of commits only'],
                    subject: 'refs/tags/outer',
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('scans an updated annotated tag and the commits it newly publishes', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            await runGit(workspace, ['tag', '--annotate', 'v1.0.0', '-m', 'Release 1.0.0']);
            await runGit(workspace, ['push', '--quiet', 'origin', 'main', 'refs/tags/v1.0.0']);
            const publishedTagOid = await runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);
            const retagged = await commit(workspace, 'Add harness notes', { 'docs/AGENTS.md': '# local rules\n' });
            await runGit(workspace, ['tag', '--annotate', '--force', 'v1.0.0', '-m', 'Release 1.0.0 rebuilt']);
            const movedTagOid = await runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);

            const work = checker.collectPrePushWork(updateLine('refs/tags/v1.0.0', movedTagOid, publishedTagOid), [remote], workspace);

            expect(work.commits).toEqual([retagged]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: retagged,
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });
});

describe('pushed range resolution for CI', () => {
    it.concurrent.each([
        ['an unreachable before SHA left by a force history rewrite', UNREACHABLE_OID],
        ['an empty before SHA', ''],
    ])('falls back to the complete head history for %s', async (_label, beforeOid) => {
        const repository = await createRepository('evb-pushed-range-rewrite-');
        try {
            const root = await commit(repository, 'Rewritten root', { 'docs/AGENTS.md': '# local rules\n' });
            const head = await commit(repository, 'Rewritten tip', { 'app/index.ts': 'export const app = true;\n' });

            expect(checker.collectPushedRangeCommits(beforeOid, head, repository)).toEqual([root, head]);
            expect(await runPolicyCli(['--pushed-range', beforeOid, head], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('scans only commits beyond origin/main when the before SHA is zero', async () => {
        const repository = await createRepository('evb-pushed-range-new-branch-');
        try {
            const main = await commit(repository, 'Published main fix', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(repository, ['update-ref', 'refs/remotes/origin/main', main]);

            expect(checker.collectPushedRangeCommits(ZERO_OID, main, repository)).toEqual([]);
            expect(await runPolicyCli(['--pushed-range', ZERO_OID, main], repository)).toBe(0);

            const head = await commit(repository, 'Add unpublished change', { 'docs/agents-overview.md': '# Agents\n' });
            expect(checker.collectPushedRangeCommits(ZERO_OID, head, repository)).toEqual([head]);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('fix chains', () => {
    const productDocPath = 'packages/viewport/README.md';

    async function repositoryWithThreeFixes(
        tail: (body: string) => Array<{
            message: string;
            files: Record<string, string>;
        }>,
    ) {
        const repository = await createRepository('evb-fix-chain-');
        let body = 'export const state = 0;\n';
        const history = [
            {
                message: 'Add viewport state',
                files: { 'app/viewport.ts': body, [productDocPath]: '# Viewport\n' },
            },
        ];
        for (const index of [1, 2, 3]) {
            body += `export const fence${index} = ${index};\n`;
            history.push({
                message: `fix(viewer): fence stale viewport write ${index}`,
                files: { 'app/viewport.ts': body, [productDocPath]: `# Viewport\n\nBehavior revision ${index}.\n` },
            });
        }
        // This check reads committed trees, not an index or working tree. One
        // import replaces repeated checkout writes and add/commit processes.
        const date = Math.floor(Date.now() / 1_000);
        const stream = [...history, ...tail(body)]
            .map(({ message, files }) =>
                [
                    'commit refs/heads/main',
                    `committer Policy Test <policy-test@example.test> ${date} +0000`,
                    `data ${Buffer.byteLength(message)}`,
                    message,
                    ...Object.entries(files).flatMap(([filePath, contents]) => [
                        `M 100644 inline ${filePath}`,
                        `data ${Buffer.byteLength(contents)}`,
                        contents,
                    ]),
                    '',
                ].join('\n'),
            )
            .join('\n');
        // Durability across a power cut is irrelevant to disposable Git history.
        await runGit(repository, ['-c', 'core.fsync=none', 'fast-import', '--quiet'], `${stream}done\n`);
        return {
            repository,
            commits: (await runGit(repository, ['log', '--format=%H', '--reverse'])).split('\n').slice(4),
        };
    }

    it.concurrent('blocks a fourth fix that grows a file fixed three times this week', async () => {
        const {
            repository,
            commits: [head],
        } = await repositoryWithThreeFixes((body) => [
            {
                message: 'fix(viewer): add one more fence',
                files: {
                    'app/viewport.ts': `${body}export const fence4 = 4;\n`,
                    'tests/unit/viewport.test.ts': 'export {};\n',
                },
            },
        ]);
        try {
            const violations = checker.findPushPolicyViolations([head!], repository);

            expect(violationSubjects(violations)).toEqual([head]);
            expect(violations[0]?.matches.join('\n')).toContain(
                'app/viewport.ts grows (+1 lines, +20 non-whitespace characters) after 3 fix commits',
            );
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('accepts a fix that shrinks the file, a revert, a non-fix change, a rejoined line, and an owner override', async () => {
        const { repository, commits } = await repositoryWithThreeFixes((body) => [
            {
                message: 'fix(viewer): delete the redundant fences',
                files: { 'app/viewport.ts': 'export const state = 0;\n' },
            },
            {
                message: 'Revert "fix(viewer): delete the redundant fences"',
                files: { 'app/viewport.ts': body },
            },
            {
                message: 'refactor(viewer): name the state',
                files: { 'app/viewport.ts': `${body}export const named = 1;\n` },
            },
            {
                message: 'fix(viewer): hold the fence for the release\n\nFix-Chain-Override: ship the fence today, redesign next week',
                files: { 'app/viewport.ts': `${body}export const named = 1;\nexport const held = 1;\n` },
            },
            {
                message: 'fix(viewer): keep the held fence beside its name',
                files: { 'app/viewport.ts': `${body}export const named = 1; export const held = 1;\n` },
            },
        ]);
        try {
            expect(checker.findPushPolicyViolations(commits, repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('fuzz corpus gitattributes protection', () => {
    it.concurrent('disables text line-ending conversion for every tracked fuzz corpus seed', async () => {
        const { stdout: listedStdout } = await execFileAsync('git', ['ls-files', '-z', 'native/*/fuzz/corpus/**'], { encoding: 'utf8' });
        const corpusFiles = listedStdout.split('\0').filter(Boolean);
        expect(corpusFiles.length).toBeGreaterThan(0);

        const checkedStdout = await runGit(process.cwd(), ['check-attr', '--stdin', '-z', 'text'], `${corpusFiles.join('\0')}\0`);

        const fields = checkedStdout.split('\0');
        const nonBinarySeeds: string[] = [];
        for (let index = 0; index + 2 < fields.length; index += 3) {
            const filePath = fields[index];
            const attribute = fields[index + 1];
            const value = fields[index + 2];
            if (attribute === 'text' && value !== 'unset') {
                nonBinarySeeds.push(`${filePath}: text=${value}`);
            }
        }
        expect(nonBinarySeeds).toEqual([]);
    });
});
