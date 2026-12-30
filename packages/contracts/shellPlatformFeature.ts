export interface IShellCapability {
    openExternal: (url: string) => Promise<void>;
}
