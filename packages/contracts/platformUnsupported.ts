export type TPlatformUnsupportedReason =
    'unsupported-backend' | 'missing-browser-permission' | 'user-canceled' | 'not-implemented' | 'requires-native-backend';

export interface IPlatformUnsupportedResult {
    readonly ok: false;
    readonly reason: TPlatformUnsupportedReason;
    readonly message?: string;
}
