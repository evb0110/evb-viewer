// M23. Captures the client-visible EVB MCP contract from the TypeScript
// server core, so the native server answers with the same names, schemas,
// prompts and instructions. Run from the repository root with dependencies
// installed: node desktop/scripts/export-mcp-contract.mjs
// It writes desktop/src/assistant/mcp/contract.json; the commit hook formats it.
import { registerHooks } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';

const root = new URL('../../', import.meta.url);
const aliases = {
    '@contracts/': 'packages/contracts/',
    '@electron/': 'electron/',
    '@i18n-core': 'packages/i18n-core/index',
    '@i18n-app/': 'packages/i18n-app/',
};
registerHooks({
    resolve(specifier, context, nextResolve) {
        for (const [prefix, target] of Object.entries(aliases)) {
            if (specifier === prefix || specifier.startsWith(prefix)) {
                const rest = specifier.slice(prefix.length);
                return nextResolve(new URL(`${target}${rest}.ts`, root).href, context);
            }
        }
        return nextResolve(specifier, context);
    },
});

const core = await import('../../electron/features/agent/mcp/mcpServerCore.ts');
const { AGENT_CAPABILITY_TEMPLATES } = await import('../../electron/features/agent/mcp/agentCapabilityTemplates.ts');
const { ASSISTANT_MCP_TOOLS } = await import('../../electron/features/agent/mcp/mcpToolPolicy.ts');
const { MCP_PROMPTS } = await import('../../electron/features/agent/mcp/mcpToolDefinitions.ts');
const { ASSISTANT_ROLE_PROMPT } = await import('../../electron/features/agent/codexAssistantConfig.ts');
const descriptors = await import('../../electron/features/agent/mcp/mcpCapabilityDescriptors.ts');

const identity = {
    name: '{name}',
    title: '{title}',
    appName: '{appName}',
    version: '{version}',
    isPackaged: true,
    userDataPath: null,
    host: '127.0.0.1',
    port: 0,
};
const snapshot = {
    capturedAt: 0,
    activePaneId: null,
    activeTabId: null,
    summary: { mode: 'empty-workspace', activeDocument: null, documentCount: 0, recentFileCount: 0, recentFilesResolved: true },
    panes: [],
    tabs: [],
    recentFiles: [],
    layout: null,
};
const options = (callerKind) => ({
    identity,
    callerKind,
    getWorkspaceSnapshot: async () => snapshot,
    runCommand: async () => ({}),
});
const call = async (method, params, callerKind = 'external') =>
    (await core.processMcpRequest({ jsonrpc: '2.0', id: 1, method, params }, options(callerKind))).result;

const prompts = {};
for (const prompt of MCP_PROMPTS) {
    prompts[prompt.name] = (await call('prompts/get', { name: prompt.name, arguments: { topic: '{topic}' } })).messages[0].content.text;
}
const full = await call('tools/call', { name: 'evb_list_capabilities', arguments: { detail: 'full' } });
const capabilities = JSON.parse(full.content[0].text).capabilities.map((descriptor) => {
    const template = AGENT_CAPABILITY_TEMPLATES.find((candidate) => candidate.id === descriptor.id);
    const { availability: _availability, ...rest } = descriptor;
    return { ...rest, availabilityKind: template.availabilityKind };
});
const aliasProbe = {};
for (const alias of ['document.screenshot_page', 'toc.add', 'page_numbering.read', 'annotation.mark_text']) {
    aliasProbe[alias] = descriptors.getRequiredCapabilityId({ id: alias });
}

const external = await call('initialize', { protocolVersion: '2025-06-18' }, 'external');
const internal = await call('initialize', { protocolVersion: '2025-06-18' }, 'internal');
if (external.instructions !== internal.instructions) {
    throw new Error('Caller kinds now differ in their instructions');
}
const tools = (await call('tools/list', {}, 'external')).tools;
const internalTools = (await call('tools/list', {}, 'internal')).tools;
const internalOverrides = {};
internalTools.forEach((tool, index) => {
    if (JSON.stringify(tool) !== JSON.stringify(tools[index])) {
        const { inputSchema, ...rest } = tool;
        if (JSON.stringify(inputSchema) !== JSON.stringify(tools[index].inputSchema)) {
            throw new Error(`Caller kinds now differ in the ${tool.name} schema`);
        }
        internalOverrides[tool.name] = { description: rest.description, annotations: rest.annotations };
    }
});
const contract = {
    source: 'electron/features/agent/mcp at 0d75f5d0235c (unchanged on main)',
    protocolVersion: (await call('initialize', {})).protocolVersion,
    capabilitiesAdvertised: external.capabilities,
    instructions: external.instructions,
    tools,
    internalOverrides,
    assistantTools: ASSISTANT_MCP_TOOLS,
    resourceTemplates: (await call('resources/templates/list', {})).resourceTemplates,
    prompts: (await call('prompts/list', {})).prompts,
    promptTexts: prompts,
    health: core.createHealthResponse(identity),
    capabilities,
    aliasProbe,
    rolePrompt: ASSISTANT_ROLE_PROMPT,
    // Pi loads this extension itself; the native app writes it into the profile.
    piExtension: readFileSync(new URL('../../scripts/evb-pi-mcp-extension.mjs', import.meta.url), 'utf8'),
};
const output = new URL('../src/assistant/mcp/contract.json', import.meta.url);
writeFileSync(output, `${JSON.stringify(contract)}\n`);
console.log(`wrote ${capabilities.length} capabilities, ${contract.tools.length} tools`);
