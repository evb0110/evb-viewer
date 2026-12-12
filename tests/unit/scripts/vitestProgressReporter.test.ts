import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ReportedHookContext, TestCase, TestModule, TestSuite } from 'vitest/node';
import BrowserIntegrationProgressReporter from '../../../vitest.shared.config.ts';

function createMockModule(relativeModuleId: string, duration = 250, errors: Array<{ message: string }> = []): TestModule {
    return {
        type: 'module',
        relativeModuleId,
        errors: () => errors,
        diagnostic: () => ({
            duration,
            environmentSetupDuration: 0,
            prepareDuration: 0,
            collectDuration: 0,
            setupDuration: 0,
            importDurations: {},
            heap: undefined,
        }),
    } as unknown as TestModule;
}

function createMockSuite(testModule: TestModule, fullName: string, errors: Array<{ message: string }> = []): TestSuite {
    return {
        type: 'suite',
        module: testModule,
        fullName,
        errors: () => errors,
    } as unknown as TestSuite;
}

function createMockTestCase(
    testModule: TestModule,
    fullName: string,
    options: {
        mode?: 'run' | 'only' | 'skip' | 'todo';
        state?: 'passed' | 'failed' | 'skipped';
        duration?: number;
        errors?: Array<{ message: string }>;
    } = {},
): TestCase {
    const mode = options.mode ?? 'run';
    const state = options.state ?? 'passed';
    return {
        type: 'test',
        module: testModule,
        fullName,
        options: { mode },
        result: () => (state === 'failed' ? { state: 'failed', errors: options.errors ?? [] } : { state }),
        diagnostic: () => (options.duration === undefined ? undefined : { duration: options.duration, slow: false, heap: undefined }),
    } as unknown as TestCase;
}

describe('BrowserIntegrationProgressReporter', () => {
    const originalLabel = process.env.EVB_PROGRESS_LABEL;

    afterEach(() => {
        if (originalLabel === undefined) {
            delete process.env.EVB_PROGRESS_LABEL;
        } else {
            process.env.EVB_PROGRESS_LABEL = originalLabel;
        }
    });

    it('fails a green required shard when a whole file was skipped, while allowing targeted local filters', () => {
        const reporter = new BrowserIntegrationProgressReporter();
        const file = (name: string, passed: boolean) =>
            Object.assign(createMockModule(name), {
                children: {
                    *allTests(state: string) {
                        if (passed && state === 'passed') {
                            yield createMockTestCase(createMockModule(name), 'runs');
                        }
                    },
                },
            });
        const modules = [file('selected.test.ts', true), file('skipped.test.ts', false)];
        try {
            vi.stubEnv('EVB_REQUIRE_PASS_PER_FILE', undefined);
            reporter.onTestRunEnd(modules, [], 'passed');
            vi.stubEnv('EVB_REQUIRE_PASS_PER_FILE', '1');
            expect(() => reporter.onTestRunEnd(modules, [], 'passed')).toThrow('No passing tests in required files: skipped.test.ts');
            reporter.onTestRunEnd([modules[0]!], [], 'passed');
        } finally {
            vi.unstubAllEnvs();
        }
    });

    it('streams file and test lifecycle events with optional EVB_PROGRESS_LABEL prefix', () => {
        process.env.EVB_PROGRESS_LABEL = 'burn-in 2';
        let clock = 1_000;
        const lines: string[] = [];
        const reporter = new BrowserIntegrationProgressReporter({
            now: () => clock,
            write: (chunk) => lines.push(chunk.trimEnd()),
        });

        const mod = createMockModule('tests/e2e/electron/smoke/app.e2e.test.ts', 1_250);
        const testCase = createMockTestCase(mod, 'smoke > opens document', { state: 'passed', duration: 420 });
        const skippedCase = createMockTestCase(mod, 'smoke > skipped case', { mode: 'skip', state: 'skipped' });

        reporter.onTestModuleStart(mod);
        clock += 500;
        reporter.onTestCaseReady(testCase);
        reporter.onTestCaseReady(skippedCase);
        clock += 420;
        reporter.onTestCaseResult(testCase);
        reporter.onTestCaseResult(skippedCase);
        reporter.onTestModuleEnd(mod);

        expect(lines).toEqual([
            '[burn-in 2] [file started] tests/e2e/electron/smoke/app.e2e.test.ts',
            '[burn-in 2] [test started] tests/e2e/electron/smoke/app.e2e.test.ts > smoke > opens document',
            '[burn-in 2] [test finished] tests/e2e/electron/smoke/app.e2e.test.ts > smoke > opens document [passed] (0.420s)',
            '[burn-in 2] [file finished] tests/e2e/electron/smoke/app.e2e.test.ts (1.250s)',
        ]);
    });

    it('tracks active tests, hooks, and modules and removes them upon completion', () => {
        let clock = 10_000;
        const reporter = new BrowserIntegrationProgressReporter({
            label: '[shard-1]',
            now: () => clock,
            write: () => {},
        });

        const mod = createMockModule('tests/integration/browser/viewer.test.ts', 800);
        const suite = createMockSuite(mod, 'viewer');
        const testCase = createMockTestCase(mod, 'viewer > renders page', { duration: 300 });
        const beforeAllHook: ReportedHookContext = { name: 'beforeAll', entity: suite };
        const beforeEachHook: ReportedHookContext = { name: 'beforeEach', entity: testCase };

        reporter.onTestModuleStart(mod);
        clock += 2_000;
        reporter.onHookStart(beforeAllHook);
        clock += 1_500;
        reporter.onTestCaseReady(testCase);
        reporter.onHookStart(beforeEachHook);
        clock += 500;

        expect(reporter.formatActiveSnapshot('SIGTERM')).toBe(
            '[shard-1] [timeout/signal active] (SIGTERM) ' +
                'test: tests/integration/browser/viewer.test.ts > viewer > renders page (0.5s); ' +
                'hook: tests/integration/browser/viewer.test.ts > viewer [beforeAll] (2.0s); ' +
                'hook: tests/integration/browser/viewer.test.ts > viewer > renders page [beforeEach] (0.5s); ' +
                'file: tests/integration/browser/viewer.test.ts (4.0s)',
        );

        reporter.onHookEnd(beforeEachHook);
        reporter.onTestCaseResult(testCase);
        reporter.onHookEnd(beforeAllHook);
        reporter.onTestModuleEnd(mod);

        expect(reporter.formatActiveSnapshot('SIGTERM')).toBe('[shard-1] [timeout/signal active] (SIGTERM) none');
    });

    it('bounds active snapshot output to maxActiveEntries', () => {
        const clock = 5_000;
        const reporter = new BrowserIntegrationProgressReporter({
            now: () => clock,
            write: () => {},
            maxActiveEntries: 2,
        });

        const mod = createMockModule('tests/unit/example.test.ts');
        reporter.onTestModuleStart(mod);
        reporter.onTestCaseReady(createMockTestCase(mod, 'case 1'));
        reporter.onTestCaseReady(createMockTestCase(mod, 'case 2'));
        reporter.onTestCaseReady(createMockTestCase(mod, 'case 3'));

        expect(reporter.formatActiveSnapshot('SIGINT')).toBe(
            '[timeout/signal active] (SIGINT) ' +
                'test: tests/unit/example.test.ts > case 1 (0.0s); ' +
                'test: tests/unit/example.test.ts > case 2 (0.0s); ... (+2 more)',
        );
    });

    it('registers SIGINT and SIGTERM listeners in onInit and removes them in onTestRunEnd', () => {
        let clock = 2_000;
        const lines: string[] = [];
        const reporter = new BrowserIntegrationProgressReporter({
            now: () => clock,
            write: (chunk) => lines.push(chunk.trimEnd()),
        });

        const beforeSigint = new Set(process.listeners('SIGINT'));
        const beforeSigterm = new Set(process.listeners('SIGTERM'));

        reporter.onInit();
        const addedSigint = process.listeners('SIGINT').filter((listener) => !beforeSigint.has(listener));
        const addedSigterm = process.listeners('SIGTERM').filter((listener) => !beforeSigterm.has(listener));
        expect(addedSigint).toHaveLength(1);
        expect(addedSigterm).toHaveLength(1);

        const mod = createMockModule('tests/e2e/electron/save/save.e2e.test.ts');
        const testCase = createMockTestCase(mod, 'save > persists PDF');
        reporter.onTestModuleStart(mod);
        reporter.onTestCaseReady(testCase);
        clock += 12_300;

        // Invoke the registered listener directly without sending a real OS signal.
        const [sigtermListener] = addedSigterm;
        sigtermListener?.('SIGTERM');
        reporter.onProcessTimeout();

        expect(lines).toContain(
            '[timeout/signal active] (SIGTERM) ' +
                'test: tests/e2e/electron/save/save.e2e.test.ts > save > persists PDF (12.3s); ' +
                'file: tests/e2e/electron/save/save.e2e.test.ts (12.3s)',
        );
        expect(lines).toContain(
            '[timeout/signal active] (process timeout) ' +
                'test: tests/e2e/electron/save/save.e2e.test.ts > save > persists PDF (12.3s); ' +
                'file: tests/e2e/electron/save/save.e2e.test.ts (12.3s)',
        );

        reporter.onTestRunEnd([], [], 'passed');
        const remainingSigint = process.listeners('SIGINT').filter((listener) => !beforeSigint.has(listener));
        const remainingSigterm = process.listeners('SIGTERM').filter((listener) => !beforeSigterm.has(listener));
        expect(remainingSigint).toHaveLength(0);
        expect(remainingSigterm).toHaveLength(0);
    });

    it('clears failed hooks on test/module completion and reports active snapshot on test/hook timeouts', () => {
        let clock = 5_000;
        const lines: string[] = [];
        const reporter = new BrowserIntegrationProgressReporter({
            now: () => clock,
            write: (chunk) => lines.push(chunk.trimEnd()),
        });

        const mod = createMockModule('tests/e2e/electron/save/timeout.e2e.test.ts');
        const first = createMockTestCase(mod, 'save > first case', {
            state: 'failed',
            errors: [{ message: 'Hook timed out in 60000ms.' }],
        });
        const second = createMockTestCase(mod, 'save > second case');
        const firstHook: ReportedHookContext = { name: 'beforeEach', entity: first };
        const secondHook: ReportedHookContext = { name: 'beforeEach', entity: second };

        reporter.onTestModuleStart(mod);
        reporter.onTestCaseReady(first);
        reporter.onHookStart(firstHook);
        clock += 60_000;
        // Vitest omits onHookEnd when a hook throws/times out.
        reporter.onTestCaseResult(first);

        expect(lines).toContain(
            '[timeout/signal active] (test/hook timeout) ' +
                'test: tests/e2e/electron/save/timeout.e2e.test.ts > save > first case (60.0s); ' +
                'hook: tests/e2e/electron/save/timeout.e2e.test.ts > save > first case [beforeEach] (60.0s); ' +
                'file: tests/e2e/electron/save/timeout.e2e.test.ts (60.0s)',
        );

        reporter.onTestCaseReady(second);
        reporter.onHookStart(secondHook);
        clock += 2_000;

        // Completing a concurrent sibling test must not clear `second`'s active beforeEach hook.
        const sibling = createMockTestCase(mod, 'save > concurrent sibling');
        reporter.onTestCaseReady(sibling);
        reporter.onTestCaseResult(sibling);

        const snapshot = reporter.formatActiveSnapshot('SIGTERM');
        expect(snapshot).toContain('save > second case [beforeEach]');
        expect(snapshot).not.toContain('save > first case [beforeEach]');
    });

    it('reports and clears timed-out nested suite hooks on onTestSuiteResult', () => {
        let clock = 1_000;
        const lines: string[] = [];
        const reporter = new BrowserIntegrationProgressReporter({
            now: () => clock,
            write: (chunk) => lines.push(chunk.trimEnd()),
        });

        const mod = createMockModule('tests/e2e/electron/save/nested.e2e.test.ts');
        const nestedSuite = createMockSuite(mod, 'outer > inner', [{ message: 'Hook timed out in 30000ms.' }]);
        const afterAllHook: ReportedHookContext = { name: 'afterAll', entity: nestedSuite };
        const nextCase = createMockTestCase(mod, 'outer > following case');

        reporter.onTestModuleStart(mod);
        reporter.onHookStart(afterAllHook);
        clock += 30_000;
        // Vitest omits onHookEnd when a nested afterAll times out, then calls onTestSuiteResult.
        reporter.onTestSuiteResult(nestedSuite);

        expect(lines).toContain(
            '[timeout/signal active] (suite hook timeout) ' +
                'hook: tests/e2e/electron/save/nested.e2e.test.ts > outer > inner [afterAll] (30.0s); ' +
                'file: tests/e2e/electron/save/nested.e2e.test.ts (30.0s)',
        );

        reporter.onTestCaseReady(nextCase);
        clock += 1_000;
        const snapshot = reporter.formatActiveSnapshot('SIGTERM');
        expect(snapshot).toContain('outer > following case');
        expect(snapshot).not.toContain('outer > inner [afterAll]');
    });
});
