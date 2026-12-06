import {execFile} from 'node:child_process';
import {
    access,
    mkdir,
    mkdtemp,
    readFile,
    readdir,
    rm,
    symlink,
    writeFile,
} from 'node:fs/promises';
import {
    join,
    resolve,
} from 'node:path';
import {
    PDFDocument,
    StandardFonts,
} from 'pdf-lib';
import {
    afterEach,
    beforeAll,
    describe,
    expect,
    it,
} from 'vitest';
import {atomicReplace} from '@electron/utils/atomicReplace';

const holdFileHandleScript = resolve('tests/integration/native/hold-file-handle.ps1');
const publicationHarness = resolve('tests/integration/native/windowsAtomicPdfPublicationHarness.cjs');
const runtimeRoot = resolve('.devkit');

async function makePdf(text: string) {
    const document = await PDFDocument.create();
    const page = document.addPage([
        612,
        792,
    ]);
    const font = await document.embedFont(StandardFonts.Helvetica);
    page.drawText(text, {
        font,
        size: 20,
        x: 72,
        y: 720,
    });
    return document.save();
}

async function readPdfText(path: string) {
    const document = await PDFDocument.load(await readFile(path));
    return document.getPageCount();
}

async function waitForFile(path: string, timeoutMs = 4_000, resultPath?: string) {
    for (let attempt = 0; attempt < Math.ceil(timeoutMs / 50); attempt += 1) {
        try {
            await access(path);
            return;
        } catch {
            if (resultPath && (await access(resultPath).then(() => true, () => false))) {
                throw new Error(`Harness returned a result before writing ${path}`);
            }
            await new Promise(resolvePromise => setTimeout(resolvePromise, 50));
        }
    }
    throw new Error(`Timed out waiting for ${path}`);
}

async function waitForHarnessMarker(markerPath: string, resultPath: string) {
    try {
        await waitForFile(markerPath, 30_000, resultPath);
    } catch (error) {
        const diagnostics = await Promise.all([
            resultPath,
            `${resultPath}.launch`,
            `${resultPath}.ready`,
            `${resultPath}.imported`,
        ].map(async path => {
            try {
                return `${path}: ${(await readFile(path)).toString()}`;
            } catch {
                return `${path}: missing`;
            }
        }));
        throw new Error(`${error instanceof Error ? error.message : String(error)}; ${diagnostics.join('; ')}`);
    }
}

async function runPublicationHarness(
    operation: string,
    sourcePath: string,
    destinationPath: string,
    resultPath: string,
    controlPath: string,
    options: {
        barrier?: boolean;
    } = {},
) {
    const electronPath = resolve('node_modules/electron/dist/electron.exe');
    const childEnv = {...process.env};
    delete childEnv.ELECTRON_RUN_AS_NODE;
    const child = execFile(electronPath, [
        publicationHarness,
        operation,
        sourcePath,
        destinationPath,
        resultPath,
        controlPath,
    ], {
        cwd: resolve('.'),
        windowsHide: true,
        env: {
            ...childEnv,
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_PUBLICATION_TEST_BARRIER: options.barrier === true ? '1' : '',
        },
    });
    return child;
}

describe.skipIf(process.platform !== 'win32')('Windows atomic PDF replacement', () => {
    const rootPaths: string[] = [];

    beforeAll(async () => { await mkdir(runtimeRoot, {recursive: true}); });

    afterEach(async () => {
        await Promise.all(rootPaths.splice(0).map(path => rm(path, {
            force: true,
            recursive: true,
        })));
    });

    it('keeps the original pathname on complete old or new PDF bytes', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-atomic-pdf-'));
        rootPaths.push(root);
        const sourcePath = join(root, 'staged.pdf');
        const destinationPath = join(root, 'document.pdf');
        const oldBytes = await makePdf('old Windows fixture');
        const newBytes = await makePdf('new Windows fixture');
        await writeFile(destinationPath, oldBytes);
        await writeFile(sourcePath, newBytes);

        await atomicReplace(sourcePath, destinationPath);

        await expect(readFile(destinationPath)).resolves.toEqual(Buffer.from(newBytes));
        await expect(readPdfText(destinationPath)).resolves.toBe(1);
    });

    it('rejects a symlink destination without changing its referent', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-atomic-symlink-'));
        rootPaths.push(root);
        const sourcePath = join(root, 'staged.pdf');
        const referentPath = join(root, 'referent.pdf');
        const destinationPath = join(root, 'document.pdf');
        await writeFile(sourcePath, await makePdf('new Windows fixture'));
        await writeFile(referentPath, await makePdf('referent Windows fixture'));
        await symlink(referentPath, destinationPath);

        await expect(atomicReplace(sourcePath, destinationPath)).rejects.toThrow(/symlink path segment/u);
        await expect(readPdfText(referentPath)).resolves.toBe(1);
    });

    it('fails closed while a third-party reader denies delete sharing', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-atomic-sharing-'));
        rootPaths.push(root);
        const sourcePath = join(root, 'staged.pdf');
        const destinationPath = join(root, 'document.pdf');
        const readyPath = join(root, 'reader.ready');
        const oldBytes = await makePdf('old Windows fixture');
        await writeFile(destinationPath, oldBytes);
        await writeFile(sourcePath, await makePdf('new Windows fixture'));
        const reader = execFile('powershell.exe', [
            '-NoProfile',
            '-NonInteractive',
            '-ExecutionPolicy',
            'Bypass',
            '-File',
            holdFileHandleScript,
            '-Path',
            destinationPath,
            '-DurationSeconds',
            '30',
            '-ReadyFile',
            readyPath,
        ]);
        try {
            await waitForFile(readyPath, 30_000);
            await expect(atomicReplace(sourcePath, destinationPath)).rejects.toBeDefined();
        } finally {
            await writeFile(`${readyPath}.release`, 'release');
            await new Promise<void>(resolvePromise => {
                reader.once('close', () => resolvePromise());
            });
        }
        await expect(readFile(destinationPath)).resolves.toEqual(Buffer.from(oldBytes));
    }, 60_000);

    it('keeps complete bytes when the production commit process dies before publication', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-atomic-process-kill-'));
        rootPaths.push(root);
        const sourcePath = join(root, 'staged.pdf');
        const destinationPath = join(root, 'document.pdf');
        const resultPath = join(root, 'first.result.json');
        const restartResultPath = join(root, 'restart.result.json');
        const controlPath = join(root, 'commit.control');
        const oldBytes = await makePdf('old Windows process boundary');
        const newBytes = await makePdf('new Windows process boundary');
        await writeFile(destinationPath, oldBytes);
        await writeFile(sourcePath, newBytes);

        const first = await runPublicationHarness('commit', sourcePath, destinationPath, resultPath, controlPath, {barrier: true});
        try {
            await waitForHarnessMarker(`${controlPath}.before-publish`, resultPath);
            const temporary = (await readdir(root)).filter(name => /^\.[a-f0-9]+\.tmp$/u.test(name));
            expect(temporary).toHaveLength(1);
            await expect(readFile(join(root, temporary[0]!))).resolves.toEqual(Buffer.from(newBytes));
            first.kill();
            await new Promise<void>(resolvePromise => first.once('close', () => resolvePromise()));
        } finally {
            first.kill();
        }

        const interruptedBytes = await readFile(destinationPath);
        expect([Buffer.from(oldBytes), Buffer.from(newBytes)]).toContainEqual(interruptedBytes);
        await expect(readPdfText(destinationPath)).resolves.toBe(1);

        const restart = await runPublicationHarness('commit', sourcePath, destinationPath, restartResultPath, controlPath);
        await new Promise<void>((resolvePromise, reject) => {
            restart.once('error', reject);
            restart.once('close', code => code === 0 ? resolvePromise() : reject(new Error(`restart exited ${String(code)}`)));
        });
        const restartResult = JSON.parse((await readFile(restartResultPath)).toString()) as {
            ok: boolean;
            error?: string;
        };
        expect(restartResult, restartResult.error).toMatchObject({ok: true});
        await expect(readFile(destinationPath)).resolves.toEqual(Buffer.from(newBytes));
        await expect(readPdfText(destinationPath)).resolves.toBe(1);
    }, 90_000);

    it('keeps the destination complete when a validation utility is cancelled at the publication barrier', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-atomic-utility-cancel-'));
        rootPaths.push(root);
        const sourcePath = join(root, 'staged.pdf');
        const destinationPath = join(root, 'document.pdf');
        const resultPath = join(root, 'cancel.result.json');
        const controlPath = join(root, 'utility.control');
        const oldBytes = await makePdf('old Windows utility cancellation');
        await writeFile(destinationPath, oldBytes);
        const newBytes = await makePdf('new Windows utility cancellation');
        await writeFile(sourcePath, newBytes);

        const utility = await runPublicationHarness('cancel-utility', sourcePath, destinationPath, resultPath, controlPath, {
            barrier: true,
        });
        try {
            await waitForHarnessMarker(`${controlPath}.utility-ready`, resultPath);
            const temporary = (await readdir(root)).filter(name => /^\.[a-f0-9]+\.tmp$/u.test(name));
            expect(temporary).toHaveLength(1);
            await expect(readFile(join(root, temporary[0]!))).resolves.toEqual(Buffer.from(newBytes));
            await writeFile(`${controlPath}.cancel`, 'cancel');
            await new Promise<void>((resolvePromise, reject) => {
                utility.once('error', reject);
                utility.once('close', code => code === 0 ? resolvePromise() : reject(new Error(`utility harness exited ${String(code)}`)));
            });
        } finally {
            utility.kill();
        }
        await expect(readFile(resultPath).then(bytes => JSON.parse(bytes.toString()))).resolves.toMatchObject({ok: false, utilityExited: true, error: expect.stringContaining('Windows integration utility cancellation')});
        await expect(readFile(destinationPath)).resolves.toEqual(Buffer.from(oldBytes));
        await expect(readPdfText(destinationPath)).resolves.toBe(1);
        expect((await readdir(root)).filter(name => name.includes('.tmp'))).toEqual([]);
    }, 90_000);

    it('invokes evb-windows-job-launcher --exchange-paths with expected Windows envelope', async () => {
        const root = await mkdtemp(join(runtimeRoot, 'evb-windows-exchange-paths-'));
        rootPaths.push(root);
        const stagedPath = join(root, 'staged.pdf');
        const destinationPath = join(root, 'destination.pdf');
        await writeFile(stagedPath, await makePdf('staged'));
        await writeFile(destinationPath, await makePdf('destination'));
        const launcherPath = resolve(
            `.tmp/windows-job-launcher/win32-${process.arch}/bin/evb-windows-job-launcher.exe`,
        );

        const stdout = await new Promise<string>((resolvePromise, reject) => {
            execFile(launcherPath, [
                '--exchange-paths',
                stagedPath,
                destinationPath,
            ], {windowsHide: true}, (error, out) => {
                if (error) {
                    reject(error);
                    return;
                }
                resolvePromise(out);
            });
        });
        expect(JSON.parse(stdout.trim())).toEqual({
            status: 'unsupported',
            reason: 'platform-has-no-exchange',
        });

        const badExit = await new Promise<number>((resolvePromise, reject) => {
            execFile(launcherPath, [
                '--exchange-paths',
                stagedPath,
            ], {windowsHide: true}, error => {
                if (!error) {
                    resolvePromise(0);
                    return;
                }
                if (typeof error.code === 'number') {
                    resolvePromise(error.code);
                    return;
                }
                reject(error);
            });
        });
        expect(badExit).toBeGreaterThan(0);
    });
});
