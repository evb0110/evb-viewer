import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export function operation(inputs, options) {
    const scratch = mkdtempSync(join(tmpdir(), 'mac-pilot-'));
    try {
        const request = { inputs, scratch, job: { kind: 'pdf-operation', options } };
        const output = execFileSync(process.env.EVB_ENGINE_PATH, ['run'], {
            input: JSON.stringify(request) + '\n',
            timeout: 60_000,
            encoding: 'utf8',
        });
        const result = output
            .trim()
            .split('\n')
            .map((line) => JSON.parse(line))
            .find((event) => event.type !== 'progress');
        assert.equal(result?.type, 'result', JSON.stringify(result));
        return readFileSync(join(scratch, result.result.output));
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}
