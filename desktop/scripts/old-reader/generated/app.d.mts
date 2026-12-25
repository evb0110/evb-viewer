// The part of the frozen app that the checks use. Written by hand; freeze.mjs leaves this file alone.
import type { TDocumentRef } from '@contracts/documentRef';
import type { IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import type { DocumentDirectory, IDocumentStore, TSaveResult } from '@document-store/documentDirectory';

export { contentWitness } from '@document-store/contentWitness';
export { openDocument } from '@document-store/documentDirectory';
export { createNodeStorePort } from '@document-store/nodeStorePort';

interface IOpenDocument {
    readonly ref: string;
    readonly doc: DocumentDirectory;
    /** The opened file while the document has no bytes of its own. Not on Windows, and not in the older release. */
    readonly openedFile?: { close(): Promise<void> };
}
/** An annotation as the frozen app holds it, before or after a save. */
interface IAnnotation {
    readonly identity: { readonly id: string; readonly pdfRef?: string };
    readonly kind: string;
    readonly pageIndex: number;
    readonly revision: number;
    readonly persistedRevision: number;
    readonly deleted: boolean;
    readonly author: string | null;
    readonly [field: string]: unknown;
}
interface IAnnotationDraft {
    readonly annotationId: string;
    readonly kind: 'text-box' | 'note';
    readonly canonicalRevision: number;
    readonly text: string;
    readonly geometry?: { readonly left: number; readonly top: number; readonly width: number; readonly height: number };
    readonly generation: number;
}
interface ISettings {
    authorName?: string;
    updateChannel?: string;
}

export function createDesktopPublication(absolute: (storePath: string) => string): IDocumentStore['publication'];

export declare const store: {
    getDocumentStore(): IDocumentStore;
    openDocumentFromFile(path: string, options: { ownerWebContentsId?: number }): Promise<IOpenDocument>;
    reopenStoredDocument(id: string, options: { ownerWebContentsId?: number }): Promise<IOpenDocument>;
    documentRevisionToken(entry: IOpenDocument): string;
    readOpenDocument(entry: IOpenDocument, offset: number, length: number): Promise<Uint8Array>;
    statOpenDocument(entry: IOpenDocument): { size: number };
    appendToDocument(entry: IOpenDocument, append: (input: string, output: string) => Promise<void>, reason: 'write'): Promise<unknown>;
    rewriteOpenDocument(entry: IOpenDocument, rewrite: (stagedPath: string) => Promise<void>, reason: 'write' | 'open'): Promise<unknown>;
    retainOpenDocumentRevisions(entry: IOpenDocument, tokens: readonly string[]): Promise<unknown>;
    restoreOpenDocumentRevision(entry: IOpenDocument, token: string, expected: string | null): Promise<unknown>;
    saveOpenDocument(entry: IOpenDocument, token: string | null, options: { saveAs?: string }): Promise<TSaveResult>;
    settleOpenDocuments(): Promise<unknown>;
    clearAllWorkingCopies(): Promise<unknown>;
    collectStaleDocuments(): Promise<number>;
};
export declare const settings: {
    loadSettings(): Promise<ISettings>;
    updateSettings(mutate: (current: ISettings) => ISettings): Promise<ISettings>;
    consumeSettingsRecoveryNotice(): { reason: 'corrupt' | 'unreadable' | 'unsupported' } | null;
};
export declare const recentFiles: {
    addRecentFile(path: string): Promise<unknown>;
    readRecentFilesData(): Promise<{ files: { originalPath: string }[] }>;
};
export declare class AnnotationStore {
    readonly mutationEpoch: number;
    createTextBox(entity: IAnnotation): IAnnotation;
    createStickyNote(entity: IAnnotation): IAnnotation;
    createTextMarkup(entity: IAnnotation): IAnnotation;
    createPlacedImage(entity: IAnnotation): IAnnotation;
    createShape(entity: IAnnotation): IAnnotation;
    setNoteText(id: string, text: string): unknown;
    updateTextBox(id: string, patch: { text?: string; fontSize?: number; color?: string }): unknown;
    delete(id: string): unknown;
    get(id: string): IAnnotation | null;
    list(): readonly IAnnotation[];
    /** False when the read cannot stand for the document. */
    replaceFromDocument(
        entities: readonly IAnnotation[],
        foreign: readonly never[],
        pageIndices: undefined,
        expectedUpserts: readonly never[],
        deletedReplyRefs: readonly never[],
        preserveSavedBaseline: boolean,
        readRevision: string,
    ): unknown;
}
export function captureCanonicalAnnotationRecovery(
    store: AnnotationStore,
    drafts: readonly IAnnotationDraft[],
): { readonly annotationMutationGeneration: number };
export function restoreCanonicalAnnotationRecovery(
    store: AnnotationStore,
    payload: unknown,
): { readonly drafts: readonly IAnnotationDraft[]; readonly draftErrors?: readonly { readonly error: string }[] };
export function decodeWorkspaceTabDrafts(
    raw: unknown,
    onInvalid: (issue: string) => void,
    workingCopyRef?: TDocumentRef,
): { readonly annotationRecovery?: { readonly payload?: unknown }; readonly annotationRecoveryInvalid?: true };
/** The unsaved page labels, bookmarks and opening page (one-based) in a drafts payload. */
export function readWorkspaceRecoveryMetadata(payload: unknown):
    | {
          readonly bookmarks?: { readonly items: readonly unknown[] };
          readonly pageLabels?: { readonly ranges: readonly unknown[] };
          readonly openingPage?: { readonly page: number | null };
      }
    | undefined;
export declare const checkpoints: {
    setWorkspaceDocumentDrafts(
        drafts: {
            artifactId: string;
            documentInstanceId: string;
            workingCopyRef: TDocumentRef;
            workingByteRevision: string;
            annotationMutationGeneration: number;
            payload: unknown;
        },
        ownerWebContentsId: number,
    ): Promise<boolean>;
    saveWorkspaceCheckpoint(checkpoint: IWorkspaceCheckpoint, ownerWebContentsId: number): Promise<boolean>;
    clearWorkspaceCheckpoint(): Promise<unknown>;
};
