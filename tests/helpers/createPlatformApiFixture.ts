import type { IPlatformApi } from '@contracts/platformApi';
import type { TPlatformBackend } from '@contracts/platformDescriptorTypes';
import { PLATFORM_API_DESCRIPTOR } from '@contracts/platformApi';
import type { IPlatformMethodDescriptor, TPlatformMethodKind } from '@contracts/platformApiDescriptor';
import { isRecord } from '@contracts/runtimeGuards';
import { createDefaultPlatformApiFixtureMethod } from '@tests/helpers/createDefaultPlatformApiFixtureMethod';

type TDeepPartialValue<T> =
    NonNullable<T> extends (...args: never[]) => unknown ? T : NonNullable<T> extends object ? TDeepPartial<NonNullable<T>> : T;
type TRequiredKey<T, TKey extends keyof T> = Pick<T, TKey> extends Required<Pick<T, TKey>> ? true : false;

export type TDeepPartial<T> = {
    [TKey in keyof T]?: TRequiredKey<T, TKey> extends true ? TDeepPartialValue<T[TKey]> : TDeepPartialValue<T[TKey]> | undefined;
};

export type TPlatformApiFixtureOverrides = TDeepPartial<IPlatformApi>;

interface ICreatePlatformApiFixtureOptions<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides> {
    backend: TPlatformBackend;
    overrides?: TOverrides;
}

function setPath(root: Record<string, unknown>, path: readonly string[], value: unknown) {
    let owner = root;
    for (const segment of path.slice(0, -1)) {
        const current = owner[segment];
        if (isRecord(current)) {
            owner = current;
            continue;
        }
        const child: Record<string, unknown> = {};
        owner[segment] = child;
        owner = child;
    }
    owner[path.at(-1)!] = value;
}

function readPath(root: unknown, path: readonly string[]) {
    let value = root;
    for (const segment of path) {
        if (!isRecord(value)) {
            return undefined;
        }
        value = value[segment];
    }
    return value;
}

function deepMerge(target: Record<string, unknown>, overrides: unknown) {
    if (!isRecord(overrides)) {
        return target;
    }
    for (const [key, value] of Object.entries(overrides)) {
        const current = target[key];
        if (isRecord(current) && isRecord(value) && typeof current !== 'function' && typeof value !== 'function') {
            deepMerge(current, value);
            continue;
        }
        target[key] = value;
    }
    return target;
}

// Members preload and the browser API add beside the feature specs.
const PLATFORM_SUPPORT_METHODS: ReadonlyArray<[string, TPlatformMethodKind]> = [
    ['documentFiles.beginDocxFileStream', 'async'],
    ['documentFiles.writeDocxFileStreamChunk', 'async'],
    ['documentFiles.commitDocxFileStream', 'async'],
    ['documentFiles.cancelDocxFileStream', 'async'],
    ['settings.getDebugLogs', 'async'],
    ['settings.onDebugLog', 'event'],
    ['settings.rendererLog', 'void'],
    ['system.onShutdownSaveFlushRequest', 'event'],
    ['system.onWindowCloseRequest', 'event'],
    ['updates.onMenuCheckForUpdates', 'event'],
    ['windowTabs.notifyRendererReady', 'void'],
];

function createBasePlatformApiFixture() {
    const api: Record<string, unknown> = {};
    const methods: readonly IPlatformMethodDescriptor[] = [
        ...PLATFORM_API_DESCRIPTOR.methods,
        ...PLATFORM_SUPPORT_METHODS.map(([path, kind]) => ({
            path: path.split('.'),
            kind,
            required: { browser: true, electron: true },
            browserLazy: 'forwarded' as const,
        })),
    ];
    for (const descriptor of methods) {
        setPath(api, descriptor.path, createDefaultPlatformApiFixtureMethod(descriptor));
    }
    return api;
}

function assertPlatformApiFixture(
    api: Record<string, unknown>,
    backend: TPlatformBackend,
): asserts api is Record<string, unknown> & IPlatformApi {
    for (const descriptor of PLATFORM_API_DESCRIPTOR.methods) {
        if (!descriptor.required[backend] || descriptor.optionalWhenImplemented) {
            continue;
        }
        if (typeof readPath(api, descriptor.path) !== 'function') {
            throw new TypeError(`Missing platform API fixture method ${descriptor.path.join('.')}`);
        }
    }
}

export function createPlatformApiFixture<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides>({
    backend,
    overrides = {} as TOverrides,
}: ICreatePlatformApiFixtureOptions<TOverrides>): IPlatformApi & TOverrides {
    const api = createBasePlatformApiFixture();
    deepMerge(api, overrides);
    assertPlatformApiFixture(api, backend);
    return api as IPlatformApi & TOverrides;
}
