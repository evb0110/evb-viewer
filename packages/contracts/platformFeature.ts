import type { IPlatformApiDescriptor, IPlatformMethodDescriptor, TPlatformBackend } from '@contracts/platformDescriptorTypes';
import {
    PLATFORM_FEATURE_TRANSPORTS,
    type IPlatformFeatureTransport,
    type TPlatformFeatureKey,
    type TPlatformFeatureTransports,
} from '@contracts/platformFeatureTransport';
import * as v from 'valibot';

export type TPlatformFeatureSchema<TOutput = unknown> = v.GenericSchema<unknown, TOutput>;
/**
 * Type-only carrier for trusted main-process IPC results that do not need a
 * runtime Valibot result schema. Preload forwards trusted main responses
 * without adding a second validation pass.
 */
export interface IPlatformResultType<TOutput = unknown> {
    readonly kind: 'type-only-result';
    readonly '~types'?: { readonly output: TOutput };
}
export type TPlatformResultSpec<TOutput = unknown> = TPlatformFeatureSchema<TOutput> | IPlatformResultType<TOutput>;
type TInferPlatformResult<TResult extends TPlatformResultSpec> =
    TResult extends IPlatformResultType<infer TOutput> ? TOutput : TResult extends TPlatformFeatureSchema ? v.InferOutput<TResult> : never;

export function platformResultType<TOutput>(): IPlatformResultType<TOutput> {
    return { kind: 'type-only-result' };
}
/** contextBridge proxies callbacks, but cannot transfer an AbortSignal. */
export type TPlatformIpcAbortSubscription = (onAbort: () => void) => () => void;
type TSchemaValue = ReturnType<JSON['parse']>;

type TPlatformBrowserSpec =
    | { method: string }
    | {
          unsupported: 'omitted';
          reason: 'unsupported-backend' | 'requires-native-backend' | 'not-implemented';
      };

const fail = (message: string): never => {
    throw new Error(message);
};

function assertFeatureTupleArity<T>(schema: TPlatformFeatureSchema<T>, value: unknown) {
    if (schema.type !== 'strict_tuple' || !('items' in schema)) {
        return;
    }
    const items: unknown = schema.items;
    if (!Array.isArray(items)) {
        return;
    }
    const tupleItems: readonly unknown[] = items;
    let minimum = tupleItems.length;
    while (minimum > 0) {
        const lastItem = tupleItems[minimum - 1];
        if (typeof lastItem !== 'object' || lastItem === null || !('type' in lastItem) || lastItem.type !== 'optional') {
            break;
        }
        minimum--;
    }
    const maximum = tupleItems.length;
    const received = Array.isArray(value) ? value.length : 0;
    if (!Array.isArray(value) || received < minimum || received > maximum) {
        const expected = minimum === maximum ? String(maximum) : `${minimum}-${maximum}`;
        throw new Error(`expected ${expected} arguments, received ${received}`);
    }
}

function parseFeatureSchema<T>(schema: TPlatformFeatureSchema<T>, value: unknown): T {
    assertFeatureTupleArity(schema, value);
    return v.parse(schema, value, { abortEarly: true });
}

function parseFeatureResult(spec: TPlatformResultSpec, value: unknown): unknown {
    if ('kind' in spec && spec.kind === 'type-only-result') {
        return value;
    }
    return parseFeatureSchema(spec, value);
}

type TForwardedPlatformMethod<
    TName extends string,
    TArgs extends TPlatformFeatureSchema<unknown[]>,
    TResult extends TPlatformResultSpec,
    TMain extends string,
    TOptional extends boolean | undefined,
> = {
    readonly kind: 'async';
    readonly ipc: {
        readonly args: TArgs;
        readonly result: TResult;
    };
    readonly main: {
        readonly method: TMain;
        readonly context: 'sender';
    };
    readonly browser: { readonly method: TName };
    readonly lazy: 'forwarded';
} & (TOptional extends true ? { readonly optionalWhenImplemented: true } : Record<never, never>);

interface IForwardedPlatformMethodDefinition {
    name: string;
    args: TPlatformFeatureSchema<unknown[]>;
    result: TPlatformResultSpec;
    main: string;
    optionalWhenImplemented?: boolean;
}

interface IWideForwardedPlatformMethod {
    kind: 'async';
    ipc: {
        args: TPlatformFeatureSchema<unknown[]>;
        result: TPlatformResultSpec;
    };
    main: {
        method: string;
        context: 'sender';
    };
    browser: { method: string };
    lazy: 'forwarded';
    optionalWhenImplemented?: boolean;
}

export function defineForwardedPlatformMethod<
    const TName extends string,
    const TArgs extends TPlatformFeatureSchema<unknown[]>,
    const TResult extends TPlatformResultSpec,
    const TMain extends string,
    const TOptional extends boolean | undefined = undefined,
>(definition: {
    name: TName;
    args: TArgs;
    result: TResult;
    main: TMain;
    optionalWhenImplemented?: TOptional;
}): TForwardedPlatformMethod<TName, TArgs, TResult, TMain, TOptional>;
export function defineForwardedPlatformMethod(definition: IForwardedPlatformMethodDefinition): IWideForwardedPlatformMethod;
export function defineForwardedPlatformMethod(definition: IForwardedPlatformMethodDefinition): IWideForwardedPlatformMethod {
    return {
        kind: 'async',
        ipc: {
            args: definition.args,
            result: definition.result,
        },
        main: {
            method: definition.main,
            context: 'sender',
        },
        browser: { method: definition.name },
        ...(definition.optionalWhenImplemented === true ? { optionalWhenImplemented: true } : {}),
        lazy: 'forwarded',
    };
}

export function defineForwardedPlatformEvent<const TName extends string, const TPayload extends TPlatformFeatureSchema>(definition: {
    name: TName;
    payload: TPayload;
}) {
    return {
        kind: 'event',
        payload: definition.payload,
        browser: { method: definition.name },
        lazy: 'forwarded',
    } as const;
}

type TReadonlyArrayInput<TInput> = TInput extends readonly unknown[] ? Readonly<TInput> : never;

type TPlatformIpcClientArgs<TArgs extends TPlatformFeatureSchema<unknown[]>> =
    unknown extends v.InferInput<TArgs> ? readonly unknown[] : TReadonlyArrayInput<v.InferInput<TArgs>>;

export interface IPlatformIpcMethodDefinition<
    TArgs extends TPlatformFeatureSchema<unknown[]> = TPlatformFeatureSchema<unknown[]>,
    TResult extends TPlatformResultSpec = TPlatformResultSpec,
> {
    kind: 'async' | 'void';
    ipc: {
        args: TArgs;
        result: TResult;
    };
    client?: { mapArgs: (...args: never[]) => TPlatformIpcClientArgs<TArgs> };
    main: {
        method: string;
        context: 'none' | 'sender';
    };
    browser: TPlatformBrowserSpec;
    required?: Partial<Record<TPlatformBackend, boolean>>;
    optionalWhenImplemented?: boolean;
    lazy: 'forwarded' | 'direct';
}

/** An IPC method bound to its transport channel by `definePlatformFeature`. */
export interface IPlatformIpcMethodSpec<
    TArgs extends TPlatformFeatureSchema<unknown[]> = TPlatformFeatureSchema<unknown[]>,
    TResult extends TPlatformResultSpec = TPlatformResultSpec,
> extends IPlatformIpcMethodDefinition<TArgs, TResult> {
    channel: string;
}

export interface IPlatformSyncMethodSpec<
    TArgs extends TPlatformFeatureSchema<unknown[]> = TPlatformFeatureSchema<unknown[]>,
    TResult extends TPlatformResultSpec = TPlatformResultSpec,
> {
    kind: 'sync';
    args: TArgs;
    result: TResult;
    browser: TPlatformBrowserSpec;
    required?: Partial<Record<TPlatformBackend, boolean>>;
    optionalWhenImplemented?: boolean;
    lazy: 'direct';
}

export interface IPlatformLocalMethodSpec<
    TArgs extends TPlatformFeatureSchema<unknown[]> = TPlatformFeatureSchema<unknown[]>,
    TResult extends TPlatformResultSpec = TPlatformResultSpec,
> {
    kind: 'async' | 'void';
    local: {
        args: TArgs;
        result: TResult;
    };
    browser: TPlatformBrowserSpec;
    required?: Partial<Record<TPlatformBackend, boolean>>;
    optionalWhenImplemented?: boolean;
    lazy: 'forwarded' | 'direct';
}

export type TPlatformMethodSpec = IPlatformIpcMethodSpec | IPlatformLocalMethodSpec | IPlatformSyncMethodSpec;
type TPlatformMethodDefinition = IPlatformIpcMethodDefinition | IPlatformLocalMethodSpec | IPlatformSyncMethodSpec;

export interface IPlatformEventDefinition<TPayload extends TPlatformFeatureSchema<TSchemaValue> = TPlatformFeatureSchema<TSchemaValue>> {
    kind: 'event';
    payload: TPayload;
    subscription?: {
        request: 'once-per-preload-event-channel';
        main: {
            method: string;
            context: 'sender';
        };
        replay?: {
            owner: 'ipc-progress-pump';
            mode: 'latest-per-key';
            key: (payload: v.InferOutput<TPayload>) => string;
            terminal: (payload: v.InferOutput<TPayload>) => boolean;
            intervalMs: number;
            terminalRetentionMs: number;
        };
    };
    browser: TPlatformBrowserSpec;
    required?: Partial<Record<TPlatformBackend, boolean>>;
    optionalWhenImplemented?: boolean;
    lazy: 'forwarded' | 'direct';
}

/** An event bound to its transport channel (and subscription channel) by `definePlatformFeature`. */
export interface IPlatformEventSpec<
    TPayload extends TPlatformFeatureSchema<TSchemaValue> = TPlatformFeatureSchema<TSchemaValue>,
> extends IPlatformEventDefinition<TPayload> {
    channel: string;
    subscription?: NonNullable<IPlatformEventDefinition<TPayload>['subscription']> & { channel: string };
}

type TMethods = Record<string, TPlatformMethodSpec>;
type TEvents = Record<string, IPlatformEventSpec>;
type TMethodDefinitions = Record<string, TPlatformMethodDefinition>;
type TEventDefinitions = Record<string, IPlatformEventDefinition>;

interface IFeatureInput<TKey extends TPlatformFeatureKey, TMethodMap extends TMethodDefinitions, TEventMap extends TEventDefinitions> {
    key: TKey;
    required: Record<TPlatformBackend, boolean>;
    methods: TMethodMap;
    events?: TEventMap;
}

type TTransportMember<TKey extends TPlatformFeatureKey, TName> = TPlatformFeatureTransports[TKey]['members'][TName &
    keyof TPlatformFeatureTransports[TKey]['members']];
type TMethodChannel<TEntry> = TEntry extends string ? TEntry : TEntry extends { readonly channel: infer C extends string } ? C : never;
type TBoundMethods<TKey extends TPlatformFeatureKey, M extends TMethodDefinitions> = {
    [K in keyof M]: M[K] extends IPlatformIpcMethodDefinition
        ? M[K] & { readonly channel: TMethodChannel<TTransportMember<TKey, K>> }
        : Extract<M[K], IPlatformLocalMethodSpec | IPlatformSyncMethodSpec>;
};
type TAsEvents<T> = T extends TEvents ? T : never;
type TBoundEvents<TKey extends TPlatformFeatureKey, E extends TEventDefinitions> = {
    [K in keyof E]: E[K] &
        (TTransportMember<TKey, K> extends { readonly event: infer C extends string } ? { readonly channel: C } : never) &
        (E[K] extends { subscription: object }
            ? TTransportMember<TKey, K> extends { readonly subscription: infer C extends string }
                ? { readonly subscription: { readonly channel: C } }
                : never
            : unknown);
};

type TPublicIpcMethodArgs<TSpec extends IPlatformIpcMethodSpec> = 'client' extends keyof TSpec
    ? undefined extends TSpec['client']
        ? [NonNullable<TSpec['client']>] extends [never]
            ? Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>
            : NonNullable<TSpec['client']> extends { mapArgs: (...args: infer TArgs) => unknown }
              ? TArgs & TPlatformIpcClientArgs<TSpec['ipc']['args']>
              : Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>
        : TSpec['client'] extends { mapArgs: (...args: infer TArgs) => unknown }
          ? TArgs
          : Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>
    : Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>;

type TPublicMethod<TSpec extends TPlatformMethodSpec> =
    TSpec extends IPlatformSyncMethodSpec<infer TArgs, infer TResult>
        ? (...args: v.InferOutput<TArgs>) => TInferPlatformResult<TResult>
        : TSpec extends IPlatformLocalMethodSpec<infer TArgs, infer TResult>
          ? (
                ...args: v.InferOutput<TArgs>
            ) => TSpec['kind'] extends 'async' ? Promise<TInferPlatformResult<TResult>> : TInferPlatformResult<TResult>
          : TSpec extends IPlatformIpcMethodSpec
            ? (
                  ...args: TPublicIpcMethodArgs<TSpec>
              ) => TSpec['kind'] extends 'async'
                  ? Promise<TInferPlatformResult<TSpec['ipc']['result']>>
                  : TInferPlatformResult<TSpec['ipc']['result']>
            : never;

type TRequiredCapabilityMethods<TMethodMap extends TMethods> = {
    [TKey in keyof TMethodMap as TMethodMap[TKey] extends { optionalWhenImplemented: true } ? never : TKey]: TPublicMethod<
        TMethodMap[TKey]
    >;
};
type TOptionalCapabilityMethods<TMethodMap extends TMethods> = {
    [TKey in keyof TMethodMap as TMethodMap[TKey] extends { optionalWhenImplemented: true } ? TKey : never]?: TPublicMethod<
        TMethodMap[TKey]
    >;
};
type TRequiredCapabilityEvents<TEventMap extends TEvents> = {
    [TKey in keyof TEventMap as TEventMap[TKey] extends { optionalWhenImplemented: true } ? never : TKey]: (
        callback: (payload: v.InferOutput<TEventMap[TKey]['payload']>) => void,
    ) => () => void;
};
type TOptionalCapabilityEvents<TEventMap extends TEvents> = {
    [TKey in keyof TEventMap as TEventMap[TKey] extends { optionalWhenImplemented: true } ? TKey : never]?: (
        callback: (payload: v.InferOutput<TEventMap[TKey]['payload']>) => void,
    ) => () => void;
};
type TCapability<TMethodMap extends TMethods, TEventMap extends TEvents> = TRequiredCapabilityMethods<TMethodMap> &
    TOptionalCapabilityMethods<TMethodMap> &
    TRequiredCapabilityEvents<TEventMap> &
    TOptionalCapabilityEvents<TEventMap>;

export type TFeatureCapability<T> = T extends IDefinedPlatformFeature<infer M, infer E> ? TCapability<M, E> : never;

type TMethodInvokeMap<M extends TMethods> = {
    [K in keyof M as M[K] extends IPlatformIpcMethodSpec ? M[K]['channel'] : never]: M[K] extends IPlatformIpcMethodSpec
        ? {
              args: Extract<v.InferOutput<M[K]['ipc']['args']>, unknown[]>;
              result: TInferPlatformResult<M[K]['ipc']['result']>;
          }
        : never;
};

type TDecodedPlatformResult<TResult extends TPlatformResultSpec> = TResult extends IPlatformResultType
    ? unknown
    : TResult extends TPlatformFeatureSchema
      ? v.InferOutput<TResult>
      : never;

type TDecodedMethodResultMap<M extends TMethods> = {
    [K in keyof M as M[K] extends IPlatformIpcMethodSpec ? M[K]['channel'] : never]: M[K] extends IPlatformIpcMethodSpec
        ? TDecodedPlatformResult<M[K]['ipc']['result']>
        : never;
};

type TSubscriptionInvokeMap<E extends TEvents> = {
    [K in keyof E as E[K]['subscription'] extends { channel: infer C extends string } ? C : never]: {
        args: [];
        result: undefined;
    };
};
type TFeatureCodecMap<M extends TMethods, E extends TEvents> = {
    [TChannel in keyof (TMethodInvokeMap<M> & TSubscriptionInvokeMap<E>)]: (TMethodInvokeMap<M> &
        TSubscriptionInvokeMap<E>)[TChannel] extends {
        args: infer TArgs extends unknown[];
        result: infer TResult;
    }
        ? {
              encodeArgs: (value: readonly unknown[]) => TArgs;
              decodeArgs: (value: readonly unknown[]) => TArgs;
              /**
               * Contract-test-only result decoder. Production preload and renderer
               * trust main-process responses without re-decoding them. Returns
               * `unknown` for `platformResultType` entries that carry no runtime
               * result schema.
               */
              decodeResult: (
                  value: unknown,
              ) => TChannel extends keyof TDecodedMethodResultMap<M> ? TDecodedMethodResultMap<M>[TChannel] : TResult;
          }
        : never;
};

export type TFeatureInvokeMap<T> =
    T extends IDefinedPlatformFeature<infer M, infer E> ? TMethodInvokeMap<M> & TSubscriptionInvokeMap<E> : never;

export type TFeatureEventMap<T> = T extends { events: infer E extends TEvents }
    ? { [K in keyof E as E[K]['channel']]: v.InferOutput<E[K]['payload']> }
    : never;

export interface IPlatformMainSenderContext<TSender, TSenderFrame = unknown> {
    sender: TSender;
    senderId: number;
    senderFrame?: TSenderFrame;
}

type TSender<TEvent> = TEvent extends { sender: infer S; senderFrame?: infer F }
    ? IPlatformMainSenderContext<S, F>
    : TEvent extends { sender: infer S }
      ? IPlatformMainSenderContext<S>
      : never;

type TMainMethod<TSpec extends IPlatformIpcMethodSpec, TEvent> = (
    ...args: TSpec['main']['context'] extends 'sender'
        ? [TSender<TEvent>, ...Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>]
        : Extract<v.InferOutput<TSpec['ipc']['args']>, unknown[]>
) => TInferPlatformResult<TSpec['ipc']['result']> | Promise<TInferPlatformResult<TSpec['ipc']['result']>>;

export type TFeatureMainBindings<T, TEvent> = T extends {
    methods: infer M extends TMethods;
    events: infer E extends TEvents;
}
    ? {
          [
              K in keyof M as M[K] extends IPlatformIpcMethodSpec
                  ? M[K] extends { main: { method: infer Name extends string } }
                      ? Name
                      : never
                  : never
          ]: M[K] extends IPlatformIpcMethodSpec ? TMainMethod<M[K], TEvent> : never;
      } & {
          [K in keyof E as E[K]['subscription'] extends { main: { method: infer Name extends string } } ? Name : never]: (
              context: TSender<TEvent>,
          ) => void;
      }
    : never;

export type TFeatureBrowserBindings<T> = TFeatureCapability<T>;
type TRequiredDirectBindings<M extends TMethods> = {
    [
        K in keyof M as M[K] extends IPlatformSyncMethodSpec | IPlatformLocalMethodSpec
            ? M[K] extends { optionalWhenImplemented: true }
                ? never
                : K
            : never
    ]: TPublicMethod<M[K]>;
};
type TOptionalDirectBindings<M extends TMethods> = {
    [
        K in keyof M as M[K] extends IPlatformSyncMethodSpec | IPlatformLocalMethodSpec
            ? M[K] extends { optionalWhenImplemented: true }
                ? K
                : never
            : never
    ]?: TPublicMethod<M[K]>;
};
export type TFeatureDirectBindings<T> = T extends { methods: infer M extends TMethods }
    ? TRequiredDirectBindings<M> & TOptionalDirectBindings<M>
    : never;
export type TFeatureSyncBindings<T> = TFeatureDirectBindings<T>;

type TFeatureInvokeChannels<M extends TMethods, E extends TEvents> = {
    readonly [K in keyof M as M[K] extends IPlatformIpcMethodSpec ? K : never]: M[K] extends IPlatformIpcMethodSpec
        ? M[K]['channel']
        : never;
} & {
    readonly [K in keyof E as E[K]['subscription'] extends { main: { method: infer Name extends string } } ? Name : never]: string;
};

type TFeatureEventChannels<E extends TEvents> = { readonly [K in keyof E]: E[K]['channel'] };

interface IPlatformFeatureCodec {
    encodeArgs: (value: readonly unknown[]) => unknown[];
    decodeArgs: (value: readonly unknown[]) => unknown[];
    /** Contract-test-only; production preload forwards trusted main responses directly. */
    decodeResult: (value: unknown) => unknown;
}

/** A transport row with its main-side schemas bound; preload reads only the row. */
export interface IDefinedPlatformFeature<
    M extends TMethods,
    E extends TEvents,
    TKey extends string = string,
> extends IPlatformFeatureTransport<TKey> {
    required: Record<TPlatformBackend, boolean>;
    methods: M;
    events: E;
    platformDescriptors: IPlatformApiDescriptor;
    invokeChannels: TFeatureInvokeChannels<M, E>;
    invokeChannelSet: ReadonlySet<string>;
    eventChannels: TFeatureEventChannels<E>;
    ipcCodecs: TFeatureCodecMap<M, E> & Readonly<Record<string, IPlatformFeatureCodec>>;
}

export type TAnyDefinedPlatformFeature = IDefinedPlatformFeature<TMethods, TEvents>;

type TIsUnion<T, TCopy = T> = T extends unknown ? ([TCopy] extends [T] ? false : true) : never;

type TInvalidPlatformMethodClient<TSpec> = TSpec extends {
    ipc: { args: infer TArgs extends TPlatformFeatureSchema<unknown[]> };
}
    ? 'client' extends keyof TSpec
        ? NonNullable<TSpec['client']> extends { mapArgs: (...args: never[]) => TPlatformIpcClientArgs<TArgs> }
            ? never
            : { client?: { mapArgs: (...args: never[]) => TPlatformIpcClientArgs<TArgs> } | undefined }
        : never
    : never;

type TCheckedPlatformMethodSpec<TSpec> = [TInvalidPlatformMethodClient<TSpec>] extends [never]
    ? TSpec
    : [TIsUnion<TSpec>] extends [false]
      ? TInvalidPlatformMethodClient<TSpec>
      : never;

type TCheckedPlatformMethodMap<M extends TMethodDefinitions> = {
    [K in keyof M]: TCheckedPlatformMethodSpec<M[K]>;
};

/**
 * Binds main-side schemas to the schema-free transport row under `key`. Every
 * member must appear in the row the same way (IPC method, direct member, or
 * event with or without a subscription), and every row member must be defined.
 */
export function definePlatformFeature<
    const TKey extends TPlatformFeatureKey,
    const M extends TMethodDefinitions & TCheckedPlatformMethodMap<M>,
    const E extends TEventDefinitions = Record<never, never>,
>(definition: IFeatureInput<TKey, M, E>): IDefinedPlatformFeature<TBoundMethods<TKey, M>, TAsEvents<TBoundEvents<TKey, E>>, TKey>;
export function definePlatformFeature(
    definition: IFeatureInput<TPlatformFeatureKey, TMethodDefinitions, TEventDefinitions>,
): TAnyDefinedPlatformFeature {
    const transport: IPlatformFeatureTransport = PLATFORM_FEATURE_TRANSPORTS[definition.key];
    const definedEvents = definition.events ?? {};
    const mismatch = (name: string): never => fail(`Platform feature ${definition.key}.${name} does not match its transport`);
    const transportMember = (name: string) =>
        (Object.hasOwn(transport.members, name) ? transport.members[name] : undefined) ?? mismatch(name);
    for (const name of Object.keys(transport.members)) {
        if (!Object.hasOwn(definition.methods, name) && !Object.hasOwn(definedEvents, name)) {
            mismatch(name);
        }
    }
    const boundMethods: TMethods = {};
    const events: TEvents = {};
    const invokeChannels: Record<string, string> = {};
    const eventChannels: Record<string, string> = {};
    const ipcCodecs: Record<string, IPlatformFeatureCodec> = {};
    const methods: IPlatformMethodDescriptor[] = [];
    const addDescriptor = (
        name: string,
        spec: {
            kind: IPlatformMethodDescriptor['kind'];
            lazy: 'forwarded' | 'direct';
            required?: Partial<Record<TPlatformBackend, boolean>>;
            optionalWhenImplemented?: boolean;
        },
    ) => {
        methods.push({
            path: [...transport.path, name],
            kind: spec.kind,
            required: {
                ...definition.required,
                ...spec.required,
            },
            ...(spec.optionalWhenImplemented ? { optionalWhenImplemented: true } : {}),
            browserLazy: spec.lazy,
        });
    };
    for (const [name, spec] of Object.entries(definition.methods)) {
        const entry = transportMember(name);
        addDescriptor(name, spec);
        if (spec.kind === 'sync' || 'local' in spec) {
            if (
                typeof entry === 'string' ||
                !('direct' in entry) ||
                (entry.optional === true) !== (spec.optionalWhenImplemented === true)
            ) {
                mismatch(name);
            }
            boundMethods[name] = spec;
            continue;
        }
        const channel = typeof entry === 'string' ? entry : 'channel' in entry ? entry.channel : mismatch(name);
        boundMethods[name] = { ...spec, channel };
        invokeChannels[name] = channel;
        ipcCodecs[channel] = {
            encodeArgs: (value) => parseFeatureSchema(spec.ipc.args, value),
            decodeArgs: (value) => parseFeatureSchema(spec.ipc.args, value),
            decodeResult: (value) => parseFeatureResult(spec.ipc.result, value),
        };
    }
    for (const [name, spec] of Object.entries(definedEvents)) {
        const entry = transportMember(name);
        if (typeof entry === 'string' || !('event' in entry) || (entry.subscription === undefined) !== (spec.subscription === undefined)) {
            return mismatch(name);
        }
        addDescriptor(name, spec);
        eventChannels[name] = entry.event;
        const { subscription, ...eventSpec } = spec;
        if (subscription === undefined || entry.subscription === undefined) {
            events[name] = { ...eventSpec, channel: entry.event };
            continue;
        }
        events[name] = { ...eventSpec, channel: entry.event, subscription: { ...subscription, channel: entry.subscription } };
        invokeChannels[subscription.main.method] = entry.subscription;
        const noArgs = v.strictTuple([]);
        const undefinedResult = v.undefined();
        ipcCodecs[entry.subscription] = {
            encodeArgs: (value) => parseFeatureSchema(noArgs, value),
            decodeArgs: (value) => parseFeatureSchema(noArgs, value),
            decodeResult: (value) => parseFeatureSchema(undefinedResult, value),
        };
    }
    return {
        ...transport,
        required: definition.required,
        methods: boundMethods,
        events,
        platformDescriptors: { methods },
        invokeChannels,
        invokeChannelSet: new Set(Object.values(invokeChannels)),
        eventChannels,
        ipcCodecs: Object.assign({}, ipcCodecs),
    };
}
