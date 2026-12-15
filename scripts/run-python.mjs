import { spawnSync } from 'node:child_process';
import { resolvePython } from './lib/python.mjs';

const pythonExecutable = resolvePython();
const result = spawnSync(pythonExecutable, process.argv.slice(2), {
    stdio: 'inherit',
});

if (result.error) {
    console.error(`Failed to spawn ${pythonExecutable}: ${result.error.message}`);
    process.exit(1);
}

process.exit(result.status ?? 1);
