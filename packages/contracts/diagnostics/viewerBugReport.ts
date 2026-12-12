import * as v from 'valibot';
import type { TPdfViewMode, TZoomMode } from '@contracts/shared';

/**
 * The development bug report and its local export.
 *
 * The renderer serializes a v2 report. The main process never writes that text:
 * it validates the known keys, rejects a malformed report whole, and rebuilds
 * `report.json` from enums, booleans and bounded numbers only. Every free-text
 * value the renderer could fill (messages, evidence, skip reasons, selectors,
 * control names, annotation ids) is dropped or reduced to a count, so a report
 * can be attached to an issue as it is.
 */

export const VIEWER_BUG_REPORT_SCHEMA_VERSION = 2;
/** Counted in UTF-16 code units, which is what `String.length` measures. */
export const VIEWER_BUG_REPORT_MAX_JSON_CHARS = 256 * 1024;

export const VIEWER_INVARIANT_IDS = [
    'A1-annotation-normalized-drift',
    'A1-annotation-page-containment',
    'A2-note-window-follows-anchor',
    'A2-note-window-over-chrome',
    'C2-renderer-diagnostics-clean',
    'L1-fit-mode-scroll-range',
    'R1-toolbar-page-visible',
    'S0-viewer-settled',
] as const;
export const VIEWER_UNRESOLVED_IDS = ['A2-anchor-offscreen'] as const;

export type TViewerInvariantId = (typeof VIEWER_INVARIANT_IDS)[number];
export type TViewerUnresolvedId = (typeof VIEWER_UNRESOLVED_IDS)[number];

/**
 * Physical key codes a shortcut or navigation key can carry. A code outside
 * this list is exported as `other`.
 */
const KEY_CODE_PATTERN =
    /^(?:Key[A-Z]|Digit[0-9]|Numpad(?:[0-9]|Add|Subtract|Multiply|Divide|Decimal|Enter|Equal)|F(?:[1-9]|1[0-9]|2[0-4])|Arrow(?:Up|Down|Left|Right)|Page(?:Up|Down)|Home|End|Escape|Enter|Tab|Backspace|Delete|Insert|Space|Minus|Equal|Bracket(?:Left|Right)|Backslash|Semicolon|Quote|Backquote|Comma|Period|Slash|ContextMenu|CapsLock|(?:Shift|Control|Alt|Meta)(?:Left|Right))$/u;
/**
 * Element and ARIA role names a control descriptor may keep. A test id or an
 * element id is authored, but it can be built from a document name, so any
 * other descriptor is exported as null.
 */
const CONTROL_TARGETS: ReadonlySet<string> = new Set([
    'a',
    'alert',
    'body',
    'button',
    'canvas',
    'checkbox',
    'combobox',
    'dialog',
    'div',
    'document',
    'grid',
    'gridcell',
    'group',
    'html',
    'img',
    'input',
    'label',
    'li',
    'link',
    'list',
    'listbox',
    'listitem',
    'main',
    'menu',
    'menubar',
    'menuitem',
    'none',
    'option',
    'presentation',
    'progressbar',
    'radio',
    'region',
    'row',
    'scrollbar',
    'searchbox',
    'section',
    'select',
    'separator',
    'slider',
    'span',
    'spinbutton',
    'status',
    'svg',
    'switch',
    'tab',
    'tablist',
    'tabpanel',
    'textarea',
    'textbox',
    'toolbar',
    'tooltip',
    'tree',
    'treeitem',
    'ul',
    'unknown',
    'window',
]);

const MAX_TABS = 512;
const MAX_PANES = 64;
const MAX_PAGE_NUMBER = 1_000_000;
const MAX_ACTIONS = 128;
const MAX_IDENTITIES = 100_000;
const MAX_REPORT_ENTRIES = 256;
const MAX_WINDOW_PX = 100_000;
const MAX_POINT_PX = 1_000_000;
const MAX_DELTA = 1_000_000_000;
const MAX_COUNT = 10_000_000;
/** The largest time value an ECMAScript Date accepts, in milliseconds. */
const MAX_EPOCH_MS = 8.64e15;
const MAX_TEXT_CHARS = 4_096;

const VIEW_MODE_SCHEMA = v.picklist(['single', 'facing', 'facing-first-single'] satisfies TPdfViewMode[]);
const ZOOM_MODE_SCHEMA = v.picklist(['custom', 'fit-height', 'fit-width'] satisfies TZoomMode[]);
const ISO_INSTANT_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/u;

const intIn = (min: number, max: number) => v.pipe(v.number(), v.safeInteger(), v.minValue(min), v.maxValue(max));
const finiteIn = (min: number, max: number) => v.pipe(v.number(), v.finite(), v.minValue(min), v.maxValue(max));
/** A renderer string the export drops; only its type and bound are checked. */
const droppedText = v.pipe(v.string(), v.maxLength(MAX_TEXT_CHARS));
const nullablePage = v.nullable(intIn(1, MAX_PAGE_NUMBER));
const epochMs = finiteIn(0, MAX_EPOCH_MS);
const pointSchema = v.object({
    x: finiteIn(-MAX_POINT_PX, MAX_POINT_PX),
    y: finiteIn(-MAX_POINT_PX, MAX_POINT_PX),
});
const deltaSchema = v.object({
    x: finiteIn(-MAX_DELTA, MAX_DELTA),
    y: finiteIn(-MAX_DELTA, MAX_DELTA),
});

const viewerStateSchema = v.object({
    continuousScroll: v.nullable(v.boolean()),
    viewMode: v.nullable(droppedText),
    zoomMode: v.nullable(droppedText),
});

const actionBase = {
    startedAt: epochMs,
    target: droppedText,
    viewerState: viewerStateSchema,
};

const actionSchema = v.variant('type', [
    v.object({
        ...actionBase,
        type: v.literal('wheel-gesture'),
        ctrlKey: v.boolean(),
        endedAt: epochMs,
        firstDelta: deltaSchema,
        lastDelta: deltaSchema,
        packets: intIn(0, MAX_COUNT),
        startPoint: v.nullable(pointSchema),
        summedDelta: deltaSchema,
    }),
    v.object({
        ...actionBase,
        type: v.picklist(['pointerdown', 'pointerup']),
        button: intIn(-1, 31),
        pointInTarget: v.nullable(pointSchema),
        pointInViewport: v.nullable(pointSchema),
    }),
    v.object({
        ...actionBase,
        type: v.literal('key'),
        altKey: v.boolean(),
        code: droppedText,
        ctrlKey: v.boolean(),
        metaKey: v.boolean(),
        shiftKey: v.boolean(),
    }),
    v.object({
        ...actionBase,
        type: v.literal('typing'),
        endedAt: epochMs,
        keystrokes: intIn(0, MAX_COUNT),
    }),
]);

const viewerBugReportV2Schema = v.object({
    schemaVersion: v.literal(VIEWER_BUG_REPORT_SCHEMA_VERSION),
    appVersion: droppedText,
    capturedAt: v.pipe(
        v.string(),
        v.regex(ISO_INSTANT_PATTERN),
        v.check((value) => !Number.isNaN(Date.parse(value))),
    ),
    checkpointShape: v.object({
        version: v.literal(1),
        activeTabIndex: intIn(-1, MAX_TABS),
        paneCount: intIn(0, MAX_PANES),
        tabCount: intIn(0, MAX_TABS),
        tabs: v.pipe(
            v.array(
                v.object({
                    currentPage: nullablePage,
                    isActive: v.boolean(),
                    isDirty: v.boolean(),
                    paneIndex: intIn(-1, MAX_PANES),
                    zoom: v.nullable(finiteIn(Number.MIN_VALUE, 1_000)),
                    zoomMode: v.nullable(ZOOM_MODE_SCHEMA),
                }),
            ),
            v.maxLength(MAX_TABS),
        ),
    }),
    devicePixelRatio: finiteIn(Number.MIN_VALUE, 16),
    document: v.object({
        pageCount: v.nullable(intIn(0, MAX_PAGE_NUMBER)),
    }),
    invariantReport: v.object({
        observed: v.object({
            annotationIds: v.pipe(v.array(droppedText), v.maxLength(MAX_IDENTITIES)),
            noteWindowAnnotationIds: v.pipe(v.array(droppedText), v.maxLength(MAX_IDENTITIES)),
            mountedPageNumbers: v.pipe(v.array(intIn(1, MAX_PAGE_NUMBER)), v.maxLength(MAX_IDENTITIES)),
            pageIndicator: nullablePage,
        }),
        observedAt: epochMs,
        skipped: v.pipe(v.array(v.object({ id: v.picklist(VIEWER_INVARIANT_IDS), reason: droppedText })), v.maxLength(MAX_REPORT_ENTRIES)),
        unresolved: v.pipe(v.array(v.object({ id: v.picklist(VIEWER_UNRESOLVED_IDS) })), v.maxLength(MAX_REPORT_ENTRIES)),
        violations: v.pipe(
            v.array(v.object({ id: v.picklist(VIEWER_INVARIANT_IDS), message: droppedText })),
            v.maxLength(MAX_REPORT_ENTRIES),
        ),
    }),
    recentActions: v.pipe(v.array(actionSchema), v.maxLength(MAX_ACTIONS)),
    toolbar: v.object({
        continuousScroll: v.nullable(v.boolean()),
        currentPage: nullablePage,
        totalPages: v.nullable(intIn(0, MAX_PAGE_NUMBER)),
        viewMode: v.nullable(droppedText),
        zoomMode: v.nullable(droppedText),
    }),
    windowSize: v.object({
        innerHeight: intIn(0, MAX_WINDOW_PX),
        innerWidth: intIn(0, MAX_WINDOW_PX),
        outerHeight: intIn(0, MAX_WINDOW_PX),
        outerWidth: intIn(0, MAX_WINDOW_PX),
    }),
});

type TViewerBugReportV2Input = v.InferOutput<typeof viewerBugReportV2Schema>;
type TViewerActionInput = TViewerBugReportV2Input['recentActions'][number];

export interface ISafeViewerPoint {
    x: number;
    y: number;
}

export interface ISafeViewerState {
    continuousScroll: boolean | null;
    viewMode: TPdfViewMode | null;
    zoomMode: TZoomMode | null;
}

interface ISafeViewerActionBase {
    startedAt: number;
    /** An element or ARIA role name, null for any other control descriptor. */
    target: string | null;
    viewerState: ISafeViewerState;
}

export type TSafeViewerAction =
    | (ISafeViewerActionBase & {
          type: 'wheel-gesture';
          ctrlKey: boolean;
          endedAt: number;
          firstDelta: ISafeViewerPoint;
          lastDelta: ISafeViewerPoint;
          packets: number;
          startPoint: ISafeViewerPoint | null;
          summedDelta: ISafeViewerPoint;
      })
    | (ISafeViewerActionBase & {
          type: 'pointerdown' | 'pointerup';
          button: number;
          pointInTarget: ISafeViewerPoint | null;
          pointInViewport: ISafeViewerPoint | null;
      })
    | (ISafeViewerActionBase & {
          type: 'key';
          altKey: boolean;
          /** A physical key code from the allowlist, or `other`. */
          code: string;
          ctrlKey: boolean;
          metaKey: boolean;
          shiftKey: boolean;
      })
    | (ISafeViewerActionBase & {
          type: 'typing';
          endedAt: number;
          keystrokes: number;
      });

/** What `report.json` holds: a typed projection of the renderer's v2 report. */
export interface ISafeViewerBugReport {
    schemaVersion: typeof VIEWER_BUG_REPORT_SCHEMA_VERSION;
    /** The main process's own version, never the renderer's string. */
    appVersion: string;
    build: {
        dirty: boolean;
        gitSha: string | null;
    };
    capturedAt: string;
    checkpointShape: {
        version: 1;
        activeTabIndex: number;
        paneCount: number;
        tabCount: number;
        tabs: Array<{
            currentPage: number | null;
            isActive: boolean;
            isDirty: boolean;
            paneIndex: number;
            zoom: number | null;
            zoomMode: TZoomMode | null;
        }>;
    };
    devicePixelRatio: number;
    document: {
        pageCount: number | null;
    };
    invariantReport: {
        observed: {
            annotationCount: number;
            noteWindowCount: number;
            mountedPageCount: number;
            mountedPageRange: { first: number; last: number } | null;
            pageIndicator: number | null;
        };
        observedAt: number;
        skipped: Array<{ id: TViewerInvariantId }>;
        unresolved: Array<{ id: TViewerUnresolvedId }>;
        violations: Array<{ id: TViewerInvariantId }>;
    };
    recentActions: TSafeViewerAction[];
    toolbar: {
        continuousScroll: boolean | null;
        currentPage: number | null;
        totalPages: number | null;
        viewMode: TPdfViewMode | null;
        zoomMode: TZoomMode | null;
    };
    windowSize: {
        innerHeight: number;
        innerWidth: number;
        outerHeight: number;
        outerWidth: number;
    };
}

export interface IViewerBugReportBuild {
    appVersion: string;
    dirty: boolean;
    gitSha: string | null;
}

function projectEnum<T>(schema: v.GenericSchema<unknown, T>, value: unknown): T | null {
    const result = v.safeParse(schema, value);
    return result.success ? result.output : null;
}

function projectViewerState(state: TViewerActionInput['viewerState']): ISafeViewerState {
    return {
        continuousScroll: state.continuousScroll,
        viewMode: projectEnum(VIEW_MODE_SCHEMA, state.viewMode),
        zoomMode: projectEnum(ZOOM_MODE_SCHEMA, state.zoomMode),
    };
}

function projectPoint(point: ISafeViewerPoint): ISafeViewerPoint;
function projectPoint(point: ISafeViewerPoint | null): ISafeViewerPoint | null;
function projectPoint(point: ISafeViewerPoint | null) {
    return point === null ? null : { x: point.x, y: point.y };
}

function projectAction(action: TViewerActionInput): TSafeViewerAction {
    const base = {
        startedAt: action.startedAt,
        target: CONTROL_TARGETS.has(action.target) ? action.target : null,
        viewerState: projectViewerState(action.viewerState),
    };
    switch (action.type) {
        case 'wheel-gesture':
            return {
                ...base,
                type: action.type,
                ctrlKey: action.ctrlKey,
                endedAt: action.endedAt,
                firstDelta: projectPoint(action.firstDelta),
                lastDelta: projectPoint(action.lastDelta),
                packets: action.packets,
                startPoint: projectPoint(action.startPoint),
                summedDelta: projectPoint(action.summedDelta),
            };
        case 'pointerdown':
        case 'pointerup':
            return {
                ...base,
                type: action.type,
                button: action.button,
                pointInTarget: projectPoint(action.pointInTarget),
                pointInViewport: projectPoint(action.pointInViewport),
            };
        case 'key':
            return {
                ...base,
                type: action.type,
                altKey: action.altKey,
                code: KEY_CODE_PATTERN.test(action.code) ? action.code : 'other',
                ctrlKey: action.ctrlKey,
                metaKey: action.metaKey,
                shiftKey: action.shiftKey,
            };
        case 'typing':
            return {
                ...base,
                type: action.type,
                endedAt: action.endedAt,
                keystrokes: action.keystrokes,
            };
    }
}

function projectMountedPageRange(pageNumbers: readonly number[]) {
    if (pageNumbers.length === 0) {
        return null;
    }
    // A loop, not a spread: a long document mounts more pages than a call takes arguments.
    let first = MAX_PAGE_NUMBER;
    let last = 1;
    for (const pageNumber of pageNumbers) {
        first = Math.min(first, pageNumber);
        last = Math.max(last, pageNumber);
    }
    return { first, last };
}

function project(report: TViewerBugReportV2Input, build: IViewerBugReportBuild): ISafeViewerBugReport {
    const { checkpointShape, invariantReport, toolbar, windowSize } = report;
    return {
        schemaVersion: VIEWER_BUG_REPORT_SCHEMA_VERSION,
        appVersion: build.appVersion,
        build: {
            dirty: build.dirty,
            gitSha: build.gitSha,
        },
        capturedAt: new Date(Date.parse(report.capturedAt)).toISOString(),
        checkpointShape: {
            version: 1,
            activeTabIndex: checkpointShape.activeTabIndex,
            paneCount: checkpointShape.paneCount,
            tabCount: checkpointShape.tabCount,
            tabs: checkpointShape.tabs.map((tab) => ({
                currentPage: tab.currentPage,
                isActive: tab.isActive,
                isDirty: tab.isDirty,
                paneIndex: tab.paneIndex,
                zoom: tab.zoom,
                zoomMode: tab.zoomMode,
            })),
        },
        devicePixelRatio: report.devicePixelRatio,
        document: { pageCount: report.document.pageCount },
        invariantReport: {
            observed: {
                annotationCount: invariantReport.observed.annotationIds.length,
                noteWindowCount: invariantReport.observed.noteWindowAnnotationIds.length,
                mountedPageCount: invariantReport.observed.mountedPageNumbers.length,
                mountedPageRange: projectMountedPageRange(invariantReport.observed.mountedPageNumbers),
                pageIndicator: invariantReport.observed.pageIndicator,
            },
            observedAt: invariantReport.observedAt,
            skipped: invariantReport.skipped.map(({ id }) => ({ id })),
            unresolved: invariantReport.unresolved.map(({ id }) => ({ id })),
            violations: invariantReport.violations.map(({ id }) => ({ id })),
        },
        recentActions: report.recentActions.map(projectAction),
        toolbar: {
            continuousScroll: toolbar.continuousScroll,
            currentPage: toolbar.currentPage,
            totalPages: toolbar.totalPages,
            viewMode: projectEnum(VIEW_MODE_SCHEMA, toolbar.viewMode),
            zoomMode: projectEnum(ZOOM_MODE_SCHEMA, toolbar.zoomMode),
        },
        windowSize: {
            innerHeight: windowSize.innerHeight,
            innerWidth: windowSize.innerWidth,
            outerHeight: windowSize.outerHeight,
            outerWidth: windowSize.outerWidth,
        },
    };
}

/**
 * Rebuilds a renderer's v2 report as `report.json`, or null when the text is
 * not a well-formed v2 report. Unknown keys are ignored, known keys must have
 * their type and bound, and no renderer string survives except as an enum.
 */
export function projectViewerBugReport(reportJson: string, build: IViewerBugReportBuild): ISafeViewerBugReport | null {
    if (reportJson.length === 0 || reportJson.length > VIEWER_BUG_REPORT_MAX_JSON_CHARS) {
        return null;
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(reportJson);
    } catch {
        return null;
    }
    const result = v.safeParse(viewerBugReportV2Schema, parsed);
    return result.success ? project(result.output, build) : null;
}
