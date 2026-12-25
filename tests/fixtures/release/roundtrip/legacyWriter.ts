import assert from 'node:assert/strict';
import { access, appendFile, readFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import { requireDocumentRef } from '@contracts/documentRef';
import { createTabId } from '@contracts/windowTabs';
import { createEpochMs } from '@contracts/timestamps';
import { createBlankWorkspaceCheckpointTab } from '@contracts/workspaceCheckpoint';
import { RESULT_PREFIX } from '@scripts/release/roundtrip/contract';
import { bytesOf, DRAFT, STALE_RECORDS } from '@scripts/release/roundtrip/payloads';
import { childSandbox } from '@scripts/release/roundtrip/sandbox';
import { isWorkScenario, scenarioSchema, type TScenario } from '@scripts/release/roundtrip/scenarios';
import { SAVED, SAVED_LABEL, workOf, type TWorkScenario } from '@scripts/release/roundtrip/work';
import {
    AnnotationStore,
    captureCanonicalAnnotationRecovery,
    checkpoints,
    recentFiles as recent,
    settings,
    store,
} from '../../../../desktop/scripts/old-reader/generated/app.mjs';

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

/** Work as the released app records it while the user is still in the document. */
function recordWork(name: TWorkScenario, revision: string) {
    const { added, editing = 0, accepted, saved, raced, label, metadata } = workOf(name);
    const annotations = new AnnotationStore();
    annotations.replaceFromDocument(SAVED, [], undefined, [], [], false, revision);
    saved?.forEach((contents, index) => {
        const { id } = SAVED[index]!.identity;
        if (contents === null) {
            annotations.delete(id);
        } else {
            annotations.setNoteText(id, contents);
        }
    });
    if (raced) {
        // `feedStoreFromWriterParse` in `createPdfDocumentAnnotations.ts`, once a Save has ended.
        annotations.replaceFromDocument(SAVED, [], undefined, [], [], true, revision);
    }
    const drafts: Parameters<typeof captureCanonicalAnnotationRecovery>[1][number][] = [];
    added.forEach((annotation, index) => {
        const id = `added-${index}`;
        const typed = index >= added.length - editing;
        const field = annotation.kind === 'text-box' ? 'text' : 'contents';
        const entity = {
            ...annotation,
            ...(typed ? { [field]: '' } : {}),
            identity: { id },
            revision: 0,
            persistedRevision: -1,
            deleted: false,
            createdAt: 1,
            modifiedAt: 1,
        };
        switch (annotation.kind) {
            case 'shape':
                annotations.createShape(entity);
                break;
            case 'placed-image':
                annotations.createPlacedImage(entity);
                break;
            case 'note':
                annotations.createStickyNote(entity);
                break;
            case 'text-markup':
                annotations.createTextMarkup(entity);
                break;
            case 'text-box':
                annotations.createTextBox(entity);
                break;
            default:
                assertNever(annotation.kind);
        }
        if (typed) {
            if (accepted !== undefined && index === added.length - editing) {
                if (annotation.kind === 'text-box') {
                    annotations.updateTextBox(id, { text: accepted });
                } else {
                    annotations.setNoteText(id, accepted);
                }
            }
            drafts.push({
                annotationId: id,
                // The released app has no other name for a comment, also for one on a highlight.
                kind: annotation.kind === 'text-box' ? 'text-box' : 'note',
                canonicalRevision: annotations.get(id)!.revision,
                text: v.parse(v.string(), annotation[field]),
                generation: 1,
            });
        }
    });
    if (label) {
        const { id } = SAVED_LABEL.identity;
        const { accepted, text, ...style } = label;
        if (accepted !== undefined) {
            annotations.updateTextBox(id, { text: accepted });
        }
        // The released app commits a colour or a size at once, also while the editor is open.
        annotations.updateTextBox(id, style);
        drafts.push({ annotationId: id, kind: 'text-box', canonicalRevision: annotations.get(id)!.revision, text, generation: 1 });
    }
    const part = { revision: 1, dirty: true };
    return {
        ...captureCanonicalAnnotationRecovery(annotations, drafts),
        metadata: {
            ...(metadata?.bookmarks ? { bookmarks: { ...part, items: metadata.bookmarks } } : {}),
            ...(metadata?.pageLabels ? { pageLabels: { ...part, ranges: metadata.pageLabels } } : {}),
            ...(metadata?.openingPage !== undefined ? { openingPage: { ...part, page: metadata.openingPage } } : {}),
        },
    };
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
    const rewrite = (payload: 'edited' | 'editedAgain', reason: 'write' | 'open' = 'write') =>
        store.rewriteOpenDocument(entry, (out) => writeFile(out, bytesOf(payload)), reason);
    if (isWorkScenario(name)) {
        // After a page change or a finished recognition the released app binds the work to the rewritten bytes.
        const { rewrite: rewritten } = workOf(name);
        if (rewritten) {
            await rewrite('edited', rewritten === 'decrypted' ? 'open' : 'write');
        }
        if (rewritten === 'decrypted') {
            const tab = createBlankWorkspaceCheckpointTab(createTabId(), null);
            await checkpoints.saveWorkspaceCheckpoint(
                {
                    version: 1,
                    capturedAt: createEpochMs(),
                    activePaneId: null,
                    activeTabId: tab.tabId,
                    layout: null,
                    panes: [],
                    tabs: [
                        {
                            ...tab,
                            fileName: 'report.pdf',
                            sourceRef: requireDocumentRef(original),
                            workingCopyRef: requireDocumentRef(entry.ref),
                            wasEncrypted: true,
                            isDirty: true,
                        },
                    ],
                },
                owner,
            );
        }
        const payload = recordWork(name, token());
        const stored = await checkpoints.setWorkspaceDocumentDrafts(
            {
                artifactId: 'document-drafts',
                documentInstanceId: 'instance-1',
                workingCopyRef: requireDocumentRef(entry.ref),
                workingByteRevision: token(),
                annotationMutationGeneration: payload.annotationMutationGeneration,
                payload,
            },
            owner,
        );
        if (!stored) {
            throw new Error('Draft rejected');
        }
        return crash();
    }
    const draft = async (payload: object = DRAFT) => {
        const stored = await checkpoints.setWorkspaceDocumentDrafts(
            {
                artifactId: 'draft-1',
                documentInstanceId: 'instance-1',
                workingCopyRef: requireDocumentRef(entry.ref),
                workingByteRevision: token(),
                annotationMutationGeneration: 4,
                payload,
            },
            owner,
        );
        if (!stored) {
            throw new Error('Draft rejected');
        }
    };
    const refused = async (what: string, attempt: Promise<unknown>) => {
        const landed = await attempt.then(
            () => true,
            () => false,
        );
        if (landed) {
            throw new Error(`${what} reported success`);
        }
    };
    if (name === 'unreachable-file-crash') {
        await draft();
        const before = entry.doc.state();
        assert.ok(before.drafts && !before.current, 'The draft must stand on the file alone');
        const away = join(sandbox.root, 'away.pdf');
        await rename(original, away);
        // A lost share also fails the handle this app holds, from which it could still copy the file.
        await entry.openedFile?.close();
        // A Save with work first writes it behind the bytes of the file. Without work it has nothing to refuse.
        const change = store.appendToDocument(entry, (_, out) => appendFile(out, bytesOf('appendA')), 'write');
        await refused(
            'A save of a missing file',
            change.then(() => save()),
        );
        await refused('A lookup of the missing file', access(original));
        assert.deepEqual(entry.doc.state(), before, 'The refused save changed the document or its draft');
        await rename(away, original);
        assert.deepEqual(new Uint8Array(await readFile(original)), new Uint8Array(bytesOf('original')), 'The original changed');
        return crash();
    }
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
            await draft();
            return crash();
        case 'stale-record-crash':
            await draft();
            for (const [windowId, record] of Object.entries(STALE_RECORDS)) {
                await port.writeAtomic(`workspaces/${windowId}.json`, new TextEncoder().encode(JSON.stringify(record)));
            }
            return crash();
        case 'full-disk-crash':
            await draft();
            port.writeAtomic = () => Promise.reject(Object.assign(new Error('no space left on device'), { code: 'ENOSPC' }));
            await refused('A change on a full disk', rewrite('editedAgain'));
            await refused('A draft on a full disk', draft({ entities: [] }));
            await refused('A save on a full disk', save());
            return crash();
        case 'unreachable-folder-crash': {
            await save(later);
            const folder = join(sandbox.external, 'later');
            const away = join(sandbox.root, 'away');
            await rename(folder, away);
            await rewrite('editedAgain');
            await draft();
            await refused('A save to a missing folder', save());
            await refused('A lookup of the missing folder', access(folder));
            await rename(away, folder);
            return crash();
        }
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
