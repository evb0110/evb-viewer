import { isRecord } from '@contracts/runtimeGuards';

export type TLogData = Record<string, unknown>;

export interface ILogDataLimits {
    readonly maxDepth: number;
    readonly maxNodes: number;
    readonly maxStringChars: number;
    readonly maxArrayItems: number;
    readonly maxObjectKeys: number;
}

export const DEFAULT_LOG_DATA_LIMITS: ILogDataLimits = {
    maxDepth: 4,
    maxNodes: 256,
    maxStringChars: 4_000,
    maxArrayItems: 20,
    maxObjectKeys: 40,
};

interface INormalizeState {
    readonly limits: ILogDataLimits;
    remainingNodes: number;
    readonly seen: WeakSet<object>;
}

function clampLogString(value: string, maxChars: number) {
    return value.length <= maxChars ? value : `${value.slice(0, maxChars)}…(+${value.length - maxChars} chars)`;
}

const SERIALIZED_ERROR_KEYS = new Set(['name', 'message', 'stack', 'code', 'cause']);

function isErrorLike(value: object): value is {
    name: string;
    message: string;
    stack?: string;
    cause?: unknown;
    code?: unknown;
} {
    if (value instanceof Error) {
        return true;
    }
    // A serialized error that crossed IPC is a plain {name, message, stack}.
    // Any other key (for example an errorId merged in by BrowserLogger) makes
    // it an ordinary object whose fields must all survive.
    return (
        isRecord(value) &&
        typeof value.name === 'string' &&
        typeof value.message === 'string' &&
        typeof value.stack === 'string' &&
        Object.keys(value).every((key) => SERIALIZED_ERROR_KEYS.has(key))
    );
}

function normalizeErrorLike(
    value: {
        name: string;
        message: string;
        stack?: string;
        cause?: unknown;
        code?: unknown;
    },
    depth: number,
    state: INormalizeState,
) {
    const normalized: TLogData = {
        name: value.name,
        message: clampLogString(value.message, state.limits.maxStringChars),
    };
    if (typeof value.code === 'string' || typeof value.code === 'number') {
        normalized.code = value.code;
    }
    if (typeof value.stack === 'string') {
        normalized.stack = clampLogString(value.stack, state.limits.maxStringChars);
    }
    if (value.cause !== undefined) {
        normalized.cause = normalizeLogValue(value.cause, depth + 1, state);
    }
    return normalized;
}

function normalizeLogValue(value: unknown, depth: number, state: INormalizeState): unknown {
    if (value === null || value === undefined) {
        return value ?? null;
    }
    switch (typeof value) {
        case 'string':
            return clampLogString(value, state.limits.maxStringChars);
        case 'number':
            return Number.isFinite(value) ? value : String(value);
        case 'boolean':
            return value;
        case 'bigint':
            return `${value.toString()}n`;
        case 'symbol':
            return value.toString();
        case 'function':
            return `[Function ${value.name || 'anonymous'}]`;
        case 'undefined':
            return null;
        case 'object':
            break;
    }

    const objectValue = value;
    if (state.remainingNodes <= 0) {
        return '[Truncated]';
    }
    if (objectValue instanceof Date) {
        return Number.isFinite(objectValue.getTime()) ? objectValue.toISOString() : 'Invalid Date';
    }
    if (objectValue instanceof RegExp) {
        return String(objectValue);
    }
    if (ArrayBuffer.isView(objectValue)) {
        return `[${objectValue.constructor.name}(${objectValue.byteLength})]`;
    }
    if (objectValue instanceof ArrayBuffer) {
        return `[ArrayBuffer(${objectValue.byteLength})]`;
    }
    if (state.seen.has(objectValue)) {
        return '[Circular]';
    }
    if (isErrorLike(objectValue)) {
        state.remainingNodes -= 1;
        state.seen.add(objectValue);
        try {
            return normalizeErrorLike(objectValue, depth, state);
        } finally {
            state.seen.delete(objectValue);
        }
    }
    if (depth >= state.limits.maxDepth) {
        return Array.isArray(objectValue) ? `[Array(${objectValue.length})]` : '[Object]';
    }

    state.remainingNodes -= 1;
    state.seen.add(objectValue);
    try {
        if (Array.isArray(objectValue)) {
            const items = objectValue.slice(0, state.limits.maxArrayItems).map((item) => normalizeLogValue(item, depth + 1, state));
            if (objectValue.length > state.limits.maxArrayItems) {
                items.push(`[+${objectValue.length - state.limits.maxArrayItems} more]`);
            }
            return items;
        }
        if (objectValue instanceof Map) {
            return normalizeLogValue(Object.fromEntries(objectValue), depth, state);
        }
        if (objectValue instanceof Set) {
            return normalizeLogValue([...objectValue], depth, state);
        }

        const normalized: TLogData = {};
        let keyCount = 0;
        let droppedKeys = 0;
        for (const key of Object.keys(objectValue)) {
            if (keyCount >= state.limits.maxObjectKeys) {
                droppedKeys += 1;
                continue;
            }
            const entry: unknown = Reflect.get(objectValue, key);
            if (entry === undefined) {
                continue;
            }
            normalized[key] = normalizeLogValue(entry, depth + 1, state);
            keyCount += 1;
        }
        if (droppedKeys > 0) {
            normalized['…'] = `+${droppedKeys} keys`;
        }
        return normalized;
    } catch {
        return '[Unreadable]';
    } finally {
        state.seen.delete(objectValue);
    }
}

/**
 * Converts arbitrary caller data into a bounded JSON-safe object. A non-object
 * value is wrapped as `{value}` so every record's `data` has one shape.
 */
export function toLogData(value: unknown, limits: ILogDataLimits = DEFAULT_LOG_DATA_LIMITS): TLogData | undefined {
    if (value === undefined) {
        return undefined;
    }
    const normalized = normalizeLogValue(value, 0, {
        limits,
        remainingNodes: limits.maxNodes,
        seen: new WeakSet<object>(),
    });
    if (isRecord(normalized)) {
        return Object.keys(normalized).length > 0 ? normalized : undefined;
    }
    return { value: normalized };
}

const BARE_LOG_VALUE_PATTERN = /^[^\s"'=\\]+$/u;

export function formatLogValue(value: unknown): string {
    if (typeof value === 'string') {
        return value.length > 0 && BARE_LOG_VALUE_PATTERN.test(value) ? value : JSON.stringify(value);
    }
    if (typeof value === 'number' || typeof value === 'boolean' || value === null) {
        return String(value);
    }
    try {
        return JSON.stringify(value) ?? '[Unserializable]';
    } catch {
        return '[Unserializable]';
    }
}

/** Formats data as `key=value` pairs; nested values stay compact JSON. */
export function formatLogData(data: TLogData | undefined, maxChars = Number.POSITIVE_INFINITY) {
    if (!data) {
        return '';
    }
    const text = Object.entries(data)
        .map(([key, value]) => `${key}=${formatLogValue(value)}`)
        .join(' ');
    return text.length > maxChars ? `${text.slice(0, maxChars)}…` : text;
}
