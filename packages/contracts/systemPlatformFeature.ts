export interface IShutdownSaveFlushResponse {
    dirtyWorkingCopyPaths?: string[];
    flushedWorkingCopyPaths?: string[];
}

export interface ISystemCapability {
    onShutdownSaveFlushRequest: (callback: () => Promise<IShutdownSaveFlushResponse> | IShutdownSaveFlushResponse) => () => void;
}
