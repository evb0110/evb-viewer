import { writeFileSync } from 'node:fs';
import { parentPort } from 'node:worker_threads';
import type { TQpdfCommand } from '@contracts/qpdfCommand';

const readyPath = process.argv[2];

parentPort?.on('message', (message: { command?: TQpdfCommand } | null) => {
    if (message?.command?.command === 'check' && readyPath) {
        writeFileSync(readyPath, String(process.pid));
        setInterval(() => undefined, 60_000);
    }
});
