export type TPlatformBackend = 'electron' | 'browser';

export type TPlatformMethodKind = 'async' | 'event' | 'sync' | 'void';
export type TBrowserPlatformLazyMode = 'forwarded' | 'direct';

export interface IPlatformMethodDescriptor {
    readonly path: readonly string[];
    readonly kind: TPlatformMethodKind;
    readonly required: Readonly<Record<TPlatformBackend, boolean>>;
    readonly optionalWhenImplemented?: boolean;
    readonly browserLazy: TBrowserPlatformLazyMode;
}

export interface IPlatformApiDescriptor {
    readonly methods: readonly IPlatformMethodDescriptor[];
}
