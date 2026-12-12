/**
 * The one privacy boundary for Sentry reports from main, renderer and the
 * hosted browser build. It keeps an allowlist of event fields and rewrites
 * free text so that no local path, file name, URL, quoted value or document
 * text leaves the machine. Free-form messages become stable labels. Breadcrumbs,
 * request data, user data, extra data,
 * local variables, source context and attachments are never sent.
 */

type TRecord = Record<string, unknown>;
/** Accepts a value or rejects it; every kept field has one, so no SDK value is copied unchecked. */
type TFieldCheck = (value: unknown) => boolean;

const matches =
    (pattern: RegExp): TFieldCheck =>
    (value) =>
        typeof value === 'string' && pattern.test(value);
const isBoolean: TFieldCheck = (value) => typeof value === 'boolean';
const isFiniteNumber: TFieldCheck = (value) => typeof value === 'number' && Number.isFinite(value);
const isLineNumber: TFieldCheck = (value) => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;

const oneOf =
    (values: readonly string[]): TFieldCheck =>
    (value) =>
        typeof value === 'string' && values.includes(value);
/** An EVB Viewer version: a release, or a release plus the commit it was built from. */
const APP_VERSION = String.raw`\d{1,9}(?:\.\d{1,9}){0,3}(?:\+[0-9a-f]{7,40})?`;
const isAppVersion = matches(new RegExp(`^${APP_VERSION}$`, 'u'));
/** A numeric runtime or OS version, with a kernel-style build suffix at most. */
const isSystemVersion = matches(/^v?\d{1,9}(?:\.\d{1,9}){0,4}(?:-\d{1,6})?(?:-[a-z]{1,16})?$/u);
const isPackageVersion = matches(/^\d{1,9}\.\d{1,9}\.\d{1,9}(?:-[a-z]{1,16}\.\d{1,9})?$/u);
const isHexAddress = matches(/^0x[0-9a-fA-F]{1,16}$/u);
/** Names come from fixed lists: an SDK-reported name is otherwise free text. */
const isOsName = oneOf([
    'Android',
    'ChromeOS',
    'Chrome OS',
    'Debian',
    'Fedora',
    'iOS',
    'iPadOS',
    'Linux',
    'Mac OS X',
    'macOS',
    'Ubuntu',
    'Windows',
]);
const isBrowserName = oneOf([
    'Brave',
    'Chrome',
    'Chrome Headless',
    'Chromium',
    'Edge',
    'Electron',
    'Firefox',
    'HeadlessChrome',
    'Mobile Safari',
    'Opera',
    'Safari',
    'Samsung Internet',
    'Vivaldi',
]);
const isRuntimeName = oneOf(['browser', 'bun', 'deno', 'Electron', 'node']);

const KEPT_EVENT_FIELDS: Record<string, TFieldCheck> = {
    event_id: matches(/^[0-9a-f]{32}$/u),
    timestamp: isFiniteNumber,
    level: matches(/^(?:fatal|error|warning|log|info|debug)$/u),
    platform: matches(/^[a-z]{1,32}$/u),
    release: matches(new RegExp(`^evb-viewer-(?:desktop|web)@${APP_VERSION}$`, 'u')),
    dist: isAppVersion,
    environment: matches(/^[a-z][a-z0-9_-]{0,31}$/u),
};
const KEPT_CONTEXT_FIELDS: Record<string, Record<string, TFieldCheck>> = {
    app: { app_version: isAppVersion },
    browser: { name: isBrowserName, version: isSystemVersion },
    os: { name: isOsName, version: isSystemVersion },
    runtime: { name: isRuntimeName, version: isSystemVersion },
};
/**
 * A JavaScript function name as V8 and the SDK print it: dotted identifiers,
 * `<anonymous>` and the `new `/`async ` prefixes. Spaces elsewhere, slashes,
 * colons and quotes are what a path or a message needs, so they are refused.
 */
const FUNCTION_NAME_PATTERN = /^(?:(?:new|async) )?[A-Za-z_$][\w$]{0,127}(?:\.(?:<anonymous>|<computed>|[A-Za-z_$][\w$]{0,127})){0,8}$/u;
const KEPT_FRAME_FIELDS: Record<string, TFieldCheck> = {
    function: matches(FUNCTION_NAME_PATTERN),
    lineno: isLineNumber,
    colno: isLineNumber,
    in_app: isBoolean,
    platform: matches(/^[a-z]{1,32}$/u),
    instruction_addr: isHexAddress,
};
const KEPT_MECHANISM_FIELDS: Record<string, TFieldCheck> = {
    type: matches(/^[a-z][a-z0-9_.]{0,63}$/u),
    handled: isBoolean,
};
const KEPT_DEBUG_IMAGE_FIELDS: Record<string, TFieldCheck> = {
    type: matches(/^[a-z][a-z0-9_]{0,31}$/u),
    debug_id: matches(/^[0-9a-fA-F]{8}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{12}(?:-?[0-9a-fA-F]{1,8})?$/u),
    code_id: matches(/^[0-9a-fA-F]{1,64}$/u),
    image_addr: isHexAddress,
    image_size: isLineNumber,
    arch: matches(/^[a-z0-9_]{1,16}$/u),
};
const KEPT_SDK_FIELDS: Record<string, TFieldCheck> = {
    name: matches(/^sentry\.[a-z]+(?:\.[a-z]+){0,4}$/u),
    version: isPackageVersion,
};
const SDK_PACKAGE_NAME = matches(/^npm:@sentry\/[a-z][a-z-]{0,63}$/u);
const SDK_INTEGRATION_NAME = matches(/^[A-Z][A-Za-z0-9]{0,63}$/u);
const MAX_SDK_ENTRIES = 64;

/** The directories a shipped bundle lives under: the first segment of an app-relative path. */
const APP_ROOT_SEGMENTS: ReadonlySet<string> = new Set(['app.asar', 'dist-electron', 'nuxt-output', '_nuxt']);
const APP_PATH_MARKER = /(?:^|[\\/])((?:app\.asar|dist-electron|nuxt-output)[\\/].*)$/u;
const APP_ORIGIN_PREFIX = /^(?:evb-viewer:\/\/app|app:\/\/[^/]*)\//u;
/** A bundler-emitted file or directory name: no space, no `..`, no separator. */
const APP_PATH_SEGMENT = /^[A-Za-z0-9_@-][A-Za-z0-9_.@+-]{0,127}$/u;
/** Code a source map or a symbol file describes; a document, image or archive is never a frame. */
const APP_CODE_FILE = /\.(?:[cm]?js|wasm)$/u;
const MAX_APP_PATH_SEGMENTS = 8;
const NODE_BUILTIN_PATH = /^node:[a-z_]{1,32}(?:\/[a-z_]{1,32}){0,4}$/u;

function isRecord(value: unknown): value is TRecord {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Copies own fields that pass their check; a nested object or a string of the wrong shape is dropped. */
function pick(source: TRecord, fields: Record<string, TFieldCheck>) {
    const result: TRecord = {};
    for (const [key, check] of Object.entries(fields)) {
        const descriptor = Object.getOwnPropertyDescriptor(source, key);
        if (descriptor !== undefined && 'value' in descriptor && check(descriptor.value)) {
            result[key] = descriptor.value;
        }
    }
    return result;
}

/**
 * An app-relative path whose every segment a bundler could have produced,
 * rooted at a shipped bundle directory and naming code. A suffix after a
 * marker-like directory in a user's folder fails one of these, so it cannot
 * carry a document name through.
 */
function canonicalAppPath(relative: string) {
    const segments = relative.replaceAll('\\', '/').split('/');
    if (
        segments.length < 2 ||
        segments.length > MAX_APP_PATH_SEGMENTS ||
        !APP_ROOT_SEGMENTS.has(segments[0]!) ||
        !segments.every((segment) => APP_PATH_SEGMENT.test(segment) && !segment.includes('..')) ||
        !APP_CODE_FILE.test(segments.at(-1)!)
    ) {
        return null;
    }
    return `app:///${segments.join('/')}`;
}

/** App bundles keep relative paths for source maps; other local paths are hidden. */
export function scrubSentryFramePath(value: string) {
    // A query or fragment is never part of a bundle's identity.
    const withoutQuery = value.replace(/[?#].*$/su, '');
    if (NODE_BUILTIN_PATH.test(withoutQuery)) {
        return withoutQuery;
    }
    const normalized = withoutQuery.replace(APP_ORIGIN_PREFIX, 'app:///');
    const relative = normalized.startsWith('app:///') ? normalized.slice('app:///'.length) : APP_PATH_MARKER.exec(normalized)?.[1];
    return (relative === undefined ? null : canonicalAppPath(relative)) ?? '<external>';
}

function scrubFrame(frame: unknown) {
    if (!isRecord(frame)) {
        return {};
    }
    const result = pick(frame, KEPT_FRAME_FIELDS);
    for (const key of ['filename', 'abs_path'] as const) {
        const path = frame[key];
        if (typeof path === 'string') {
            result[key] = scrubSentryFramePath(path);
        }
    }
    return result;
}

function scrubException(value: unknown) {
    if (!isRecord(value)) {
        return {};
    }
    const result: TRecord = {};
    if (typeof value.type === 'string' || typeof value.value === 'string') {
        result.type = 'Error';
        result.value = 'Application error';
    }
    if (isRecord(value.mechanism)) {
        result.mechanism = pick(value.mechanism, KEPT_MECHANISM_FIELDS);
    }
    const frames = isRecord(value.stacktrace) ? value.stacktrace.frames : undefined;
    if (Array.isArray(frames)) {
        result.stacktrace = { frames: frames.map(scrubFrame) };
    }
    return result;
}

function scrubContexts(contexts: TRecord) {
    const result: TRecord = {};
    for (const [name, fields] of Object.entries(KEPT_CONTEXT_FIELDS)) {
        const context = contexts[name];
        if (isRecord(context)) {
            result[name] = pick(context, fields);
        }
    }
    return result;
}

function scrubDebugImage(image: unknown) {
    if (!isRecord(image)) {
        return {};
    }
    const result = pick(image, KEPT_DEBUG_IMAGE_FIELDS);
    for (const key of ['code_file', 'debug_file'] as const) {
        const path = image[key];
        if (typeof path === 'string') {
            result[key] = scrubSentryFramePath(path);
        }
    }
    return result;
}

/** The SDK's own name, version, integration names and Sentry package versions; nothing else it reports. */
function scrubSdk(sdk: TRecord) {
    const result = pick(sdk, KEPT_SDK_FIELDS);
    if (Array.isArray(sdk.integrations)) {
        result.integrations = sdk.integrations.filter(SDK_INTEGRATION_NAME).slice(0, MAX_SDK_ENTRIES);
    }
    if (Array.isArray(sdk.packages)) {
        result.packages = sdk.packages
            .filter(isRecord)
            .map((entry) => pick(entry, { name: SDK_PACKAGE_NAME, version: isPackageVersion }))
            .filter((entry) => entry.name !== undefined && entry.version !== undefined)
            .slice(0, MAX_SDK_ENTRIES);
    }
    return result;
}

export function scrubSentryEvent<T extends object>(event: T): T {
    const source = event as TRecord;
    const result = pick(source, KEPT_EVENT_FIELDS);
    if (isRecord(source.sdk)) {
        result.sdk = scrubSdk(source.sdk);
    }
    if (isRecord(source.tags)) {
        const tags = Object.fromEntries(
            Object.entries(source.tags).filter(
                ([key, value]) =>
                    (key === 'diagnostic_code' && typeof value === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/u.test(value)) ||
                    (key === 'event.process' && (value === 'browser' || value === 'main')),
            ),
        );
        if (Object.keys(tags).length > 0) {
            result.tags = tags;
        }
        const code = tags.diagnostic_code;
        if (typeof code === 'string') {
            result.fingerprint = ['{{ default }}', code];
        }
    }
    const message = isRecord(source.message) ? source.message.formatted : source.message;
    if (typeof message === 'string') {
        result.message = 'Application error';
    }
    if (isRecord(source.exception) && Array.isArray(source.exception.values)) {
        result.exception = { values: source.exception.values.map(scrubException) };
    }
    if (isRecord(source.contexts)) {
        result.contexts = scrubContexts(source.contexts);
    }
    if (isRecord(source.debug_meta) && Array.isArray(source.debug_meta.images)) {
        result.debug_meta = { images: source.debug_meta.images.map(scrubDebugImage) };
    }
    return result as T;
}

/** `beforeSend` for every Sentry client. Attachments such as minidumps carry process memory, so they never leave. */
export function beforeSendSentryEvent<T extends object>(event: T, hint: { attachments?: unknown[] }) {
    hint.attachments = [];
    return scrubSentryEvent(event);
}

/** Integrations every client drops: breadcrumbs and page context are not scrubbed text, and the renderer error guard owns global handlers. */
export const SENTRY_EXCLUDED_INTEGRATIONS: ReadonlySet<string> = new Set([
    'Breadcrumbs',
    'BrowserApiErrors',
    'BrowserSession',
    'GlobalHandlers',
    'HttpContext',
]);
