export type TTransferKind = 'browser' | 'release';

export interface IWasmStageRecord {
    buildId: string;
    sha256: string;
}

export interface ITransferProducer {
    repository: string;
    workflow: string;
    runId: string;
    attempt: string;
}

export interface ITransferFile {
    path: string;
    bytes: number;
    sha256: string;
}

export interface ITransferAttestation {
    verificationResult: {
        signature: { certificate: { runInvocationURI: string; sourceRepositoryRef?: string; sourceRepositoryDigest: string } };
        statement: { subject: { digest: { sha256: string } }[] };
    };
}

export interface IExpectedTransfer {
    kind: TTransferKind;
    commits: string[] | null;
    tree: string;
    tag: string | null;
    runId?: string | undefined;
    attempt?: string | undefined;
    sourceRefs?: string[];
    /** Same-run producer job's archive SHA-256; replaces provenance verification. */
    archiveSha256?: string | undefined;
}

export interface IRestoreTransferOptions {
    archive: string;
    destination: string;
    expected: IExpectedTransfer;
    desktop?: boolean;
    verify?: (file: string, workflow: string) => ITransferAttestation[];
}

export const TRANSFER_REPOSITORY: string;
export const BROWSER_WASM_ARCHIVE: string;
export const RELEASE_SHARED_ARCHIVE: string;
export const VERIFIED_WASM_RECEIPT: string;
export function checkoutIdentity(root: string, ref?: string): { commit: string; tree: string };
export function assertTransferredWasm(root: string): void;
export function assertTransferredWasmOutput(sourceRoot: string, outputRoot: string): void;
export function packWasmTransfer(root: string, archive: string, kind: TTransferKind, tag?: string | null): Promise<void>;
export function restoreWasmTransfer(options: IRestoreTransferOptions): Promise<{ producer: ITransferProducer }>;
