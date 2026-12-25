// The part of the frozen app that the checks use. Written by hand; freeze.mjs leaves this file alone.
import type { TDocumentRef } from '@contracts/documentRef';
import type { DocumentDirectory, IDocumentStore, TSaveResult } from '@document-store/documentDirectory';

export { contentWitness } from '@document-store/contentWitness';
export { openDocument } from '@document-store/documentDirectory';
export { createNodeStorePort } from '@document-store/nodeStorePort';

interface IOpenDocument {
    readonly ref: string;
    readonly doc: DocumentDirectory;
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
    rewriteOpenDocument(entry: IOpenDocument, rewrite: (stagedPath: string) => Promise<void>, reason: 'write'): Promise<unknown>;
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
    clearWorkspaceCheckpoint(): Promise<unknown>;
};
