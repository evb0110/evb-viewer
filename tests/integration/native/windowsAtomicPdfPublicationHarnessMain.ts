import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { isErrnoException } from '@contracts/runtimeGuards';
import { createDocument, openDocument, type DocumentDirectory, type TSaveResult } from '@document-store/documentDirectory';
import { createNodeStorePort } from '@document-store/nodeStorePort';
import { createDesktopPublication } from '@electron/file-access/documentPublication';

export interface IWindowsAtomicPdfPublicationHarnessOptions {
    operation: string;
    sourcePath: string;
    destinationPath: string;
    resultPath: string;
    controlPath: string;
    runtimeDirectory: string;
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
    sourcePath,
    destinationPath,
    resultPath,
    controlPath,
    runtimeDirectory,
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
        await writeFile(resultPath, JSON.stringify({ ok: false, error: String(error) }));
        return;
    }
    if (result.status !== 'saved') {
        throw new Error(`Save failed: ${result.status}`);
    }
    await document.close();
    await writeFile(resultPath, JSON.stringify({ ok: true }));
}
