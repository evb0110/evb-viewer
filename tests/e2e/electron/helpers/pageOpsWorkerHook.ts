import { writeFileSync } from 'node:fs';

export function writePageOpsWorkerHook(hookPath: string, body: string) {
    writeFileSync(
        hookPath,
        `
if (process.versions.electron && (process.type === 'browser' || process.type === 'utility')) {
    const hookPath = ${JSON.stringify(hookPath)};
    if (process.type === 'utility') {
        process.env.NODE_OPTIONS = (process.env.NODE_OPTIONS ?? '')
            .replace('--require=' + JSON.stringify(hookPath), '')
            .replace('--require=' + hookPath, '')
            .trim();
    }
    if (process.type === 'browser' || process.argv.includes('page-ops')) {
        const fs = require('node:fs');
        const path = require('node:path');
        const {Worker} = require('node:worker_threads');
        function waitForPath(worker, marker, shouldExist, run) {
            let pending = true;
            const stop = () => {
                pending = false;
                watcher.close();
            };
            const check = () => {
                if (pending && fs.existsSync(marker) === shouldExist) {
                    stop();
                    worker.off('exit', stop);
                    run();
                }
            };
            const watcher = fs.watch(path.dirname(marker), check);
            worker.once('exit', stop);
            check();
        }
        ${body}
        require('node:module').syncBuiltinESMExports();
    }
}
`,
    );
    return { NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --require=${JSON.stringify(hookPath)}` };
}
