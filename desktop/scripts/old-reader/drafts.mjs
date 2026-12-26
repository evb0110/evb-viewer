#!/usr/bin/env node
// Lets the frozen Electron app take the unsaved changes the native app wrote for a document, and write them again
// as it does on its own. Reads `{read, revision, workingCopy, record, later}` from the input: the annotations its parse of the bytes
// gives, the revision and path of those bytes, the stored drafts, and `{from, to}` when the reader goes on and
// changes the text `from`. Prints what it shows and the drafts it writes.
//
//   node --import ./desktop/scripts/old-reader/register.mjs desktop/scripts/old-reader/drafts.mjs < INPUT
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import {
    AnnotationStore,
    captureCanonicalAnnotationRecovery,
    decodeWorkspaceTabDrafts,
    restoreCanonicalAnnotationRecovery,
} from './generated/app.mjs';

const { read, revision, workingCopy, record, later } = JSON.parse(readFileSync(0, 'utf8'));
const { annotationRecovery } = decodeWorkspaceTabDrafts(
    record.annotationRecovery,
    (issue) => {
        throw new Error(issue);
    },
    workingCopy,
);
const store = new AnnotationStore();
store.replaceFromDocument(read, [], undefined, [], [], false, revision);
const { drafts, draftErrors } = restoreCanonicalAnnotationRecovery(store, annotationRecovery.payload);
const shown = store.list();
const unsaved = store.hasChangesSinceSavedBaseline();
if (later) {
    // The text is in an open editor or, without one, in the annotation.
    const editor = drafts.find((draft) => draft.text === later.from);
    if (editor) {
        editor.text = later.to;
    } else {
        const host = shown.find((entity) => [entity.text, entity.contents].includes(later.from));
        store.setNoteText(host.identity.id, later.to);
    }
}
const written = captureCanonicalAnnotationRecovery(store, drafts);
console.log(
    JSON.stringify({
        shown,
        unsaved,
        refused: draftErrors,
        // As `createWorkspaceDocumentRecovery` writes it: nothing of the earlier envelope stays.
        record: {
            annotationRecovery: {
                artifactId: 'document-drafts',
                documentInstanceId: `document-${randomUUID()}`,
                workingCopyRef: workingCopy,
                workingByteRevision: revision,
                annotationMutationGeneration: written.annotationMutationGeneration,
                payload: { ...written, metadata: annotationRecovery.payload.metadata },
            },
        },
    }),
);
process.exit(0);
