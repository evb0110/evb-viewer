import {spawnSync} from 'node:child_process';
import {appendFileSync, cpSync, mkdtempSync, readFileSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import path, {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterAll, beforeAll, describe, expect, it, vi} from 'vitest';
import {removeTemporaryDirectory} from '@tests/helpers/removeTemporaryDirectory';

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
    main: (arguments_?: string[], cwd?: string) => void;
    parseDiffTreeRecords: (
        output: string,
        requestedCommits: string[],
    ) => Array<{
        commit: string;
        paths: string[];
    }>;
}

const checker = (await import(
    pathToFileURL(path.resolve(process.cwd(), 'scripts/check-publication-policy.mjs')).href
)) as IPublicationPolicyModule;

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

function runGit(cwd: string, arguments_: string[], input?: string | Buffer) {
    const result = spawnSync('git', arguments_, {
        cwd,
        encoding: 'utf8',
        input,
    });
    if (result.status !== 0) {
        throw new Error(`git ${arguments_.join(' ')} failed: ${result.stderr}`);
    }
    return result.stdout.trim();
}

let repositoryTemplate: string | undefined;
let bareRepositoryTemplate: string | undefined;

beforeAll(() => {
    repositoryTemplate = createRepository('evb-policy-template-');
    bareRepositoryTemplate = createRepository('evb-policy-bare-template-', ['--bare']);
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

function createRepository(prefix: string, extraArguments: string[] = []) {
    const repository = mkdtempSync(join(getAbsoluteOsTemporaryDirectory(), prefix));
    const template = extraArguments.includes('--bare') ? bareRepositoryTemplate : repositoryTemplate;
    if (template) {
        cpSync(template, repository, {recursive: true});
        return repository;
    }
    runGit(repository, ['init', '--initial-branch=main', ...extraArguments, '.']);
    appendFileSync(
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
        await mkdir(path.dirname(absolutePath), {recursive: true});
        await writeFile(absolutePath, contents, 'utf8');
    }
}

async function commit(repository: string, message: string, files: Record<string, string> = {}) {
    await writeFiles(repository, files);
    runGit(repository, ['add', '--all']);
    runGit(repository, ['commit', '--allow-empty', '-m', message]);
    const headRef = readFileSync(join(repository, '.git/HEAD'), 'utf8').trim().slice('ref: '.length);
    return readFileSync(join(repository, '.git', headRef), 'utf8').trim();
}

function updateLine(remoteRef: string, localOid: string, remoteOid = ZERO_OID, localRef = remoteRef) {
    return `${localRef} ${localOid} ${remoteRef} ${remoteOid}\n`;
}

function violationSubjects(violations: IViolation[]) {
    return violations.map(({subject}) => subject);
}

function runMain(arguments_: string[], cwd?: string) {
    const originalExitCode = process.exitCode;
    process.exitCode = undefined;
    try {
        checker.main(arguments_, cwd);
        return process.exitCode;
    } finally {
        process.exitCode = originalExitCode;
    }
}

function repositoryState(repository: string) {
    return [
        runGit(repository, ['rev-parse', '--is-inside-work-tree', '--is-bare-repository', 'HEAD']),
        runGit(repository, ['status', '--porcelain=v1', '--branch']),
    ];
}

function isWithinDirectory(directory: string, candidate: string) {
    const relativePath = path.relative(directory, candidate);
    return relativePath === '' || (!relativePath.startsWith('..') && !path.isAbsolute(relativePath));
}

describe('publication policy', () => {
    it('checks every commit in a range, not only the tip', async () => {
        const repository = createRepository('evb-attribution-repo-');
        try {
            const base = await commit(repository, 'Clean base');
            const middle = await commit(repository, 'Add harness notes', {'docs/AGENTS.md': '# local rules\n'});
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

    it('keeps primary and linked worktrees intact when creating VCS fixtures', async () => {
        const originalCwd = process.cwd();
        const originalTmpdir = process.env.TMPDIR;
        const fixtureDirectory = await mkdtemp(join(getAbsoluteOsTemporaryDirectory(), 'evb-attribution-worktrees-'));
        const primary = join(fixtureDirectory, 'primary');
        const linked = join(fixtureDirectory, 'linked');
        let primaryFixture: string | undefined;
        let linkedFixture: string | undefined;

        try {
            await mkdir(primary);
            runGit(fixtureDirectory, ['init', '--initial-branch=main', primary]);
            appendFileSync(join(primary, '.git/config'), '\n[user]\n\tname = Test User\n\temail = test@example.test\n');
            await writeFiles(primary, {'README.md': 'fixture host\n'});
            runGit(primary, ['add', '--all']);
            runGit(primary, ['commit', '--message', 'Create fixture host']);
            runGit(primary, ['worktree', 'add', linked, 'HEAD']);

            const primaryState = repositoryState(primary);
            const linkedState = repositoryState(linked);
            process.env.TMPDIR = '.';

            // Keep cwd changes synchronous: a test deadline must never let
            // the next hook-wiring case observe a fixture's working directory.
            process.chdir(primary);
            primaryFixture = createRepository('evb-attribution-primary-');
            process.chdir(linked);
            linkedFixture = createRepository('evb-attribution-linked-');

            expect(path.isAbsolute(primaryFixture)).toBe(true);
            expect(path.isAbsolute(linkedFixture)).toBe(true);
            expect(isWithinDirectory(primary, primaryFixture)).toBe(false);
            expect(isWithinDirectory(linked, linkedFixture)).toBe(false);
            expect(repositoryState(primary)).toEqual(primaryState);
            expect(repositoryState(linked)).toEqual(linkedState);
        } finally {
            if (originalTmpdir === undefined) {
                delete process.env.TMPDIR;
            } else {
                process.env.TMPDIR = originalTmpdir;
            }
            process.chdir(originalCwd);
            if (primaryFixture) {
                await removeRepository(primaryFixture);
            }
            if (linkedFixture) {
                await removeRepository(linkedFixture);
            }
            await removeTemporaryDirectory(fixtureDirectory);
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
    function findAddedChecks(entries: Array<{path: string; status: string}>, lines: string[]) {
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
        ['tests/unit/a.test.ts', '    await sleep(250);', 'wall-clock sleep in a test'],
        ['tests/unit/a.test.ts', "it('x', {retry: 3}, async () => {", 'test retry'],
        ['tests/e2e/electron/b.e2e.test.ts', '    }, 120_000);', 'test timeout override'],
        ['tests/unit/a.test.ts', "describe('x', {retry: 0, timeout: 20_000}, () => {});", 'test timeout override'],
        ['tests/unit/a.test.ts', "it('x', {retry: {count: 0}, timeout: 20_000}, () => {});", 'test timeout override'],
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

    it('requires a trailer for Vitest object timeouts and forced garbage collection in E2E tests', async () => {
        const repository = createRepository('evb-anti-flake-policy-');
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
                [waits, itTimeout, testTimeout, multilineTimeout, sameTimeout, forcedGc, authorized],
                repository,
            );
            expect(violationSubjects(violations)).toEqual([itTimeout, testTimeout, multilineTimeout, forcedGc]);
            expect(violations[0]?.matches.join('\n')).toContain('test timeout override: tests/unit/it.test.ts');
            expect(violations[1]?.matches.join('\n')).toContain('test timeout override: tests/unit/test.test.ts');
            expect(violations[2]?.matches.join('\n')).toContain(`test timeout override: ${timeoutPath} (60_000,)`);
            expect(violations[3]?.matches.join('\n')).toContain(`forced garbage collection in an E2E test: ${gcPath}`);
        } finally {
            await removeRepository(repository);
        }
    });

    describe('infrastructure vs test files', () => {
        it('allows new test files and native tests without a trailer when they add no flake tolerance', () => {
            expect(
                findAddedChecks(
                    [
                        {
                            path: 'tests/unit/newBehavior.test.ts',
                            status: 'A',
                        },
                        {
                            path: 'tests/e2e/electron/smoke/regression.e2e.test.ts',
                            status: 'A',
                        },
                        {
                            path: 'native/pdf-page-ops/tests/regression.rs',
                            status: 'A',
                        },
                    ],
                    ["it('keeps notes', async () => {", '    expect(await readNotes()).toHaveLength(1);', '});'],
                ),
            ).toEqual([]);
        });

        it('still flags flake tolerance inside newly added test files', () => {
            expect(
                findAddedChecks(
                    [
                        {
                            path: 'tests/unit/flaky.test.ts',
                            status: 'A',
                        },
                    ],
                    ["it('keeps notes', async () => {", '    await sleep(250);', '}, 120_000);'],
                ),
            ).toEqual([
                'wall-clock sleep in a test: tests/unit/flaky.test.ts (await sleep(250);)',
                'test timeout override: tests/unit/flaky.test.ts (}, 120_000);)',
            ]);
        });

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
            {
                filePath: '.dependency-cruiser.cjs',
                base: [
                    'const boundaryRules = [];',
                    'const options = {',
                    "    name: 'old-options',",
                    '};',
                    "addZone('app', 'electron');",
                    'module.exports = {',
                    '    forbidden: [',
                    '        ...boundaryRules,',
                    "        {name: 'old-boundary', severity: 'warn'},",
                    '    ],',
                    '    options,',
                    '};',
                ].join('\n'),
                edit: (source: string) =>
                    source
                        .replace("name: 'old-options'", "name: 'new-options'")
                        .replace("severity: 'warn'", "severity: 'error'")
                        .replace("addZone('app', 'electron');\n", "// addZone('app', 'electron');\n"),
                add: (source: string) =>
                    source
                        .replace('module.exports = {', "addZone('app', 'server');\nmodule.exports = {")
                        .replace(
                            '        ...boundaryRules,',
                            "        ...boundaryRules,\n        {name: 'new-boundary', severity: 'error'},",
                        ),
                expectedRules: [
                    "new dependency boundary: .dependency-cruiser.cjs (addZone('app', 'server');)",
                    "new dependency boundary: .dependency-cruiser.cjs ({name: 'new-boundary', severity: 'error'},)",
                ],
            },
        ])('distinguishes additions from edits and deletions in $filePath', async ({filePath, base, edit, add, expectedRules}) => {
            const repository = createRepository('evb-config-checks-');
            try {
                const source = `${base}\n`;
                await commit(repository, 'Existing config', {[filePath]: source});
                const edits = await commit(repository, 'Edit existing config', {[filePath]: edit(source)});
                const addition = add(edit(source));
                await writeFiles(repository, {[filePath]: addition});
                runGit(repository, ['add', '--all']);
                const staged = addedChecks.findStagedAddedChecks(repository);
                expect(staged).toEqual(expectedRules);

                const unauthorized = await commit(repository, 'Add config checks');
                const authorized = runGit(repository, [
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
            const repository = createRepository('evb-added-checks-history-');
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
                    {'scripts/ci/authorized.sh': '#!/usr/bin/env bash\n'},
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
                const repository = createRepository('evb-added-checks-quoted-');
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
                    runGit(repository, ['rm', '-q', 'tests/e2e/electron/replaced']);
                    const replacedFileLane = await commit(repository, 'Replace tracked file with lane directory', {
                        'tests/e2e/electron/replaced/first.e2e.test.ts': 'export const ok = true;\n',
                    });

                    // Commit a test file with a newline in its name directly into a Git tree.
                    const blob = runGit(repository, ['hash-object', '-w', '--stdin'], 'await sleep(250);\n');
                    const unitTree = runGit(
                        repository,
                        ['hash-object', '-t', 'tree', '-w', '--stdin', '--literally'],
                        Buffer.concat([Buffer.from('100644 line\nname.test.ts\0'), Buffer.from(blob, 'hex')]),
                    );
                    const testsTree = runGit(repository, ['mktree'], `040000 tree ${unitTree}\tunit\n`);
                    const rootTree = runGit(repository, ['mktree'], `040000 tree ${testsTree}\ttests\n`);
                    const newlineFlaky = runGit(repository, [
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
    it('detects a non-ASCII path that the default quoted output would hide', async () => {
        const repository = createRepository('evb-artifact-unicode-');
        try {
            const introducing = await commit(repository, 'Add localized harness notes', {
                'docs/тест/AGENTS.md': '# local rules\n',
                'docs/тест/overview.md': '# overview\n',
            });

            // Reproduces the evasion: git quotes the path unless asked for NUL
            // separated output, so basename matching sees `AGENTS.md"`.
            expect(runGit(repository, ['show', '--name-only', '--format=', introducing])).toContain('\\321');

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

    it('detects an artifact under a directory whose name contains a newline', async () => {
        const repository = createRepository('evb-artifact-newline-');
        try {
            // Store the unusual name in a Git tree; Windows cannot create it on disk.
            const blob = runGit(repository, ['hash-object', '-w', '--stdin'], '# local rules\n');
            const subtree = runGit(repository, ['mktree'], `100644 blob ${blob}\tCLAUDE.md\n`);
            // Git for Windows rejects control characters in its index too. A tree
            // object still represents commits created on POSIX without checking them out.
            const tree = runGit(
                repository,
                ['hash-object', '-t', 'tree', '-w', '--stdin', '--literally'],
                Buffer.concat([Buffer.from('40000 notes\nlocal\0'), Buffer.from(subtree, 'hex')]),
            );
            const introducing = runGit(repository, ['commit-tree', tree, '-m', 'Add oddly named harness notes']);

            expect(checker.findPushPolicyViolations([introducing], repository)).toEqual([
                {
                    matches: ['agent instruction file CLAUDE.md at notes\nlocal/CLAUDE.md'],
                    subject: introducing,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    it('groups paths per commit even when a batch spans several commits', () => {
        const records = checker.parseDiffTreeRecords(['aaaa', 'app/one.ts', 'bbbb', 'AGENTS.md', 'docs/two.md'].join('\0'), [
            'aaaa',
            'bbbb',
        ]);

        expect(records).toEqual([
            {
                commit: 'aaaa',
                paths: ['app/one.ts'],
            },
            {
                commit: 'bbbb',
                paths: ['AGENTS.md', 'docs/two.md'],
            },
        ]);
    });

    it('flags the root commit of an orphan history', async () => {
        const repository = createRepository('evb-artifact-root-');
        try {
            const root = await commit(repository, 'Initial harness setup', {'.claude/settings.json': '{}\n'});

            expect(violationSubjects(checker.findPushPolicyViolations([root], repository))).toEqual([root]);
        } finally {
            await removeRepository(repository);
        }
    });

    it('flags an artifact introduced by the merge commit itself', async () => {
        const repository = createRepository('evb-artifact-merge-');
        try {
            await commit(repository, 'Clean base', {'app/index.ts': 'export const app = true;\n'});
            runGit(repository, ['checkout', '-q', '-b', 'side']);
            const side = await commit(repository, 'Clean side work', {'app/side.ts': 'export const side = 1;\n'});
            runGit(repository, ['checkout', '-q', 'main']);
            runGit(repository, ['merge', '--no-ff', '--no-commit', side]);
            const merge = await commit(repository, 'Merge side work');
            await writeFiles(repository, {'docs/AGENTS.md': '# local rules\n'});
            runGit(repository, ['add', '--all']);
            runGit(repository, ['commit', '--amend', '--no-edit']);
            const evilMerge = runGit(repository, ['rev-parse', 'HEAD']);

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

    it('allows a purge commit that only deletes the artifacts', async () => {
        const repository = createRepository('evb-artifact-purge-');
        try {
            await commit(repository, 'Legacy history with harness notes', {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            runGit(repository, ['rm', '--quiet', 'docs/AGENTS.md']);
            const purge = await commit(repository, 'Remove local harness notes');

            expect(checker.findPushPolicyViolations([purge], repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });

    it('rejects staged artifacts before the commit exists', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const repository = createRepository('evb-artifact-staged-');
        try {
            await commit(repository, 'Clean base', {'app/index.ts': 'export const app = true;\n'});
            await writeFiles(repository, {
                'docs/agents-overview.md': '# Agents\n',
                'landing/CLAUDE.md': '# local rules\n',
            });
            runGit(repository, ['add', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual(['agent instruction file CLAUDE.md at landing/CLAUDE.md']);
            expect(runMain(['--staged'], repository)).toBe(1);

            runGit(repository, ['restore', '--staged', 'landing/CLAUDE.md']);
            expect(checker.findStagedArtifactViolations(repository)).toEqual([]);
            expect(runMain(['--staged'], repository)).toBeUndefined();
        } finally {
            await removeRepository(repository);
        }
    });

    // `.devkit/` is ignored working material, so entering the index at all takes a
    // forced add. The gate has to reject it deterministically anyway, and must not
    // catch similarly named product paths.
    it('rejects a forced add of local working material', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const repository = createRepository('evb-artifact-devkit-');
        try {
            await commit(repository, 'Clean base', {'app/index.ts': 'export const app = true;\n'});
            await writeFiles(repository, {
                '.devkit/plans/ledger.md': '# ledger\n',
                'docs/devkit-notes.md': '# notes\n',
            });
            runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual([
                'local working directory .devkit/ at .devkit/plans/ledger.md',
            ]);
            expect(runMain(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    // The first commit of a repository has no HEAD to diff against; `git diff
    // --cached` compares with the empty tree there, so the gate still applies.
    it('rejects staged artifacts in a repository with no commits yet', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const repository = createRepository('evb-artifact-unborn-');
        try {
            await writeFiles(repository, {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual(['agent instruction file AGENTS.md at docs/AGENTS.md']);
            expect(runMain(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('pre-push publication scope', () => {
    async function createRemoteAndWorkspace() {
        const remote = createRepository('evb-push-remote-', ['--bare']);
        const workspace = createRepository('evb-push-work-');
        runGit(workspace, ['remote', 'add', 'origin', remote]);
        return {
            remote,
            workspace,
        };
    }

    it('scans history the remote no longer advertises, ignoring stale tracking refs', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            const root = await commit(workspace, 'Legacy harness setup', {'.codex/config.toml': 'x = 1\n'});
            const tip = await commit(workspace, 'Legacy work', {'app/index.ts': 'export const app = true;\n'});
            runGit(workspace, ['push', '--quiet', 'origin', 'main:refs/heads/legacy']);
            runGit(workspace, ['fetch', '--quiet', 'origin']);
            // Purge the branch on the remote without letting the client prune
            // its tracking ref, exactly as a force history rewrite leaves it.
            runGit(remote, ['update-ref', '-d', 'refs/heads/legacy']);

            // The stale tracking ref still names the purged history.
            expect(runGit(workspace, ['rev-parse', 'refs/remotes/origin/legacy'])).toBe(tip);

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

    it('skips commits the remote already advertises', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            const base = await commit(workspace, 'Clean base', {'app/index.ts': 'export const app = true;\n'});
            runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            const head = await commit(workspace, 'Clean follow-up', {'app/next.ts': 'export const next = 1;\n'});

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
    it('excludes every advertised head when the remote advertises disjoint histories', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base', {'app/index.ts': 'export const app = true;\n'});
            runGit(workspace, ['checkout', '-q', '--orphan', 'detached-history']);
            runGit(workspace, ['rm', '-rq', '--cached', '.']);
            // Published on an unrelated root, so it shares no ancestry with the
            // branch being pushed and can only be excluded by name.
            const publicOrphan = await commit(workspace, 'Published orphan work', {'app/orphan.ts': 'export const orphan = 1;\n'});
            runGit(workspace, ['push', '--quiet', 'origin', 'main', 'detached-history']);
            runGit(workspace, ['checkout', '-q', 'main']);
            const head = await commit(workspace, 'Clean follow-up', {'app/next.ts': 'export const next = 1;\n'});

            const advertised = checker.collectPrePushWork(updateLine('refs/heads/feature', head), [remote], workspace);

            expect(advertised.commits).toEqual([head]);
            expect(advertised.commits).not.toContain(publicOrphan);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it('fails closed when the remote advertisement cannot be read', async () => {
        const workspace = createRepository('evb-push-noremote-');
        try {
            const head = await commit(workspace, 'Clean base');

            expect(() =>
                checker.collectPrePushWork(updateLine('refs/heads/main', head), [join(workspace, 'missing-remote.git')], workspace),
            ).toThrow(/remote ref advertisement/u);
        } finally {
            await removeRepository(workspace);
        }
    });

    it('rejects destinations outside refs/heads and refs/tags', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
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

    it('allows deleting a ref without consulting the remote', async () => {
        const workspace = createRepository('evb-push-delete-');
        try {
            const head = await commit(workspace, 'Clean base');

            const work = checker.collectPrePushWork(
                `(delete) ${ZERO_OID} refs/heads/gone ${head}\n`,
                [join(workspace, 'missing-remote.git')],
                workspace,
            );

            expect(work).toEqual({
                commits: [],
                nestedTagRefs: [],
                rejectedRefs: [],
            });
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([]);
        } finally {
            await removeRepository(workspace);
        }
    });

    // A tag of a tag is legal in Git but this project never publishes one, and
    // the inner objects would go unscanned. Reject it rather than walking a
    // chain that only an evasion would produce.
    it('rejects a tag that points at another tag instead of scanning past it', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            runGit(workspace, ['tag', '--annotate', 'inner', '-m', 'Inner tag']);
            runGit(workspace, ['tag', '--annotate', 'outer', 'inner', '-m', 'Outer tag']);
            const outerOid = runGit(workspace, ['rev-parse', 'refs/tags/outer']);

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

    it('publishes no tag object text for a lightweight tag', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            const head = await commit(workspace, 'Clean base');
            runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            runGit(workspace, ['tag', 'v1.0.0']);

            const work = checker.collectPrePushWork(updateLine('refs/tags/v1.0.0', head), [remote], workspace);

            expect(work.nestedTagRefs).toEqual([]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it('scans an updated annotated tag and the commits it newly publishes', async () => {
        const {remote, workspace} = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            runGit(workspace, ['tag', '--annotate', 'v1.0.0', '-m', 'Release 1.0.0']);
            runGit(workspace, ['push', '--quiet', 'origin', 'main', 'refs/tags/v1.0.0']);
            const publishedTagOid = runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);
            const retagged = await commit(workspace, 'Add harness notes', {'docs/AGENTS.md': '# local rules\n'});
            runGit(workspace, ['tag', '--annotate', '--force', 'v1.0.0', '-m', 'Release 1.0.0 rebuilt']);
            const movedTagOid = runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);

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
    it.each([
        ['an unreachable before SHA left by a force history rewrite', UNREACHABLE_OID],
        ['an empty before SHA', ''],
    ])('falls back to the complete head history for %s', async (_label, beforeOid) => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const repository = createRepository('evb-pushed-range-rewrite-');
        try {
            const root = await commit(repository, 'Rewritten root', {'docs/AGENTS.md': '# local rules\n'});
            const head = await commit(repository, 'Rewritten tip', {'app/index.ts': 'export const app = true;\n'});

            expect(checker.collectPushedRangeCommits(beforeOid, head, repository)).toEqual([root, head]);
            expect(runMain(['--pushed-range', beforeOid, head], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    it('scans only commits beyond origin/main when the before SHA is zero', async () => {
        const repository = createRepository('evb-pushed-range-new-branch-');
        try {
            const main = await commit(repository, 'Published main fix', {'app/index.ts': 'export const app = true;\n'});
            runGit(repository, ['update-ref', 'refs/remotes/origin/main', main]);

            expect(checker.collectPushedRangeCommits(ZERO_OID, main, repository)).toEqual([]);
            expect(runMain(['--pushed-range', ZERO_OID, main], repository)).toBeUndefined();

            const head = await commit(repository, 'Add unpublished change', {'docs/agents-overview.md': '# Agents\n'});
            expect(checker.collectPushedRangeCommits(ZERO_OID, head, repository)).toEqual([head]);
        } finally {
            await removeRepository(repository);
        }
    });

    it('falls back to the complete head history when the before SHA is an unrelated root', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const repository = createRepository('evb-pushed-range-unrelated-');
        try {
            await commit(repository, 'Old root', {'app/old.ts': 'export const old = true;\n'});
            const unrelated = runGit(repository, ['rev-parse', 'HEAD']);
            runGit(repository, ['checkout', '-q', '--orphan', 'rewritten']);
            runGit(repository, ['rm', '-rq', '--cached', '.']);
            const root = await commit(repository, 'Rewritten root', {'.claude/settings.json': '{}\n'});
            const head = await commit(repository, 'Rewritten tip', {'app/index.ts': 'export const app = true;\n'});

            expect(checker.collectPushedRangeCommits(unrelated, head, repository)).toEqual([root, head]);
            expect(runMain(['--pushed-range', unrelated, head], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    // The state a purged branch is in: the before SHA is unreachable, so the whole
    // reachable history is scanned, and it passes because no commit in it adds a
    // local-only artifact. That is why the wide fallback is a usable safeguard
    // rather than a permanent failure.
    it('passes a full-history fallback scan whose whole history is clean', async () => {
        const repository = createRepository('evb-pushed-range-clean-');
        try {
            await commit(repository, 'Clean root', {'app/index.ts': 'export const app = true;\n'});
            const head = await commit(repository, 'Extend the agent feature', {
                'docs/agents-overview.md': '# Agents\n',
                'electron/features/agent/agentSession.ts': 'export const session = 1;\n',
            });

            expect(runMain(['--pushed-range', UNREACHABLE_OID, head], repository)).toBeUndefined();
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('fix chains', () => {
    const productDocPath = 'packages/viewport/README.md';

    function repositoryWithThreeFixes(
        tail: (body: string) => Array<{
            message: string;
            files: Record<string, string>;
        }>,
    ) {
        const repository = createRepository('evb-fix-chain-');
        let body = 'export const state = 0;\n';
        const history = [
            {
                message: 'Add viewport state',
                files: {'app/viewport.ts': body, [productDocPath]: '# Viewport\n'},
            },
        ];
        for (const index of [1, 2, 3]) {
            body += `export const fence${index} = ${index};\n`;
            history.push({
                message: `fix(viewer): fence stale viewport write ${index}`,
                files: {'app/viewport.ts': body, [productDocPath]: `# Viewport\n\nBehavior revision ${index}.\n`},
            });
        }
        // This check reads committed trees, not an index or working tree. One
        // import replaces repeated checkout writes and add/commit processes.
        const date = Math.floor(Date.now() / 1_000);
        const stream = [...history, ...tail(body)]
            .map(({message, files}) =>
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
        runGit(repository, ['-c', 'core.fsync=none', 'fast-import', '--quiet'], `${stream}done\n`);
        return {
            repository,
            commits: runGit(repository, ['log', '--format=%H', '--reverse']).split('\n').slice(4),
        };
    }

    it('blocks a fourth fix that grows a file fixed three times this week', async () => {
        const {
            repository,
            commits: [head],
        } = repositoryWithThreeFixes((body) => [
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

    it('allows a fourth fix to expand Markdown documentation under a product root', async () => {
        const {repository, commits} = repositoryWithThreeFixes(() => [
            {
                message: 'fix(viewer): clarify viewport behavior',
                files: {[productDocPath]: '# Viewport\n\nBehavior revision 3.\n\nExplain when the viewport restores its position.\n'},
            },
        ]);
        try {
            expect(checker.findPushPolicyViolations(commits, repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });

    it('blocks a fix that crams new code onto fewer lines', async () => {
        const {
            repository,
            commits: [head],
        } = repositoryWithThreeFixes(() => [
            {
                message: 'fix(viewer): fold the fences together',
                files: {
                    'app/viewport.ts': [
                        'export const state = 0;',
                        'export const fence1 = 1;',
                        'export const fence2 = 2; export const fence3 = 3; export const fence4 = 4;',
                        '',
                    ].join('\n'),
                },
            },
        ]);
        try {
            const violations = checker.findPushPolicyViolations([head!], repository);

            expect(violationSubjects(violations)).toEqual([head]);
            expect(violations[0]?.matches.join('\n')).toContain(
                'app/viewport.ts grows (-1 lines, +20 non-whitespace characters) after 3 fix commits',
            );
        } finally {
            await removeRepository(repository);
        }
    });

    it('accepts a fix that shrinks the file, a revert, a non-fix change, a rejoined line, and an owner override', async () => {
        const {repository, commits} = repositoryWithThreeFixes((body) => [
            {
                message: 'fix(viewer): delete the redundant fences',
                files: {'app/viewport.ts': 'export const state = 0;\n'},
            },
            {
                message: 'Revert "fix(viewer): delete the redundant fences"',
                files: {'app/viewport.ts': body},
            },
            {
                message: 'refactor(viewer): name the state',
                files: {'app/viewport.ts': `${body}export const named = 1;\n`},
            },
            {
                message: 'fix(viewer): hold the fence for the release\n\nFix-Chain-Override: ship the fence today, redesign next week',
                files: {'app/viewport.ts': `${body}export const named = 1;\nexport const held = 1;\n`},
            },
            {
                message: 'fix(viewer): keep the held fence beside its name',
                files: {'app/viewport.ts': `${body}export const named = 1; export const held = 1;\n`},
            },
        ]);
        try {
            expect(checker.findPushPolicyViolations(commits, repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });
});
