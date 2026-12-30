import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import * as v from 'valibot';
import { compileWindowsDriver, linuxKeys, waitUntil } from '../installedReader';
import { controls, executable, mac, output, stage, windows } from './packages';

type TKey = keyof typeof linuxKeys;
const linuxInput: Readonly<Record<string, string>> = linuxKeys;
type TAction = `see:${string}` | `press:${string}` | `tab:${string}` | `choice:${number}`;

function exited(child: ChildProcess) {
    return child.exitCode !== null || child.signalCode !== null;
}

export async function opened(input: () => Promise<number>, previous?: ChildProcess) {
    let pid = 0;
    await waitUntil(
        'new reader window',
        async () => {
            // The old X11 window can disappear during discovery. Track the child
            // through shutdown, before Windows can reuse its PID for another task.
            if (previous && !exited(previous)) {
                return false;
            }
            pid = await input();
            return pid > 0 && pid !== previous?.pid;
        },
        180_000,
    );
    return pid;
}

export async function reader(directory: string) {
    const driver = join(directory, windows ? 'input.exe' : 'input');
    if (mac) {
        await output('swiftc', [join(controls, 'installedWindow.swift'), '-o', driver]);
    } else if (windows) {
        await compileWindowsDriver(join(controls, 'installedWindow.cs'), driver);
    } else {
        await output('cc', [join(controls, 'installedWindow.c'), '-lxcb', '-lpng', '-o', driver]);
    }

    async function input(...keys: (TKey | TAction)[]) {
        const value =
            mac || windows
                ? await output(driver, [executable, ...keys])
                : await output('/usr/bin/python3', [
                      '-I',
                      join(import.meta.dirname, 'linux.py'),
                      executable,
                      ...keys.map((key) => linuxInput[key] ?? key),
                  ]);
        return v.parse(v.pipe(v.string(), v.regex(/^\d+$/u), v.transform(Number)), value);
    }
    async function keys(...steps: TKey[]) {
        assert.ok(await input(...steps), 'Reader exited before input');
    }
    // Only a missing element returns zero. Once a control receives input it is never clicked again.
    async function act(step: TAction, timeout = windows ? 120_000 : 25_000, alternative?: TAction) {
        let matched = false;
        await waitUntil(
            alternative ? step + ' or ' + alternative : step,
            async () => {
                matched = Boolean(await input(step));
                if (matched || (alternative && (await input(alternative)))) {
                    return true;
                }
                if (step.startsWith('see:Version ') && (await input('see:The update service could not be reached'))) {
                    throw new Error('The reader could not reach the update service');
                }
                return false;
            },
            timeout,
        ).catch(async (error: unknown) => {
            if (windows) {
                console.log(await output(driver, [executable, 'names:all']));
            }
            throw error;
        });
        return matched;
    }
    async function settings(nightly: boolean) {
        await keys('settings', 'select-all', 'u', 'p', 'd', 'a', 't', 'e', 's');
        await act('see:Search settings');
        await act('see:Updates');
        if (mac) {
            await act(nightly ? 'choice:1' : 'choice:0');
        } else {
            assert.equal(await input('see:Get Nightly versions'), 0, 'Unexpected Nightly switch');
        }
    }
    async function launch(paths: string[]) {
        const child = spawn(executable, paths, { stdio: 'ignore' });
        await once(child, 'spawn');
        child.unref();
        assert.equal(await opened(input), child.pid);
        return child;
    }
    async function stopped(target: ChildProcess | number) {
        await waitUntil('previous reader process to exit', async () => {
            if (typeof target !== 'number') {
                return exited(target);
            }
            // Only the updater's own relaunch is not our child.
            try {
                process.kill(target, 0);
                return false;
            } catch (error) {
                if (error instanceof Error && 'code' in error && error.code === 'ESRCH') {
                    return true;
                }
                throw error;
            }
        });
    }
    async function tab(name: string) {
        await act(`tab:${name}`);
        await act('see:Go to Page');
        if (!windows && !mac) {
            await waitUntil('painted fixture', async () => {
                const id = await output('xdotool', ['search', '--onlyvisible', '--class', 'evb']);
                assert.match(id, /^\d+$/u);
                return (await output(driver, [id])) === 'painted';
            });
        }
    }
    async function restart(previous: ChildProcess, label: string) {
        let newPid: number;
        if (mac || windows) {
            await act(`press:${label}`);
            newPid = await opened(input, previous);
        } else {
            const ready = join(directory, 'agent-ready');
            const approval = output('/usr/bin/python3', ['-I', join(import.meta.dirname, 'authorize.py'), String(previous.pid), ready]);
            // The agent must be listening before the reader calls pkexec.
            [, newPid] = await Promise.all([
                approval,
                (async () => {
                    await waitUntil('system authentication agent', async () => existsSync(ready), 20_000);
                    await act(`press:${label}`);
                    return opened(input, previous);
                })(),
            ]);
        }
        if (mac) {
            // The replacement process can appear before the helper has validated
            // its launch and released the lock protecting the rollback copy.
            await waitUntil(
                'Mac update handoff to finish',
                async () => (await output(driver, [executable, 'stage-idle', join(stage, '.lock')])) === 'idle',
            );
        }
        assert.equal(await input(), newPid);
        return newPid;
    }
    return { act, keys, launch, stopped, tab, settings, restart, pid: () => input() };
}
export type TReader = Awaited<ReturnType<typeof reader>>;
