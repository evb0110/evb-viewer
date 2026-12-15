import { describe, expect, it } from 'vitest';
import { hasCargoNextest, runRustTests, selectRustTestCommands } from '@scripts/test-rust.mjs';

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

    it('runs only a single command for --help requests', () => {
        expect(selectRustTestCommands({ extraArgs: ['--help'], nextestAvailable: true })).toEqual([
            {
                command: 'cargo',
                args: ['nextest', 'run', '--manifest-path', 'native/Cargo.toml', '--workspace', '--locked', '--help'],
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
});
