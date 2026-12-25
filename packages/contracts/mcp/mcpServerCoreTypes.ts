import type { IAgentTabSnapshot, IAgentWorkspaceSnapshot, TAgentCommand } from '@contracts/agent';
import type { ISearchMatchOptions } from '@contracts/search';
import type { TTabId } from '@contracts/windowTabs';

export interface IAgentDocumentSearchOptions extends ISearchMatchOptions {
    query: string;
    maxResults?: number;
    pages?: number[];
}

export interface IAgentDocumentPageReadOptions {
    pages: number[];
    maxCharsPerPage?: number;
}

export interface IAgentDocumentTextOperationInput<TOptions> {
    tab: IAgentTabSnapshot;
    options: TOptions;
}

export interface ILocalMcpServerIdentity {
    name: string;
    title: string;
    appName: string;
    version: string;
    isPackaged: boolean;
    userDataPath: string | null;
    host: string;
    port: number;
}

export interface ILocalMcpServerDescriptor {
    name: string;
    title: string;
    host: string;
    port: number;
    url: string;
}

export type TMcpCallerKind = 'internal' | 'external';

export interface IProcessMcpRequestOptions {
    identity: ILocalMcpServerIdentity;
    callerKind?: TMcpCallerKind;
    getDefaultTabId?: () => TTabId | null;
    getWorkspaceSnapshot(windowId?: number): Promise<IAgentWorkspaceSnapshot>;
    runCommand(command: TAgentCommand, windowId?: number, signal?: AbortSignal): Promise<Record<string, unknown>>;
    inspectDocumentText?(
        input: IAgentDocumentTextOperationInput<Record<never, never>>,
        windowId?: number,
        signal?: AbortSignal,
    ): Promise<Record<string, unknown>>;
    searchDocument?(
        input: IAgentDocumentTextOperationInput<IAgentDocumentSearchOptions>,
        windowId?: number,
        signal?: AbortSignal,
    ): Promise<Record<string, unknown>>;
    readDocumentPages?(
        input: IAgentDocumentTextOperationInput<IAgentDocumentPageReadOptions>,
        windowId?: number,
        signal?: AbortSignal,
    ): Promise<Record<string, unknown>>;
}
