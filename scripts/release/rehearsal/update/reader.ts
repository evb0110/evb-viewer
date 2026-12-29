import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import * as v from 'valibot';
import { linuxKeys, waitUntil } from '../installedReader';
import { controls, executable, mac, output, ps, stage, windows } from './packages';

type TKey = keyof typeof linuxKeys;
const linuxInput: Readonly<Record<string, string>> = linuxKeys;
type TAction = `see:${string}` | `press:${string}` | `tab:${string}` | `choice:${number}`;

export async function reader(directory: string) {
    const driver = join(directory, 'input');
    if (mac) {
        await output('swiftc', [join(controls, 'installedWindow.swift'), '-o', driver]);
    }
    if (!windows && !mac) {
        await output('cc', [join(controls, 'installedWindow.c'), '-lxcb', '-lpng', '-o', driver]);
    }

    async function input(...keys: (TKey | TAction)[]) {
        const value = mac
            ? await output(driver, [executable, ...keys])
            : windows
              ? await output('powershell.exe', [...ps, join(controls, 'installedWindow.ps1'), executable, ...keys])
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
    // One look through PowerShell takes about 20 seconds on Windows on ARM.
    async function act(step: TAction, timeout = windows ? 120_000 : 25_000) {
        await waitUntil(
            step,
            async () => {
                if (await input(step)) {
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
                console.log(await output('powershell.exe', [...ps, join(controls, 'installedWindow.ps1'), executable, 'names:all']));
            }
            throw error;
        });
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
    async function opened(old = 0) {
        let pid = 0;
        await waitUntil(
            'new reader window',
            async () => {
                pid = await input();
                return pid > 0 && pid !== old;
            },
            180_000,
        );
        return pid;
    }
    async function launch(paths: string[]) {
        const child = spawn(executable, paths, { stdio: 'ignore' });
        const started = await new Promise<number>((resolve, reject) => {
            child.once('error', reject);
            child.once('spawn', () => resolve(Number(child.pid)));
        });
        child.unref();
        const pid = await opened();
        assert.equal(pid, started);
        return pid;
    }
    async function stopped(pid: number) {
        await waitUntil('previous reader process to exit', async () => {
            try {
                process.kill(pid, 0);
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
    async function restart(pid: number) {
        let newPid: number;
        if (mac || windows) {
            await act('press:Install and Restart');
            newPid = await opened(pid);
        } else {
            const ready = join(directory, 'agent-ready');
            const approval = output('/usr/bin/python3', ['-I', join(import.meta.dirname, 'authorize.py'), String(pid), ready]);
            // The agent must be listening before the reader calls pkexec.
            [, newPid] = await Promise.all([
                approval,
                (async () => {
                    await waitUntil('system authentication agent', async () => existsSync(ready), 20_000);
                    await act('press:Install and Restart');
                    return opened(pid);
                })(),
            ]);
        }
        await stopped(pid);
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
    return { act, attempt: (step: TAction) => input(step), keys, launch, stopped, tab, settings, restart, pid: () => input() };
}
export type TReader = Awaited<ReturnType<typeof reader>>;
