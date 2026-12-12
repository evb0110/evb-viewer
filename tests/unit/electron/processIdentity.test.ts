import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { expect, it, vi } from 'vitest';
import { isRecordedProcessRunning, OWN_PROFILE } from '@electron/utils/processIdentity';

vi.mock(import('@electron/native-tools/resolveNativeToolsBase'), async (importOriginal) => ({
    ...(await importOriginal()),
    resolveNativeProcessSupervisorPath: () => process.execPath,
}));

it('keeps an active Windows scratch owner when only synchronization access is denied', async () => {
    const startTime = '2026-01-02T03:04:05.1234567Z';
    const child = spawn(
        process.execPath,
        [
            '-e',
            `const lines = require('node:readline').createInterface({input: process.stdin});
         const answers = {'running 4242': 'denied', 4242: ${JSON.stringify(startTime)}};
         lines.on('line', (query) => console.log(answers[query] ?? ''));`,
        ],
        { windowsHide: true },
    );
    const closed = once(child, 'close');
    const getBuiltinModule = process.getBuiltinModule.bind(process);
    const builtinMock = vi
        .spyOn(process, 'getBuiltinModule')
        .mockImplementation((id: string) => (id === 'node:child_process' ? { spawn: () => child } : getBuiltinModule(id)));
    const platform = Object.getOwnPropertyDescriptor(process, 'platform')!;
    Object.defineProperty(process, 'platform', { ...platform, value: 'win32' });
    try {
        await expect(isRecordedProcessRunning(4242, startTime, OWN_PROFILE)).resolves.toBe(true);
    } finally {
        Object.defineProperty(process, 'platform', platform);
        builtinMock.mockRestore();
        child.stdin.end();
        await closed;
    }
});
