import { describe, expect, it } from 'vitest';
import { buildRustTestEnv, hasCargoNextest, runRustTests, selectRustTestCommands } from '@scripts/test-rust.mjs';

describe('test-rust runner', () => {
    it('selects cargo nextest run followed by cargo test --doc when nextest is available', () => {
        expect(selectRustTestCommands({ nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['nextest', 'run', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked'],
            },
            {
                command: 'cargo',
                args: ['test', '--doc', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked'],
            },
        ]);
    });

    it('falls back to cargo test when nextest is unavailable', () => {
        expect(selectRustTestCommands({ nextestAvailable: false })).toEqual([
            {
                command: 'cargo',
                args: ['test', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked'],
            },
        ]);
    });

    it('passes through package filters without --workspace', () => {
        expect(selectRustTestCommands({ extraArgs: ['-p', 'evb-native-support'], nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['nextest', 'run', '--manifest-path', 'native/Cargo.toml', '--locked', '-p', 'evb-native-support'],
            },
            {
                command: 'cargo',
                args: ['test', '--doc', '--manifest-path', 'native/Cargo.toml', '--locked', '-p', 'evb-native-support'],
            },
        ]);
    });

    it('falls back to cargo test when nextest-incompatible flags are passed', () => {
        expect(selectRustTestCommands({ extraArgs: ['--doc', '-p', 'evb-native-support'], nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['test', '--manifest-path', 'native/Cargo.toml', '--locked', '--doc', '-p', 'evb-native-support'],
            },
        ]);
        expect(selectRustTestCommands({ extraArgs: ['--test-threads=1'], nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['test', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked', '--test-threads=1'],
            },
        ]);
    });

    it('runs only a single command for --help requests and supports --no-doc and --cargo-profile translation', () => {
        expect(selectRustTestCommands({ extraArgs: ['--help'], nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['nextest', 'run', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked', '--help'],
            },
        ]);
        expect(
            selectRustTestCommands({
                extraArgs: ['--cargo-profile', 'test-fast', '--no-doc', '-p', 'evb-native-support'],
                nextestAvailable: true,
            }),
        ).toEqual([
            {
                command: 'cargo',
                args: [
                    'nextest',
                    'run',
                    '--manifest-path',
                    'native/Cargo.toml',
                    '--locked',
                    '--cargo-profile',
                    'test-fast',
                    '-p',
                    'evb-native-support',
                ],
            },
        ]);
        expect(
            selectRustTestCommands({
                extraArgs: ['--cargo-profile', 'test-fast', '-p', 'evb-native-support'],
                nextestAvailable: true,
            }),
        ).toEqual([
            {
                command: 'cargo',
                args: [
                    'nextest',
                    'run',
                    '--manifest-path',
                    'native/Cargo.toml',
                    '--locked',
                    '--cargo-profile',
                    'test-fast',
                    '-p',
                    'evb-native-support',
                ],
            },
            {
                command: 'cargo',
                args: [
                    'test',
                    '--doc',
                    '--manifest-path',
                    'native/Cargo.toml',
                    '--locked',
                    '--profile',
                    'test-fast',
                    '-p',
                    'evb-native-support',
                ],
            },
        ]);
        expect(
            selectRustTestCommands({
                extraArgs: ['--cargo-profile=test-fast', '--no-doc', '-p', 'evb-native-support'],
                nextestAvailable: false,
            }),
        ).toEqual([
            {
                command: 'cargo',
                args: ['test', '--manifest-path', 'native/Cargo.toml', '--locked', '--profile=test-fast', '-p', 'evb-native-support'],
            },
        ]);
    });

    it('probes nextest availability and stops on the first failing command', () => {
        expect(hasCargoNextest(() => ({ status: 0 }))).toBe(true);
        expect(hasCargoNextest(() => ({ status: 1 }))).toBe(false);

        const executed: Array<{ command: string; args: string[] }> = [];
        const exitCode = runRustTests({
            extraArgs: ['-p', 'evb-native-support'],
            runCommand: ((command: string, args: string[]) => {
                executed.push({ command, args });
                if (args[0] === 'nextest' && args[1] === '--version') {
                    return { status: 0 };
                }
                if (args[0] === 'nextest' && args[1] === 'run') {
                    return { status: 100 };
                }
                return { status: 0 };
            }) as never,
        });

        expect(exitCode).toBe(100);
        expect(executed).toEqual([
            { command: 'cargo', args: ['nextest', '--version'] },
            {
                command: 'cargo',
                args: ['nextest', 'run', '--manifest-path', 'native/Cargo.toml', '--locked', '-p', 'evb-native-support'],
            },
        ]);
    });

    it('caps Cargo build jobs and test threads on constrained memory budgets while honoring explicit overrides', () => {
        const sixGbEnv = buildRustTestEnv({
            env: { EVB_MEMORY_BUDGET_MB: '6144' },
            extraArgs: [],
        });
        expect(Number(sixGbEnv.CARGO_BUILD_JOBS)).toBeLessThanOrEqual(2);
        expect(Number(sixGbEnv.NEXTEST_TEST_THREADS)).toBeLessThanOrEqual(2);
        expect(Number(sixGbEnv.RUST_TEST_THREADS)).toBeLessThanOrEqual(2);

        const overriddenEnv = buildRustTestEnv({
            env: { CARGO_BUILD_JOBS: '6', EVB_MEMORY_BUDGET_MB: '6144', NEXTEST_TEST_THREADS: '4' },
            extraArgs: ['--test-threads=1'],
        });
        expect(overriddenEnv.CARGO_BUILD_JOBS).toBe('6');
        expect(overriddenEnv.NEXTEST_TEST_THREADS).toBe('4');
        expect(overriddenEnv.RUST_TEST_THREADS).toBeUndefined();

        const cliJobsEnv = buildRustTestEnv({
            env: { EVB_MEMORY_BUDGET_MB: '6144' },
            extraArgs: ['-j4'],
        });
        expect(cliJobsEnv.CARGO_BUILD_JOBS).toBeUndefined();

        const highMemEnv = buildRustTestEnv({
            env: { EVB_MEMORY_BUDGET_MB: '16384' },
            extraArgs: [],
        });
        expect(highMemEnv.CARGO_BUILD_JOBS).toBeUndefined();
        expect(highMemEnv.NEXTEST_TEST_THREADS).toBeUndefined();
        expect(highMemEnv.RUST_TEST_THREADS).toBeUndefined();
    });
});
