import releaseTargetManifest from './generated-release-targets.cjs';

/** @typedef {{allowedExitCodes: Set<number>, expectedOutputTokens: string[]}} IToolSmokePolicy */

export const RELEASE_TARGET_MANIFEST = releaseTargetManifest.manifest;

// Exit-code and output-signature policy for packaged native tools that expose a
// version smoke command.
const PACKAGED_TOOL_SMOKE_POLICY = {
    'evb-engine': {
        allowedExitCodes: new Set([0]),
        expectedOutputTokens: ['evb-engine'],
    },
    'pdf-print-dialog': {
        allowedExitCodes: new Set([0]),
        expectedOutputTokens: ['evb-pdf-print-dialog'],
    },
};

/** @param {string} toolName @returns {IToolSmokePolicy} */
export function getPackagedToolSmokePolicy(toolName) {
    const policy = /** @type {Record<string, IToolSmokePolicy>} */ (PACKAGED_TOOL_SMOKE_POLICY)[toolName];
    if (!policy) {
        throw new Error(`Unsupported packaged tool smoke policy "${toolName}"`);
    }

    return policy;
}

/** @param {string} toolName @param {number} exitCode @param {string} output */
export function assertPackagedToolSmoke(toolName, exitCode, output) {
    const policy = getPackagedToolSmokePolicy(toolName);
    if (!policy.allowedExitCodes.has(exitCode)) {
        throw new Error(`Packaged tool smoke test failed (${toolName}) with exit code ${exitCode}`);
    }

    const normalizedOutput = output.trim().toLowerCase();
    if (!normalizedOutput) {
        throw new Error(`Packaged tool smoke test produced no output for ${toolName}`);
    }

    if (!policy.expectedOutputTokens.some((token) => normalizedOutput.includes(token))) {
        throw new Error(`Packaged tool smoke test output for ${toolName} did not match any expected signature`);
    }
}
