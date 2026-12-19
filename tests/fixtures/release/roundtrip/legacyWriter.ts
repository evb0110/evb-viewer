import { appendFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import { requireDocumentRef } from '@contracts/documentRef';
import * as checkpoints from '@electron/workspaceCheckpointStore';
import * as store from '@electron/file-access/documentStore';
import * as settings from '@electron/settings';
import * as recent from '@electron/recentFiles';
import { RESULT_PREFIX } from '@scripts/release/roundtrip/contract';
import { bytesOf, DRAFT } from '@scripts/release/roundtrip/payloads';
import { childSandbox } from '@scripts/release/roundtrip/sandbox';
import { scenarioSchema, type TScenario } from '@scripts/release/roundtrip/scenarios';

const { values } = parseArgs({ options: { scenario: { type: 'string' } } });
const sandbox = childSandbox();
const scenario = v.parse(scenarioSchema, values.scenario);
const original = join(sandbox.external, 'report.pdf');
const later = join(sandbox.external, 'later', 'report.pdf');
const owner = 7;

function crash(): Promise<never> {
    // Suspend the exact operation until the parent terminates this child. If it disappears, exit without resuming the write.
    process.stdout.write(`\n${RESULT_PREFIX}${JSON.stringify({ writer: 'legacy', scenario, end: 'crash' })}\n`);
    return new Promise(() => {
        setTimeout(() => process.exit(1), 35_000);
    });
}

async function write(name: TScenario) {
    const settingsFile = join(sandbox.userData, 'settings.json');
    if (name === 'newer-settings-schema') {
        return writeFile(settingsFile, JSON.stringify({ version: 999, authorName: 'Round Trip' }));
    }
    if (name === 'newer-unknown-settings-key') {
        const current = await settings.updateSettings(() => ({ authorName: 'Round Trip' }));
        return writeFile(settingsFile, JSON.stringify({ ...current, nativeRoundTripPreference: { version: 1, enabled: true } }));
    }
    if (name === 'reference-outside-sandbox') {
        return writeFile(
            join(sandbox.userData, 'recentFiles.json'),
            JSON.stringify({
                version: 1,
                files: [{ originalPath: '/roundtrip-outside-sandbox/missing.pdf', fileName: 'missing.pdf', timestamp: 1, fileSize: 1 }],
            }),
        );
    }
    const entry = await store.openDocumentFromFile(original, { ownerWebContentsId: owner });
    const token = () => store.documentRevisionToken(entry);
    const save = async (saveAs?: string) => {
        const result = await store.saveOpenDocument(entry, token(), saveAs ? { saveAs } : {});
        if (result.status !== 'saved') {
            throw new Error(`Save failed: ${result.status}`);
        }
    };
    const rewrite = (payload: 'edited' | 'editedAgain') =>
        store.rewriteOpenDocument(entry, (out) => writeFile(out, bytesOf(payload)), 'write');
    const { port, publication } = store.getDocumentStore();
    const interruptManifest = (skip: number) => {
        const atomic = port.writeAtomic.bind(port);
        port.writeAtomic = (path, bytes) => {
            if (path.endsWith('/manifest.json') && skip-- === 0) {
                return crash();
            }
            return atomic(path, bytes);
        };
    };
    if (name === 'partial-append-crash' || name === 'redo-prefix-crash') {
        await store.appendToDocument(entry, (_, out) => appendFile(out, bytesOf('appendA')), 'write');
        if (name === 'partial-append-crash') {
            await store.appendToDocument(
                entry,
                async (_, out) => {
                    await appendFile(out, bytesOf('partialTail'));
                    return crash();
                },
                'write',
            );
        } else {
            const first = token();
            await store.retainOpenDocumentRevisions(entry, [first]);
            await store.appendToDocument(entry, (_, out) => appendFile(out, bytesOf('appendB')), 'write');
            await store.retainOpenDocumentRevisions(entry, [first, token()]);
            // Commit undo, then interrupt the copy that would separate the longer redo prefix.
            interruptManifest(1);
            await store.restoreOpenDocumentRevision(entry, first, token());
        }
        throw new Error('Append interruption missed');
    }
    await rewrite('edited');
    switch (name) {
        case 'graceful-quit':
            await save();
            await recent.addRecentFile(original);
            await settings.updateSettings(() => ({ authorName: 'Round Trip', updateChannel: 'nightly' }));
            await store.settleOpenDocuments();
            await checkpoints.clearWorkspaceCheckpoint();
            await store.clearAllWorkingCopies();
            return;
        case 'saved-then-crash':
            await save();
            return crash();
        case 'forward-edits-crash':
        case 'unsaved-drafts-crash':
            if (name === 'forward-edits-crash') {
                await save(later);
                await recent.addRecentFile(original);
                await recent.addRecentFile(later);
                await store.retainOpenDocumentRevisions(entry, [token()]);
                await rewrite('editedAgain');
            }
            if (
                !(await checkpoints.setWorkspaceDocumentDrafts(
                    {
                        artifactId: 'draft-1',
                        documentInstanceId: 'instance-1',
                        workingCopyRef: requireDocumentRef(entry.ref),
                        workingByteRevision: token(),
                        annotationMutationGeneration: 4,
                        payload: DRAFT,
                    },
                    owner,
                ))
            ) {
                throw new Error('Draft rejected');
            }
            return crash();
        case 'earlier-unsettled-crash': {
            // As in documentStore.test.ts, synthesize a prior transaction interrupted after displacement.
            const temp = join(sandbox.external, '.0123456789abcdef.tmp');
            await writeFile(temp, bytesOf('edited'));
            const witness = await publication.witness(temp);
            const { doc } = entry;
            const manifest = doc.snapshot();
            if (!witness || !manifest.current) {
                throw new Error('Missing staged witness or revision');
            }
            await doc.run(() =>
                doc.commit({
                    ...manifest,
                    current: { ...manifest.current!, witness },
                    pendingPublish: { destination: original, witness, temp },
                }),
            );
            await rename(original, join(sandbox.external, '.report.pdf.evb-replaced'));
            // The original volume is unavailable to the later Save As. It returns on the fresh read.
            const settle = publication.settle;
            publication.settle = async (record, baseline, expected) => {
                if (record.destination === original || !settle) {
                    throw new Error('Original unavailable');
                }
                return settle(record, baseline, expected);
            };
            await save(later);
            return crash();
        }
        case 'uncommitted-rewrite-crash':
            interruptManifest(0);
            await rewrite('editedAgain');
            break;
        case 'publish-intent-crash':
        case 'publish-ack-lost-crash': {
            const publish = publication.publish.bind(publication);
            publication.publish = async (destination, source, expected, stage, reserve) => {
                const result = await publish(
                    destination,
                    source,
                    expected,
                    async (witness, resolved) => {
                        await stage(witness, resolved);
                        if (name === 'publish-intent-crash') {
                            return crash();
                        }
                    },
                    reserve,
                );
                if (result.status === 'published') {
                    return crash();
                }
                return result;
            };
            await save();
            break;
        }
        default:
            return assertNever(name);
    }
    throw new Error('Interruption missed');
}

await write(scenario);
process.stdout.write(`\n${RESULT_PREFIX}${JSON.stringify({ writer: 'legacy', scenario, end: 'exit' })}\n`);
