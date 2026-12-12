import { readFile, writeFile } from 'node:fs/promises';
import moduleApi from 'node:module';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import workerThreads, { type WorkerOptions } from 'node:worker_threads';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import { createDocument, openDocument, type DocumentDirectory, type TSaveResult } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { verifyPdfTempFile } from '@electron/features/documents/main/verifyPdfTempFile';
import { createDesktopPublication } from '@electron/file-access/documentPublication';

export interface IWindowsAtomicPdfPublicationHarnessOptions {
    operation: string;
    sourcePath: string;
    destinationPath: string;
    resultPath: string;
    controlPath: string;
    runtimeDirectory: string;
    heldWorkerScript: string;
}

async function waitForPath(path: string, signal?: AbortSignal) {
    while (true) {
        try {
            await readFile(path);
            return;
        } catch {
            await delay(25, undefined, signal ? { signal } : undefined);
        }
    }
}

export async function runHarness({
    operation,
    sourcePath,
    destinationPath,
    resultPath,
    controlPath,
    runtimeDirectory,
    heldWorkerScript,
}: IWindowsAtomicPdfPublicationHarnessOptions): Promise<void> {
    const root = join(runtimeDirectory, 'store');
    const publication = createDesktopPublication((path) => join(root, ...path.split('/')));
    const store = { port: createNodeStorePort(root), publication };

    let document: DocumentDirectory | undefined;
    try {
        document = await openDocument(store, 'interrupted-save');
    } catch (error: unknown) {
        if (!isErrnoException(error) || error.code !== 'ENOENT') {
            throw error;
        }
    }
    if (!document) {
        document = await createDocument(store, { ext: 'pdf', id: 'interrupted-save', destination: destinationPath });
        const changed = await document.mutate(null, { kind: 'rewrite', source: sourcePath, drafts: 'clear' });
        if (changed.status !== 'committed') {
            throw new Error(`Mutation failed: ${changed.status}`);
        }
    }

    // Validation runs directly in main through the pooled evb-qpdf.wasm worker.
    // Hold that validation worker at the publication stage barrier, after the
    // sibling copy exists, so both worker cancellation and publication cleanup
    // are exercised.
    let utilityExited = false;
    async function cancelValidationAtPublicationBarrier() {
        const OriginalWorker = workerThreads.Worker;
        let trackedWorkerExit: Promise<void> | null = null;
        class HeldQpdfWorker extends OriginalWorker {
            constructor(filename: string | URL, options?: WorkerOptions) {
                if (isRecord(options?.workerData) && options.workerData.kind === 'qpdf') {
                    super(heldWorkerScript, {
                        workerData: options.workerData,
                        argv: [`${controlPath}.utility-ready`],
                    });
                    trackedWorkerExit = new Promise<void>((resolve) => {
                        this.once('exit', () => {
                            utilityExited = true;
                            resolve();
                        });
                    });
                    return;
                }
                super(filename, options);
            }
        }
        Reflect.set(workerThreads, 'Worker', HeldQpdfWorker);
        moduleApi.syncBuiltinESMExports();
        try {
            const controller = new AbortController();
            // A targeted validation selects the validation path for this small fixture.
            const validation = verifyPdfTempFile(sourcePath, { signal: controller.signal, changedObjectRefs: ['1 0 R'] }).then(() => {
                throw new Error('Validation completed despite the dispatch barrier');
            });
            try {
                await Promise.race([waitForPath(`${controlPath}.cancel`, controller.signal), validation]);
            } finally {
                controller.abort(new Error('Windows integration utility cancellation'));
                if (trackedWorkerExit) {
                    await Promise.race([trackedWorkerExit, delay(2_000)]);
                }
            }
            await validation;
        } finally {
            Reflect.set(workerThreads, 'Worker', OriginalWorker);
            moduleApi.syncBuiltinESMExports();
        }
    }

    if (process.env.EVB_PUBLICATION_TEST_BARRIER === '1') {
        const publish = publication.publish;
        publication.publish = (destination, source, expected, stage, reserve) =>
            publish(
                destination,
                source,
                expected,
                async (witness) => {
                    // The real adapter has copied the complete sibling temporary file, and
                    // Save has durably staged pendingPublish, before this process is killed.
                    await stage(witness);
                    if (operation === 'cancel-utility') {
                        await cancelValidationAtPublicationBarrier();
                        return;
                    }
                    await writeFile(`${controlPath}.before-publish`, 'ready');
                    await waitForPath(`${controlPath}.continue`);
                },
                reserve,
            );
    }

    let result: TSaveResult;
    try {
        const current = document.snapshot().current;
        if (!current) {
            throw new Error('Document has no current revision to save');
        }
        result = await document.save({ expected: current.id });
    } catch (error: unknown) {
        await document.close();
        await writeFile(resultPath, JSON.stringify({ ok: false, utilityExited, error: String(error) }));
        return;
    }
    if (result.status !== 'saved') {
        throw new Error(`Save failed: ${result.status}`);
    }
    await document.close();
    await writeFile(resultPath, JSON.stringify({ ok: true }));
}
