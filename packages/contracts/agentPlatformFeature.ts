import { isRecord } from '@contracts/runtimeGuards';
import type { IAgentCommandResponse, IAgentWorkspaceSnapshotResponse } from '@contracts/agent';
import {
    AGENT_COMMAND_CANCEL_REQUEST_SCHEMA,
    AGENT_COMMAND_REQUEST_SCHEMA,
    AGENT_MCP_INTEGRATION_STATUS_SCHEMA,
    AGENT_MCP_INTEGRATION_UPDATE_RESULT_SCHEMA,
    AGENT_RENDERER_ACK_SCHEMA,
    AGENT_WORKSPACE_SNAPSHOT_REQUEST_SCHEMA,
} from '@contracts/agent';
import {
    ASSISTANT_CHAT_REQUEST_SCHEMA,
    ASSISTANT_DISPOSE_TAB_REQUEST_SCHEMA,
    ASSISTANT_DISPOSE_TAB_RESULT_SCHEMA,
    ASSISTANT_EVENT_SCHEMA,
    ASSISTANT_INSTANCES_RESULT_SCHEMA,
    ASSISTANT_INSTANCES_SCHEMA,
    ASSISTANT_OPERATION_RESULT_SCHEMA,
    ASSISTANT_SEND_REQUEST_SCHEMA,
    ASSISTANT_STATE_REQUEST_SCHEMA,
    ASSISTANT_STATE_SCHEMA,
} from '@contracts/assistant';
import {
    definePlatformFeature,
    type TFeatureCapability,
    type TFeatureEventMap,
    type TFeatureInvokeMap,
    type TPlatformFeatureSchema,
} from '@contracts/platformFeature';
import * as v from 'valibot';

function defineAgentMethod<
    const TName extends string,
    const TArgs extends TPlatformFeatureSchema<unknown[]>,
    const TResult extends TPlatformFeatureSchema,
>(definition: { name: TName; args: TArgs; result: TResult }) {
    return {
        kind: 'async',
        ipc: {
            args: definition.args,
            result: definition.result,
        },
        main: {
            method: definition.name,
            context: 'sender',
        },
        browser: { method: definition.name },
        lazy: 'forwarded',
    } as const;
}

const noArgs = v.strictTuple([]);
const enabledArgs = v.message(v.strictTuple([v.boolean()]), 'enabled must be a boolean');
const optionalAssistantStateArgs = v.pipe(
    v.strictTuple([v.optional(v.nullable(ASSISTANT_STATE_REQUEST_SCHEMA))]),
    v.transform(([request]) => (request == null ? [] : [request])),
);
const assistantChatArgs = v.strictTuple([ASSISTANT_CHAT_REQUEST_SCHEMA]);
const assistantDisposeTabArgs = v.strictTuple([ASSISTANT_DISPOSE_TAB_REQUEST_SCHEMA]);
const assistantMessageArgs = v.strictTuple([ASSISTANT_SEND_REQUEST_SCHEMA]);
const assistantInstancesArgs = v.strictTuple([ASSISTANT_INSTANCES_SCHEMA]);
// Response envelopes reach the bridge as plain objects so a malformed one can still reject its pending request by id.
// The bridge parses each with the shared response schema, and the static type stays on the renderer-facing args.
const workspaceSnapshotResponseArgs = v.strictTuple([v.custom<IAgentWorkspaceSnapshotResponse>(isRecord)]);
const commandResponseArgs = v.strictTuple([v.custom<IAgentCommandResponse>(isRecord)]);
const rendererAckResult = AGENT_RENDERER_ACK_SCHEMA;

export const AGENT_PLATFORM_FEATURE = definePlatformFeature({
    key: 'agent',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        getMcpIntegrationStatus: defineAgentMethod({
            name: 'getMcpIntegrationStatus',
            args: noArgs,
            result: AGENT_MCP_INTEGRATION_STATUS_SCHEMA,
        }),
        setMcpIntegrationEnabled: defineAgentMethod({
            name: 'setMcpIntegrationEnabled',
            args: enabledArgs,
            result: AGENT_MCP_INTEGRATION_UPDATE_RESULT_SCHEMA,
        }),
        getAssistantState: defineAgentMethod({
            name: 'getAssistantState',
            args: optionalAssistantStateArgs,
            result: ASSISTANT_STATE_SCHEMA,
        }),
        sendAssistantMessage: defineAgentMethod({
            name: 'sendAssistantMessage',
            args: assistantMessageArgs,
            result: ASSISTANT_OPERATION_RESULT_SCHEMA,
        }),
        interruptAssistant: defineAgentMethod({
            name: 'interruptAssistant',
            args: assistantChatArgs,
            result: ASSISTANT_STATE_SCHEMA,
        }),
        resetAssistantChat: defineAgentMethod({
            name: 'resetAssistantChat',
            args: assistantChatArgs,
            result: ASSISTANT_STATE_SCHEMA,
        }),
        disposeAssistantTab: defineAgentMethod({
            name: 'disposeAssistantTab',
            args: assistantDisposeTabArgs,
            result: ASSISTANT_DISPOSE_TAB_RESULT_SCHEMA,
        }),
        getAssistantInstances: defineAgentMethod({
            name: 'getAssistantInstances',
            args: noArgs,
            result: ASSISTANT_INSTANCES_RESULT_SCHEMA,
        }),
        saveAssistantInstances: defineAgentMethod({
            name: 'saveAssistantInstances',
            args: assistantInstancesArgs,
            result: ASSISTANT_INSTANCES_RESULT_SCHEMA,
        }),
        submitWorkspaceSnapshot: defineAgentMethod({
            name: 'submitWorkspaceSnapshot',
            args: workspaceSnapshotResponseArgs,
            result: rendererAckResult,
        }),
        submitCommandResponse: defineAgentMethod({
            name: 'submitCommandResponse',
            args: commandResponseArgs,
            result: rendererAckResult,
        }),
    },
    events: {
        onMcpIntegrationChanged: {
            kind: 'event',
            payload: AGENT_MCP_INTEGRATION_STATUS_SCHEMA,
            browser: {
                unsupported: 'omitted',
                reason: 'requires-native-backend',
            },
            optionalWhenImplemented: true,
            lazy: 'forwarded',
        },
        onAssistantEvent: {
            kind: 'event',
            payload: ASSISTANT_EVENT_SCHEMA,
            browser: { method: 'onAssistantEvent' },
            lazy: 'forwarded',
        },
        onWorkspaceSnapshotRequest: {
            kind: 'event',
            payload: AGENT_WORKSPACE_SNAPSHOT_REQUEST_SCHEMA,
            browser: { method: 'onWorkspaceSnapshotRequest' },
            lazy: 'forwarded',
        },
        onCommandCancelRequest: {
            kind: 'event',
            payload: AGENT_COMMAND_CANCEL_REQUEST_SCHEMA,
            browser: { method: 'onCommandCancelRequest' },
            lazy: 'forwarded',
        },
        onCommandRequest: {
            kind: 'event',
            payload: AGENT_COMMAND_REQUEST_SCHEMA,
            browser: { method: 'onCommandRequest' },
            lazy: 'forwarded',
        },
    },
});

export type IAgentCapability = TFeatureCapability<typeof AGENT_PLATFORM_FEATURE>;
export type IAgentInvokeMap = TFeatureInvokeMap<typeof AGENT_PLATFORM_FEATURE>;
export type IAgentEventMap = TFeatureEventMap<typeof AGENT_PLATFORM_FEATURE>;
