import { execFile } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { sumBy } from 'es-toolkit/math';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import { collectDescendantPidsUnix } from '@scripts/electron-run/electronRunProcessTree';

const execFileAsync = promisify(execFile);

/**
 * High-resolution epoch timestamp on the same `performance.timeOrigin + performance.now()`
 * clock used for native pilot calibration, falling back to `Date.now()` when fake timers
 * move wall-clock time away from `performance.timeOrigin`.
 */
export function nowEpochMs(): number {
    const wall = Date.now();
    const hiRes = performance.timeOrigin + performance.now();
    return Math.abs(hiRes - wall) <= 10 ? hiRes : wall;
}

/** The ledger's per-system measure (section 6.3): one number per sample, whole process tree. */
export type TMemoryMethod = 'footprint' | 'pss' | 'private-working-set';

export interface IProcessTreeMemorySample {
    atEpochMs: number;
    bytes: number;
    /** Windows only: summed private bytes (commit), reported beside the working set for G02. */
    privateCommitBytes: number | null;
    pids: number[];
}

export function memoryMethodForPlatform(platform: NodeJS.Platform = process.platform): TMemoryMethod {
    if (platform === 'darwin') {
        return 'footprint';
    }
    if (platform === 'win32') {
        return 'private-working-set';
    }
    return 'pss';
}

const footprintSchema = v.object({ 'total footprint': v.number() });

async function sampleFootprint(rootPid: number): Promise<IProcessTreeMemorySample> {
    const pids = [rootPid, ...collectDescendantPidsUnix(rootPid)];
    const directory = await mkdtemp(join(tmpdir(), 'evb-footprint-'));
    try {
        const jsonPath = join(directory, 'footprint.json');
        // `footprint` over several PIDs counts shared pages once in its total.
        await execFileAsync('footprint', ['--noCategories', '-f', 'bytes', '-j', jsonPath, ...pids.map(String)]);
        const report = v.parse(footprintSchema, JSON.parse(await readFile(jsonPath, 'utf8')));
        return { atEpochMs: nowEpochMs(), bytes: report['total footprint'], privateCommitBytes: null, pids };
    } finally {
        await rm(directory, { recursive: true, force: true });
    }
}

async function readPssBytes(pid: number) {
    try {
        const rollup = await readFile(`/proc/${pid}/smaps_rollup`, 'utf8');
        const match = /^Pss:\s+(\d+)\s+kB$/mu.exec(rollup);
        return match?.[1] ? Number(match[1]) * 1024 : 0;
    } catch {
        // A helper that exited between listing and reading holds no memory.
        return 0;
    }
}

async function samplePss(rootPid: number): Promise<IProcessTreeMemorySample> {
    const pids = [rootPid, ...collectDescendantPidsUnix(rootPid)];
    const sizes = await Promise.all(pids.map(readPssBytes));
    return { atEpochMs: nowEpochMs(), bytes: sizes.reduce((total, size) => total + size, 0), privateCommitBytes: null, pids };
}

const windowsSampleSchema = v.object({
    pids: v.array(v.number()),
    processes: v.array(v.object({ IDProcess: v.number(), WorkingSetPrivate: v.number(), PrivateBytes: v.number() })),
});

const WINDOWS_SAMPLE_SCRIPT = `
$root = [uint32]$args[0]
$children = @{}
foreach ($process in Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId) {
    if (-not $children.ContainsKey($process.ParentProcessId)) { $children[$process.ParentProcessId] = @() }
    $children[$process.ParentProcessId] += $process.ProcessId
}
$tree = @($root)
$queue = [System.Collections.Generic.Queue[uint32]]::new()
$queue.Enqueue($root)
while ($queue.Count -gt 0) {
    $current = $queue.Dequeue()
    foreach ($child in @($children[$current])) {
        if ($null -ne $child -and $tree -notcontains $child) { $tree += $child; $queue.Enqueue($child) }
    }
}
$processes = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process -Property IDProcess,WorkingSetPrivate,PrivateBytes |
    Where-Object { $tree -contains $_.IDProcess } |
    Select-Object @{n='IDProcess';e={[double]$_.IDProcess}},@{n='WorkingSetPrivate';e={[double]$_.WorkingSetPrivate}},@{n='PrivateBytes';e={[double]$_.PrivateBytes}})
[pscustomobject]@{ pids = @($tree | ForEach-Object { [double]$_ }); processes = $processes } | ConvertTo-Json -Compress -Depth 4
`;

async function runPowerShell(script: string, args: string[]) {
    const { stdout } = await execFileAsync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script, ...args], {
        windowsHide: true,
        maxBuffer: 16 * 1024 * 1024,
    });
    return stdout.trim();
}

async function samplePrivateWorkingSet(rootPid: number): Promise<IProcessTreeMemorySample> {
    const report = v.parse(windowsSampleSchema, JSON.parse(await runPowerShell(`& { ${WINDOWS_SAMPLE_SCRIPT} }`, [String(rootPid)])));
    return {
        atEpochMs: nowEpochMs(),
        bytes: sumBy(report.processes, (process) => process.WorkingSetPrivate),
        privateCommitBytes: sumBy(report.processes, (process) => process.PrivateBytes),
        pids: report.pids,
    };
}

export function sampleProcessTreeMemory(rootPid: number, method: TMemoryMethod = memoryMethodForPlatform()) {
    switch (method) {
        case 'footprint':
            return sampleFootprint(rootPid);
        case 'pss':
            return samplePss(rootPid);
        case 'private-working-set':
            return samplePrivateWorkingSet(rootPid);
        default:
            return assertNever(method);
    }
}

const MACOS_START_TIME_SCRIPT = `
import ctypes, struct, sys
buffer = ctypes.create_string_buffer(136)
if ctypes.CDLL('/usr/lib/libproc.dylib').proc_pidinfo(int(sys.argv[1]), 3, 0, buffer, 136) != 136:
    sys.exit('proc_pidinfo failed')
seconds, microseconds = struct.unpack_from('<QQ', buffer.raw, 120)
print(seconds * 1000 + microseconds / 1000)
`;

async function readLinuxProcessStartEpochMs(pid: number) {
    const [stat, ticks] = await Promise.all([readFile(`/proc/${pid}/stat`, 'utf8'), execFileAsync('getconf', ['CLK_TCK'])]);
    // Field 22 (starttime) counts clock ticks since boot; fields resume after the parenthesised name.
    const startTicks = Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]);
    // Uptime and the wall clock are read back to back. Awaiting anything between them, such as the
    // getconf spawn, moved the boot epoch and so every start time later by that wait (M07).
    const uptime = readFileSync('/proc/uptime', 'utf8');
    const bootEpochMs = Date.now() - Number(uptime.split(' ')[0]) * 1000;
    return bootEpochMs + (startTicks / Number(ticks.stdout.trim())) * 1000;
}

/** OS process creation time of `pid`, in epoch milliseconds (ms resolution on macOS and Windows, 10 ms on Linux). */
export async function readProcessStartEpochMs(pid: number): Promise<number> {
    if (process.platform === 'darwin') {
        const { stdout } = await execFileAsync('python3', ['-I', '-c', MACOS_START_TIME_SCRIPT, String(pid)]);
        return Number(stdout.trim());
    }
    if (process.platform === 'win32') {
        const stdout = await runPowerShell('& { (Get-Process -Id ([int]$args[0])).StartTime.ToUniversalTime().ToString("o") }', [
            String(pid),
        ]);
        return Date.parse(stdout);
    }
    return readLinuxProcessStartEpochMs(pid);
}
