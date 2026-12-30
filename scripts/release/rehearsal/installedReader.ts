import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

const exec = promisify(execFile);

export const linuxKeys = {
    end: 'End',
    space: 'space',
    '2': '2',
    '3': '3',
    '4': '4',
    note: 'ctrl+shift+n',
    place: 'pointer',
    commit: 'ctrl+Return',
    save: 'ctrl+s',
    close: 'ctrl+w',
    quit: 'ctrl+q',
    up: 'Up',
    down: 'Down',
    tab: 'Tab',
    enter: 'Return',
    escape: 'Escape',
    settings: 'ctrl+comma',
    'select-all': 'ctrl+a',
    u: 'u',
    p: 'p',
    d: 'd',
    a: 'a',
    t: 't',
    e: 'e',
    s: 's',
} as const satisfies Readonly<Record<string, string>>;

export async function compileWindowsDriver(source: string, target: string) {
    const command =
        "$ErrorActionPreference='Stop'; Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,WindowsBase; " +
        '$refs=@([System.Windows.Automation.AutomationElement],[System.Windows.Automation.ControlType],[System.Windows.Rect])|%{"/r:"+$_.Assembly.Location}; ' +
        '$out=& (Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) csc.exe) /nologo /target:exe /platform:anycpu /optimize+ ("/out:"+$env:EVB_DRIVER_OUT) @refs $env:EVB_DRIVER_SRC; ' +
        'if($LASTEXITCODE -ne 0){[Console]::Error.WriteLine(($out|Out-String));exit $LASTEXITCODE}';
    await exec('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', command], {
        timeout: 180_000,
        windowsHide: true,
        env: { ...process.env, EVB_DRIVER_SRC: source, EVB_DRIVER_OUT: target },
    });
    assert.ok(existsSync(target), 'Windows rehearsal driver was not created');
}

export async function waitUntil(description: string, check: () => Promise<boolean>, timeout = 60_000) {
    const deadline = Date.now() + timeout;
    do {
        if (await check()) {
            return;
        }
        await delay(300);
    } while (Date.now() < deadline);
    throw new Error('Timed out waiting for ' + description);
}
