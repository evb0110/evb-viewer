#!/usr/bin/env node
// Lets the frozen Electron app take the unsaved changes the native app wrote for a document, and write them again
// as it does on its own. Reads `{read, revision, workingCopy, record}` from the input: the annotations its parse of the bytes
// gives, the revision and path of those bytes, and the stored drafts. Prints what it shows and the drafts it writes.
//
//   node --import ./desktop/scripts/old-reader/register.mjs desktop/scripts/old-reader/drafts.mjs < INPUT
import { readFileSync } from 'node:fs';
import {
    AnnotationStore,
    captureCanonicalAnnotationRecovery,
    decodeWorkspaceTabDrafts,
    restoreCanonicalAnnotationRecovery,
} from './generated/app.mjs';

const { read, revision, workingCopy, record } = JSON.parse(readFileSync(0, 'utf8'));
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
const written = captureCanonicalAnnotationRecovery(store, drafts);
console.log(
    JSON.stringify({
        shown: store.list(),
        unsaved: store.hasChangesSinceSavedBaseline(),
        refused: draftErrors,
        // As `createWorkspaceDocumentRecovery` wraps it.
        record: {
            annotationRecovery: {
                ...annotationRecovery,
                annotationMutationGeneration: written.annotationMutationGeneration,
                payload: { ...written, metadata: annotationRecovery.payload.metadata },
            },
        },
    }),
);
process.exit(0);
