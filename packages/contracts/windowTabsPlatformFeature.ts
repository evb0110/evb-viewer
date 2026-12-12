import {
    windowTabDocumentRefSchema,
    windowTabIncomingTransferSchema,
    windowTabPaneDirectionSchema,
    windowTabTargetWindowsSchema,
    windowTabTransferAckSchema,
    windowTabTransferRequestSchema,
    windowTabTransferResultSchema,
    windowTabsActionSchema,
} from '@contracts/windowTabsValidation';
import {
    defineForwardedPlatformEvent,
    defineForwardedPlatformMethod,
    definePlatformFeature,
    type TFeatureCapability,
    type TFeatureEventMap,
    type TFeatureInvokeMap,
} from '@contracts/platformFeature';
import { decodeWorkspaceCheckpoint, type IWorkspaceCheckpoint, workspaceAnnotationRecoverySchema } from '@contracts/workspaceCheckpoint';
import * as v from 'valibot';

const noArgs = v.strictTuple([]);
const voidResult = v.pipe(
    v.undefined('expected an undefined IPC result'),
    v.transform((): void => undefined),
);
const checkpointDiscardToken = v.pipe(
    v.string('invalid workspace checkpoint discard token'),
    v.regex(/^\d+$/u, 'invalid workspace checkpoint discard token'),
);
const workspaceCheckpoint = v.pipe(
    v.unknown(),
    v.transform((value) => {
        const decoded = decodeWorkspaceCheckpoint(value);
        if (!decoded) {
            throw new Error('invalid workspace checkpoint');
        }
        return decoded;
    }),
);
const nullableWorkspaceCheckpoint = v.pipe(
    v.unknown(),
    v.transform((value): IWorkspaceCheckpoint | null => {
        if (value === null) {
            return null;
        }
        const decoded = decodeWorkspaceCheckpoint(value);
        if (!decoded) {
            throw new Error('invalid workspace checkpoint');
        }
        return decoded;
    }),
);

export const WINDOW_TABS_PLATFORM_FEATURE = definePlatformFeature({
    key: 'windowTabs',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        transfer: defineForwardedPlatformMethod({
            name: 'transfer',
            args: v.strictTuple([windowTabTransferRequestSchema]),
            result: windowTabTransferResultSchema,
            main: 'requestWindowTabTransfer',
        }),
        transferAck: defineForwardedPlatformMethod({
            name: 'transferAck',
            args: v.strictTuple([windowTabTransferAckSchema]),
            result: v.boolean(),
            main: 'acknowledgeWindowTabTransfer',
        }),
        listTargetWindows: defineForwardedPlatformMethod({
            name: 'listTargetWindows',
            args: noArgs,
            result: windowTabTargetWindowsSchema,
            main: 'listWindowTabTargets',
        }),
        closeCurrentWindow: defineForwardedPlatformMethod({
            name: 'closeCurrentWindow',
            args: noArgs,
            result: v.boolean(),
            main: 'closeCurrentWindow',
        }),
        claimPendingExternalOpenPaths: defineForwardedPlatformMethod({
            name: 'claimPendingExternalOpenPaths',
            args: noArgs,
            result: v.array(windowTabDocumentRefSchema),
            main: 'claimPendingExternalOpenPaths',
        }),
        acknowledgePendingExternalOpenPaths: defineForwardedPlatformMethod({
            name: 'acknowledgePendingExternalOpenPaths',
            args: v.strictTuple([v.array(windowTabDocumentRefSchema)]),
            result: voidResult,
            main: 'acknowledgePendingExternalOpenPaths',
        }),
        saveWorkspaceCheckpoint: {
            ...defineForwardedPlatformMethod({
                name: 'saveWorkspaceCheckpoint',
                args: v.strictTuple([workspaceCheckpoint]),
                result: v.boolean(),
                main: 'saveWorkspaceCheckpoint',
            }),
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: {
                unsupported: 'omitted',
                reason: 'requires-native-backend',
            },
        },
        // False: the drafts were captured on a revision that is no longer current, and are sent again for the new one.
        setDocumentDrafts: defineForwardedPlatformMethod({
            name: 'setDocumentDrafts',
            args: v.strictTuple([workspaceAnnotationRecoverySchema]),
            result: v.boolean(),
            main: 'setWorkspaceDocumentDrafts',
        }),
        discardWorkspaceCheckpoint: defineForwardedPlatformMethod({
            name: 'discardWorkspaceCheckpoint',
            args: noArgs,
            result: checkpointDiscardToken,
            main: 'discardWorkspaceCheckpoint',
        }),
        resumeWorkspaceCheckpoint: defineForwardedPlatformMethod({
            name: 'resumeWorkspaceCheckpoint',
            args: v.strictTuple([checkpointDiscardToken]),
            result: voidResult,
            main: 'resumeWorkspaceCheckpoint',
        }),
        claimWorkspaceCheckpoint: defineForwardedPlatformMethod({
            name: 'claimWorkspaceCheckpoint',
            args: noArgs,
            result: nullableWorkspaceCheckpoint,
            main: 'claimWorkspaceCheckpoint',
        }),
        acknowledgeWorkspaceCheckpoint: defineForwardedPlatformMethod({
            name: 'acknowledgeWorkspaceCheckpoint',
            args: noArgs,
            result: voidResult,
            main: 'acknowledgeWorkspaceCheckpoint',
        }),
    },
    events: {
        onIncomingTransfer: defineForwardedPlatformEvent({
            name: 'onIncomingTransfer',
            payload: windowTabIncomingTransferSchema,
        }),
        onWindowAction: defineForwardedPlatformEvent({
            name: 'onWindowAction',
            payload: windowTabsActionSchema,
        }),
        onMenuNewTab: defineForwardedPlatformEvent({
            name: 'onMenuNewTab',
            payload: v.undefined(),
        }),
        onMenuCloseTab: defineForwardedPlatformEvent({
            name: 'onMenuCloseTab',
            payload: v.undefined(),
        }),
        onMenuSplitEditor: defineForwardedPlatformEvent({
            name: 'onMenuSplitEditor',
            payload: windowTabPaneDirectionSchema,
        }),
    },
});

/** The browser window records its layout itself; desktop checkpoints are main-owned. */
export interface IBrowserWorkspaceRecoveryCapability {
    /** Stores this window's tabs, panes and views; a workspace naming no document keeps none. */
    save(checkpoint: IWorkspaceCheckpoint): Promise<void>;
}

/**
 * What a renderer reports on `app:rendererReady`: its shell accepts input, or
 * its startup failed and it shows the failure itself.
 */
const rendererStartupPhaseSchema = v.variant('phase', [
    v.strictObject({ phase: v.literal('shell-interactive') }),
    v.strictObject({
        phase: v.literal('failed'),
        reason: v.literal('renderer-error'),
    }),
]);
export type TRendererReportedStartupPhase = v.InferOutput<typeof rendererStartupPhaseSchema>;
/** A window's startup phase; main adds the failures only it can observe. */
export type TRendererStartupPhase =
    | TRendererReportedStartupPhase
    | {
          phase: 'failed';
          reason: 'load-failed' | 'renderer-gone' | 'timed-out';
      };
export type TRendererStartupFailure = Extract<TRendererStartupPhase, { phase: 'failed' }>;
export type TRendererStartupFailureReason = TRendererStartupFailure['reason'];

export function decodeRendererStartupPhase(value: unknown): TRendererReportedStartupPhase | null {
    const result = v.safeParse(rendererStartupPhaseSchema, value);
    return result.success ? result.output : null;
}

interface IWindowTabsLifecycleCapability {
    notifyRendererReady: (phase: TRendererReportedStartupPhase) => void;
    browserRecovery?: IBrowserWorkspaceRecoveryCapability;
}

export type IWindowTabsApi = Pick<
    TFeatureCapability<typeof WINDOW_TABS_PLATFORM_FEATURE>,
    'transfer' | 'transferAck' | 'listTargetWindows' | 'onIncomingTransfer' | 'onWindowAction'
>;
export type IWindowTabsCapability = TFeatureCapability<typeof WINDOW_TABS_PLATFORM_FEATURE> & IWindowTabsLifecycleCapability;
export type IWindowTabsInvokeMap = TFeatureInvokeMap<typeof WINDOW_TABS_PLATFORM_FEATURE>;
export type IWindowTabsEventMap = TFeatureEventMap<typeof WINDOW_TABS_PLATFORM_FEATURE>;
