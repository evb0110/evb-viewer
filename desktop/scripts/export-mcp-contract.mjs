// M23. Captures the client-visible EVB MCP contract from packages/contracts/mcp,
// so the native server answers with the same names, schemas, prompts and
// instructions. Run from the repository root with dependencies installed:
//   node desktop/scripts/export-mcp-contract.mjs [--check]
// It writes desktop/src/assistant/mcp/contract.json; the commit hook formats it.
// With --check it writes nothing and fails when that file is out of date.
import { registerHooks } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { isDeepStrictEqual } from 'node:util';

const root = new URL('../../', import.meta.url);
const aliases = {
    '@contracts/': 'packages/contracts/',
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

const core = await import('../../packages/contracts/mcp/mcpServerCore.ts');
const { AGENT_CAPABILITY_TEMPLATES } = await import('../../packages/contracts/mcp/agentCapabilityTemplates.ts');
const { ASSISTANT_MCP_TOOLS } = await import('../../packages/contracts/mcp/mcpToolPolicy.ts');
const { MCP_PROMPTS } = await import('../../packages/contracts/mcp/mcpToolDefinitions.ts');
const { ASSISTANT_ROLE_PROMPT } = await import('../../packages/contracts/mcp/assistantRolePrompt.ts');
const descriptors = await import('../../packages/contracts/mcp/mcpCapabilityDescriptors.ts');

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
    source: 'packages/contracts/mcp',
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
const summary = `${capabilities.length} capabilities, ${contract.tools.length} tools`;
if (process.argv.includes('--check')) {
    // Through JSON, as the native server reads it: undefined members do not count.
    if (!isDeepStrictEqual(JSON.parse(JSON.stringify(contract)), JSON.parse(readFileSync(output, 'utf8')))) {
        throw new Error('desktop/src/assistant/mcp/contract.json is out of date. Run node desktop/scripts/export-mcp-contract.mjs.');
    }
    console.log(`up to date: ${summary}`);
} else {
    writeFileSync(output, `${JSON.stringify(contract)}\n`);
    console.log(`wrote ${summary}`);
}
