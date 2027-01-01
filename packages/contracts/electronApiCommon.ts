import type { IFailureReceipt, TFailureSeverity } from '@contracts/diagnostics/failureReceipt';
import type { TIsoTimestamp } from '@contracts/timestamps';

export type TMenuEventCallback = () => void;

export type TMenuEventUnsubscribe = () => void;

export type TDebugLogLevel = 'DEBUG' | 'INFO' | 'WARN' | 'ERROR';
export type TRendererLogLevel = 'debug' | 'info' | 'warn' | 'error';

/** Structured failure identity attached to ERROR diagnostic log entries. */
export interface IDebugLogFailureRef {
    readonly eventId: string;
    readonly code: string;
    readonly severity: TFailureSeverity;
}

interface IDebugLogEntryBase {
    readonly source: string;
    readonly message: string;
    readonly timestamp: TIsoTimestamp;
}

// The ERROR branch requires a failure identity; non-ERROR entries cannot attach one.
export type IDebugLogEntry = IDebugLogEntryBase &
    (
        | {
              readonly level?: Exclude<TDebugLogLevel, 'ERROR'>;
              readonly failureRef?: never;
          }
        | {
              readonly level: 'ERROR';
              readonly failureRef: IDebugLogFailureRef;
          }
    );

export interface IRendererLogEntry {
    readonly level: TRendererLogLevel;
    readonly section: string;
    readonly message: string;
    readonly timestamp: TIsoTimestamp;
    readonly data?: unknown;
    readonly failureRef?: IFailureReceipt;
}
