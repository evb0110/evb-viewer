import type { IPlatformApi } from '@contracts/platformApi';
import type { IUpdatesCapability } from '@contracts/updatesPlatformFeature';
import { isRecord } from '@contracts/runtimeGuards';
import {
    createDefaultPlatformApiFixtureMethod,
    type TPlatformFixtureMethodKind,
} from '@tests/helpers/createDefaultPlatformApiFixtureMethod';

type TDeepPartialValue<T> =
    NonNullable<T> extends (...args: never[]) => unknown ? T : NonNullable<T> extends object ? TDeepPartial<NonNullable<T>> : T;
type TRequiredKey<T, TKey extends keyof T> = Pick<T, TKey> extends Required<Pick<T, TKey>> ? true : false;

export type TDeepPartial<T> = {
    [TKey in keyof T]?: TRequiredKey<T, TKey> extends true ? TDeepPartialValue<T[TKey]> : TDeepPartialValue<T[TKey]> | undefined;
};

export type TPlatformApiFixtureOverrides = TDeepPartial<IPlatformApi>;

interface ICreatePlatformApiFixtureOptions<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides> {
    overrides?: TOverrides;
}

const CAPABILITY_NAMES = [
    'documentPicker',
    'documentOpen',
    'documentWorkingCopy',
    'documentFiles',
    'documentPdf',
    'documentRecentFiles',
    'documentWindow',
    'documentMenu',
    'pageOps',
    'imageExport',
    'ocr',
    'scanCleanup',
    'search',
    'djvu',
    'settings',
    'system',
    'updates',
    'windowTabs',
    'shell',
    'host',
] as const satisfies ReadonlyArray<keyof IPlatformApi>;

const SYNC_METHODS = new Set(['getPathForFile', 'getPathsForFiles', 'getSupport']);
const VOID_METHODS = new Set(['rendererLog', 'notifyRendererReady']);
const IGNORED_PROPS = new Set(['then', 'toJSON', '$$typeof']);

function inferMethodKind(name: string): TPlatformFixtureMethodKind {
    if (/^on[A-Z]/u.test(name)) {
        return 'event';
    }
    if (SYNC_METHODS.has(name)) {
        return 'sync';
    }
    if (VOID_METHODS.has(name)) {
        return 'void';
    }
    return 'async';
}

function createCapabilityProxy(prefix: string, seed: Record<string, unknown> = {}) {
    const deleted = new Set<string>();
    const ensureMethod = (target: Record<string, unknown>, prop: string | symbol) => {
        if (typeof prop !== 'string' || prop in target || deleted.has(prop) || IGNORED_PROPS.has(prop) || prop.startsWith('__')) {
            return;
        }
        target[prop] = createDefaultPlatformApiFixtureMethod(`${prefix}.${prop}`, inferMethodKind(prop));
    };
    return new Proxy(seed, {
        get(target, prop, receiver) {
            ensureMethod(target, prop);
            return Reflect.get(target, prop, receiver);
        },
        getOwnPropertyDescriptor(target, prop) {
            ensureMethod(target, prop);
            return Reflect.getOwnPropertyDescriptor(target, prop);
        },
        set(target, prop, value, receiver) {
            if (typeof prop === 'string') {
                deleted.delete(prop);
            }
            return Reflect.set(target, prop, value, receiver);
        },
        deleteProperty(target, prop) {
            if (typeof prop === 'string') {
                deleted.add(prop);
            }
            return Reflect.deleteProperty(target, prop);
        },
    });
}

function deepMerge(target: Record<string, unknown>, overrides: unknown) {
    if (!isRecord(overrides)) {
        return target;
    }
    for (const [key, value] of Object.entries(overrides)) {
        if (isRecord(value) && typeof value !== 'function') {
            const current = target[key];
            if (isRecord(current) && typeof current !== 'function') {
                deepMerge(current, value);
                continue;
            }
        }
        target[key] = value;
    }
    return target;
}

function createBasePlatformApiFixture() {
    const api: Record<string, unknown> = {};
    for (const name of CAPABILITY_NAMES) {
        api[name] =
            name === 'documentRecentFiles'
                ? createCapabilityProxy(name, { recentFiles: createCapabilityProxy(`${name}.recentFiles`) })
                : createCapabilityProxy(name);
    }
    return api;
}

export function createPlatformApiFixture<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides>({
    overrides = {} as TOverrides,
}: ICreatePlatformApiFixtureOptions<TOverrides> = {}): IPlatformApi & { updates: IUpdatesCapability } & NoInfer<TOverrides> {
    const api = createBasePlatformApiFixture();
    deepMerge(api, overrides);
    return api as unknown as IPlatformApi & { updates: IUpdatesCapability } & NoInfer<TOverrides>;
}
