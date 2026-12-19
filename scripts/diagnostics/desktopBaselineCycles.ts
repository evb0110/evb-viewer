/** G09 uses the M05 viewport's --cycles mode, separate from the timed M01 cases. */
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { delay } from 'es-toolkit/promise';
import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { killSpawnedProcessTree } from '@scripts/electron-run/electronRunProcessTree';
import { memoryMethodForPlatform, sampleProcessTreeMemory, type IProcessTreeMemorySample } from '@scripts/diagnostics/processTreeMemory';

const CYCLES = 10;
const eventSchema = v.object({ event: v.string() });
const ledgerSchema = v.object({ empty: v.boolean(), cpu: v.number(), gpu: v.number(), leases: v.number() });
const cycleSchema = v.object({ cycle: v.number(), t: v.number(), ledger: ledgerSchema });

interface ICycle {
    readonly mark: v.InferOutput<typeof cycleSchema>;
    readonly memory: IProcessTreeMemorySample;
}

export function evaluateCycles(samples: readonly ICycle[]) {
    if (samples.length !== CYCLES || samples.some(({ mark, memory }, i) => mark.cycle !== i + 1 || !(memory.bytes > 0))) {
        throw new Error('Expected ten ordered quiescent process-tree samples');
    }
    const retained = samples.filter(({ mark: { ledger } }) => !ledger.empty || ledger.cpu || ledger.gpu || ledger.leases);
    const third = samples[2]!.memory.bytes;
    const tenth = samples[9]!.memory.bytes;
    return {
        growthPercent: ((tenth - third) * 100) / third,
        retainedCycles: retained.map(({ mark }) => mark.cycle),
        investigate: tenth * 10 > third * 11 || retained.length > 0,
    };
}

/** M05 logs a mark 1.5 s after draining, then stays quiet for 4 s. Never backfill a missed sample. */
export async function measureDesktopCycles(binary: string, documentPath: string, directory: string) {
    if (process.platform !== 'linux' || process.arch !== 'x64') {
        throw new Error('This standalone viewport launch requires the Linux x64 lane');
    }
    const log = join(directory, 'viewport.jsonl');
    const samples: ICycle[] = [];
    const child = spawn(binary, ['--log', log, '--cycles', String(CYCLES), documentPath], { stdio: 'ignore' });
    const save = (outcome: object) => {
        writeFileSync(
            join(directory, 'cycles.json'),
            `${JSON.stringify({ method: memoryMethodForPlatform(), samples, ...outcome }, null, 2)}\n`,
        );
    };
    try {
        await once(child, 'spawn');
        const deadline = performance.now() + 300_000;
        let offset = 0;
        let done = false;
        while (performance.now() < deadline) {
            const text = existsSync(log) ? readFileSync(log, 'utf8') : '';
            // A writeln! may still be in progress. Consume complete lines only.
            const last = text.lastIndexOf('\n') + 1;
            while (offset < last) {
                const end = text.indexOf('\n', offset);
                const line: unknown = JSON.parse(text.slice(offset, end));
                offset = end + 1;
                const { event } = v.parse(eventSchema, line);
                if (['open-failed', 'engine-error', 'restart'].includes(event)) {
                    throw new Error(`Viewport reported ${event}`);
                }
                if (event === 'cycle') {
                    const mark = v.parse(cycleSchema, line);
                    const memory = await sampleProcessTreeMemory(child.pid!);
                    if (child.exitCode !== null || child.signalCode !== null || readFileSync(log, 'utf8').length !== offset) {
                        throw new Error(`Missed quiet interval for cycle ${mark.cycle}`);
                    }
                    samples.push({ mark, memory });
                    save({ complete: false });
                }
                if (event === 'script-done') {
                    done = true;
                }
            }
            if (child.exitCode !== null || child.signalCode !== null) {
                if (child.exitCode !== 0 || !done) {
                    throw new Error('Viewport exited without a clean script completion');
                }
                const result = evaluateCycles(samples);
                save({ complete: true, ...result });
                return result;
            }
            await delay(50);
        }
        throw new Error('Viewport did not complete ten cycles within five minutes');
    } catch (error) {
        save({ complete: false, failure: getErrorMessage(error) });
        throw error;
    } finally {
        if (child.pid && child.exitCode === null && child.signalCode === null) {
            await killSpawnedProcessTree(child, 1500);
        }
    }
}
