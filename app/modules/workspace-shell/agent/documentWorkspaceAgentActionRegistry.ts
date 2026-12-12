import type { IWorkspaceAgentCommandContext } from '@app/types/workspaceExpose';

export type TAgentActionHandlerRunResult = object | Promise<object>;

export interface IAgentActionExecutionPolicy {
    requiresLoadedDocument: boolean;
    mutatesDocument: boolean;
    cancelsOnDocumentChange: boolean;
    /** Refused with a busy result while a job owns the document; by default, every action that mutates it. */
    refusedWhileMutationLocked: boolean;
}

const DEFAULT_AGENT_ACTION_EXECUTION_POLICY: Omit<IAgentActionExecutionPolicy, 'refusedWhileMutationLocked'> = {
    requiresLoadedDocument: true,
    mutatesDocument: false,
    cancelsOnDocumentChange: true,
};

interface IParsedAgentAction {
    policy: IAgentActionExecutionPolicy;
    run: (context?: IWorkspaceAgentCommandContext) => TAgentActionHandlerRunResult;
}

interface IAgentActionHandler {
    policy: IAgentActionExecutionPolicy;
    parse: (
        input: Record<string, unknown>,
        actionId: string,
        context?: IWorkspaceAgentCommandContext,
        dryRun?: boolean,
    ) => IParsedAgentAction | Promise<IParsedAgentAction>;
}

export interface IAgentActionHandlerDefinition<TParsedInput> {
    ids: readonly string[];
    policy?: Partial<IAgentActionExecutionPolicy>;
    parse(
        input: Record<string, unknown>,
        actionId: string,
        context?: IWorkspaceAgentCommandContext,
        dryRun?: boolean,
    ): TParsedInput | Promise<TParsedInput>;
    run(parsedInput: TParsedInput, actionId: string, context?: IWorkspaceAgentCommandContext): TAgentActionHandlerRunResult;
}

function createAgentActionHandler<TParsedInput>(definition: IAgentActionHandlerDefinition<TParsedInput>): IAgentActionHandler {
    const mutatesDocument = definition.policy?.mutatesDocument ?? DEFAULT_AGENT_ACTION_EXECUTION_POLICY.mutatesDocument;
    const policy: IAgentActionExecutionPolicy = {
        ...DEFAULT_AGENT_ACTION_EXECUTION_POLICY,
        refusedWhileMutationLocked: mutatesDocument,
        ...definition.policy,
    };
    return {
        policy,
        parse: async (input, actionId, context, dryRun) => {
            const parsedInput = await definition.parse(input, actionId, context, dryRun);
            return {
                policy,
                run: (runContext) => definition.run(parsedInput, actionId, runContext),
            };
        },
    };
}

export function createAgentActionHandlerRegistry(definitions: ReadonlyArray<IAgentActionHandlerDefinition<unknown>>) {
    return Object.fromEntries(
        definitions.flatMap((definition) => definition.ids.map((id) => [id, createAgentActionHandler(definition)])),
    ) as Record<string, IAgentActionHandler>;
}

export function defineAgentActionHandler<TParsedInput>(definition: IAgentActionHandlerDefinition<TParsedInput>) {
    return definition;
}
