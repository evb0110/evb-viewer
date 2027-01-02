export interface IShutdownSaveFlushResponse {
    dirtyWorkingCopyPaths?: string[];
    flushedWorkingCopyPaths?: string[];
    hasRunningOperation?: boolean;
}

export interface ISystemCapability {
    onShutdownSaveFlushRequest: (callback: () => Promise<IShutdownSaveFlushResponse> | IShutdownSaveFlushResponse) => () => void;
}
