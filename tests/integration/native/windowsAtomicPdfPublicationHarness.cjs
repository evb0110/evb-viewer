const { writeFile } = require('node:fs/promises');
const { pathToFileURL } = require('node:url');
const { join, dirname } = require('node:path');
const esbuild = require('esbuild');
const { app } = require('electron');

const [operation, sourcePath, destinationPath, resultPath, controlPath] = process.argv.slice(2);
const profile = join(dirname(resultPath), 'electron-user-data');
require('node:fs').mkdirSync(profile, { recursive: true });
app.setPath('userData', profile);
process.env.EVB_APP_STATE_DIR = join(dirname(resultPath), 'app-state');
require('node:fs').writeFileSync(`${resultPath}.launch`, `${process.pid}\n`, 'utf8');

async function main() {
    await app.whenReady();
    await writeFile(`${resultPath}.ready`, `${process.pid}\n`);
    const runtimeDirectory = dirname(resultPath);
    const bundleOptions = {
        absWorkingDir: process.cwd(),
        alias: Object.fromEntries(
            [
                ['@contracts', 'packages/contracts'],
                ['@document-store', 'packages/document-store'],
                ['@electron', 'electron'],
                ['@electron-worker-bundles', 'packages/electron-worker-bundles'],
                ['@node-runtime', 'packages/node-runtime'],
                ['@pdf-core', 'packages/pdf-core'],
            ].map(([name, path]) => [name, join(process.cwd(), path)]),
        ),
        bundle: true,
        external: ['electron'],
        platform: 'node',
        format: 'esm',
    };
    const bundlePath = join(runtimeDirectory, 'publication.mjs');
    await Promise.all([
        esbuild.build({
            ...bundleOptions,
            entryPoints: [join(process.cwd(), 'tests/integration/native/windowsAtomicPdfPublicationHarnessMain.ts')],
            outfile: bundlePath,
        }),
        writeFile(join(runtimeDirectory, 'package.json'), '{"type":"module"}\n'),
    ]);
    const { runHarness } = await import(pathToFileURL(bundlePath).href);
    await writeFile(`${resultPath}.imported`, `${process.pid}\n`);
    await runHarness({
        operation,
        sourcePath,
        destinationPath,
        resultPath,
        controlPath,
        runtimeDirectory,
    });
}

void main()
    .catch(async (error) => {
        await writeFile(resultPath, JSON.stringify({ ok: false, error: String(error) }));
        process.exitCode = 1;
    })
    .finally(() => {
        app.exit(process.exitCode || 0);
    });
