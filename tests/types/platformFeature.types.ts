import * as v from 'valibot';
import { definePlatformFeature, type TFeatureCapability } from '@contracts/platformFeature';

const defaultedOptionsSchema = v.pipe(
    v.object({
        flag: v.optional(v.boolean()),
    }),
    v.transform((options) => ({
        flag: options.flag ?? false,
    })),
);

const mixedScalarOrTupleSchema = v.pipe(
    v.union([v.string(), v.strictTuple([v.string()])]),
    v.transform((value): [string] => (typeof value === 'string' ? [value] : value)),
);

const validFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.string(), defaultedOptionsSchema]),
                result: v.boolean(),
            },
            client: {
                mapArgs: (id: string, flag?: boolean): [string, { flag?: boolean }] => [
                    id,
                    ...(flag === undefined ? ([{}] as const) : ([{ flag }] as const)),
                ],
            },
            main: {
                method: 'run',
                context: 'none',
            },
            browser: { method: 'run' },
            lazy: 'forwarded',
        },
        runReadonlyTuple: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.string()]),
                result: v.boolean(),
            },
            client: {
                mapArgs: (id: string): readonly [string] => [id],
            },
            main: {
                method: 'runReadonlyTuple',
                context: 'none',
            },
            browser: { method: 'runReadonlyTuple' },
            lazy: 'forwarded',
        },
        runMixedInput: {
            kind: 'async',
            ipc: {
                args: mixedScalarOrTupleSchema,
                result: v.boolean(),
            },
            client: {
                mapArgs: (id: string): [string] => [id],
            },
            main: {
                method: 'runMixedInput',
                context: 'none',
            },
            browser: { method: 'runMixedInput' },
            lazy: 'forwarded',
        },
    },
});

export type TValidFeatureCapability = TFeatureCapability<typeof validFeature>;
export const verifyValidCapability: TValidFeatureCapability['run'] = async (_id: string, _flag?: boolean) => true;

export const invalidArrayMapperFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.string()]),
                result: v.boolean(),
            },
            client: {
                // @ts-expect-error array return type does not satisfy fixed-arity wire tuple
                mapArgs: (id: string) => [id],
            },
            main: {
                method: 'run',
                context: 'none',
            },
            browser: { method: 'run' },
            lazy: 'forwarded',
        },
    },
});

export const invalidTypeMapperFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.string()]),
                result: v.boolean(),
            },
            client: {
                // @ts-expect-error wire tuple element type mismatch must be rejected
                mapArgs: (count: number): [number] => [count],
            },
            main: {
                method: 'run',
                context: 'none',
            },
            browser: { method: 'run' },
            lazy: 'forwarded',
        },
    },
});

export const invalidMixedInputFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: {
            kind: 'async',
            ipc: {
                args: mixedScalarOrTupleSchema,
                result: v.boolean(),
            },
            client: {
                // @ts-expect-error mixed scalar-or-tuple schema must still enforce its tuple branch
                mapArgs: (): [boolean] => [true],
            },
            main: {
                method: 'run',
                context: 'none',
            },
            browser: { method: 'run' },
            lazy: 'forwarded',
        },
    },
});

const optionalInvalidClientSpec: {
    readonly kind: 'async';
    readonly ipc: {
        readonly args: v.StrictTupleSchema<readonly [v.StringSchema<undefined>], undefined>;
        readonly result: v.BooleanSchema<undefined>;
    };
    readonly client?: { readonly mapArgs: () => [boolean] };
    readonly main: {
        readonly method: 'run';
        readonly context: 'none';
    };
    readonly browser: { readonly method: 'run' };
    readonly lazy: 'forwarded';
} = {
    kind: 'async',
    ipc: {
        args: v.strictTuple([v.string()]),
        result: v.boolean(),
    },
    client: {
        mapArgs: () => [true],
    },
    main: {
        method: 'run',
        context: 'none',
    },
    browser: { method: 'run' },
    lazy: 'forwarded',
};

export const optionalInvalidClientFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        // @ts-expect-error optional client.mapArgs must still be checked against ipc.args
        run: optionalInvalidClientSpec,
    },
});

const swappedUnionA = {
    kind: 'async',
    ipc: {
        args: v.strictTuple([v.string()]),
        result: v.boolean(),
    },
    client: {
        mapArgs: (): [boolean] => [true],
    },
    main: {
        method: 'run',
        context: 'none',
    },
    browser: { method: 'run' },
    lazy: 'forwarded',
} as const;

const swappedUnionB = {
    kind: 'async',
    ipc: {
        args: v.strictTuple([v.boolean()]),
        result: v.boolean(),
    },
    client: {
        mapArgs: (): [string] => ['bad'],
    },
    main: {
        method: 'run',
        context: 'none',
    },
    browser: { method: 'run' },
    lazy: 'forwarded',
} as const;

export const swappedUnionFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        // @ts-expect-error union descriptors cannot borrow each other's mapper return types
        run: Math.random() > 0.5 ? swappedUnionA : swappedUnionB,
    },
});

const optionalReadonlyMapperSpec: {
    readonly kind: 'async';
    readonly ipc: {
        readonly args: v.StrictTupleSchema<readonly [v.StringSchema<undefined>], undefined>;
        readonly result: v.BooleanSchema<undefined>;
    };
    readonly client?: { readonly mapArgs: (page: number) => readonly [string] };
    readonly main: {
        readonly method: 'run';
        readonly context: 'none';
    };
    readonly browser: { readonly method: 'run' };
    readonly lazy: 'forwarded';
} = {
    kind: 'async',
    ipc: {
        args: v.strictTuple([v.string()]),
        result: v.boolean(),
    },
    client: {
        mapArgs: (page: number): readonly [string] => [page.toFixed(0)],
    },
    main: {
        method: 'run',
        context: 'none',
    },
    browser: { method: 'run' },
    lazy: 'forwarded',
};

const optionalReadonlyMapperFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: optionalReadonlyMapperSpec,
    },
});

export function verifyOptionalReadonlyMapperCapability(capability: TFeatureCapability<typeof optionalReadonlyMapperFeature>) {
    // @ts-expect-error optional client.mapArgs taking number must not expose string-only wire args
    void capability.run('1');
    // @ts-expect-error omitted client branch requires string wire args, so number is also unsafe
    void capability.run(1);
}

const numberToStringWireArgs = v.pipe(
    v.strictTuple([v.number()]),
    v.transform(([value]): [string] => [String(value)]),
);

const optionalTransformMapperSpec: {
    readonly kind: 'async';
    readonly ipc: {
        readonly args: typeof numberToStringWireArgs;
        readonly result: v.BooleanSchema<undefined>;
    };
    readonly client?: { readonly mapArgs: (value: string) => readonly [number] };
    readonly main: {
        readonly method: 'run';
        readonly context: 'none';
    };
    readonly browser: { readonly method: 'run' };
    readonly lazy: 'forwarded';
} = {
    kind: 'async',
    ipc: {
        args: numberToStringWireArgs,
        result: v.boolean(),
    },
    client: {
        mapArgs: (value: string): readonly [number] => [Number(value)],
    },
    main: {
        method: 'run',
        context: 'none',
    },
    browser: { method: 'run' },
    lazy: 'forwarded',
};

const optionalTransformMapperFeature = definePlatformFeature({
    key: 'shell',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        run: optionalTransformMapperSpec,
    },
});

export function verifyOptionalTransformMapperCapability(capability: TFeatureCapability<typeof optionalTransformMapperFeature>) {
    // @ts-expect-error omitted mapper sends args raw to wire input ([number]), so string must be rejected
    void capability.run('abc');
    // @ts-expect-error present mapper expects string, so number must also be rejected
    void capability.run(123);
}
