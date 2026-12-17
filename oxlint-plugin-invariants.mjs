// These rules enforce architecture boundaries, stable structured logs,
// explicit failure diagnostics, and AGENTS.md's real-input evidence policy.
// Oxlint supplies the AST for TypeScript and extracted Vue scripts; template
// visitors are not available through its JS plugin API.
import path from 'node:path';

function toRepoPath(filePath) {
    return path
        .relative(import.meta.dirname, filePath)
        .split(path.sep)
        .join('/');
}

function getLiteralValue(node) {
    if (!node) {
        return null;
    }
    if (node.type === 'VLiteral') {
        return node.value;
    }
    if (node.type === 'Literal' && typeof node.value === 'string') {
        return node.value;
    }
    if (node.type === 'TemplateLiteral' && node.expressions.length === 0) {
        return node.quasis[0]?.value?.cooked ?? node.quasis[0]?.value?.raw ?? null;
    }
    return null;
}

function getStaticMemberPath(node) {
    if (node?.type === 'Identifier') {
        return node.name;
    }
    if (node?.type === 'MemberExpression' && !node.computed && node.property?.type === 'Identifier') {
        const objectPath = getStaticMemberPath(node.object);
        return objectPath ? `${objectPath}.${node.property.name}` : null;
    }
    return null;
}

function isToastObject(node) {
    if (node?.type === 'CallExpression' && node.callee?.type === 'Identifier' && node.callee.name === 'useToast') {
        return true;
    }
    return (
        getStaticMemberPath(node)
            ?.split('.')
            .some((part) => part.toLowerCase().includes('toast')) ?? false
    );
}

function getStaticPropertyName(property) {
    if (!property || property.computed) {
        return null;
    }
    if (property.key?.type === 'Identifier') {
        return property.key.name;
    }
    if (property.key?.type === 'VIdentifier') {
        return property.key.name;
    }
    return getLiteralValue(property.key);
}

function getErrorColorProperty(argument) {
    if (argument?.type !== 'ObjectExpression') {
        return null;
    }
    return (
        argument.properties.find(
            (property) =>
                property?.type === 'Property' && getStaticPropertyName(property) === 'color' && getLiteralValue(property.value) === 'error',
        ) ?? null
    );
}

function getSentryRepoPath(context) {
    const filePath = context.physicalFilename ?? context.filename;
    if (!filePath || filePath.startsWith('<')) {
        return '';
    }
    return toRepoPath(path.resolve(filePath));
}

function isApplicationSource(repoPath) {
    return /^(app|electron|landing|server)\//u.test(repoPath);
}

function isSharedFailurePresenter(repoPath) {
    return repoPath === 'app/composables/useFailureToast.ts' || repoPath === 'app/components/AppFatalRuntimeDialog.vue';
}

const noRawRedPresentationRule = {
    meta: {
        type: 'problem',
        docs: {
            description: 'Warn when application code creates a red toast or alert outside the shared failure presenters',
            recommended: false,
        },
        schema: [],
    },
    create(context) {
        const repoPath = getSentryRepoPath(context);
        if (!isApplicationSource(repoPath) || isSharedFailurePresenter(repoPath)) {
            return {};
        }

        const visitors = {
            CallExpression(node) {
                if (
                    node.callee?.type !== 'MemberExpression' ||
                    node.callee.computed ||
                    node.callee.property?.type !== 'Identifier' ||
                    node.callee.property.name !== 'add' ||
                    !isToastObject(node.callee.object)
                ) {
                    return;
                }

                const colorProperty = getErrorColorProperty(node.arguments[0]);
                if (colorProperty) {
                    context.report({
                        node: colorProperty,
                        message: 'Route red failure presentation through the shared receipt-aware presenter.',
                    });
                }
            },
        };
        return visitors;
    },
};

const IN_PAGE_FUNCTION_CALLEES = new Set([
    '$eval',
    '$$eval',
    'evaluate',
    'evaluateHandle',
    'evaluateInPage',
    'evaluateOnNewDocument',
    'waitForFunction',
    'waitForFunctionInPage',
]);

function getCalleeName(callee) {
    if (callee?.type === 'Identifier') {
        return callee.name;
    }
    if (callee?.type === 'MemberExpression' && !callee.computed && callee.property?.type === 'Identifier') {
        return callee.property.name;
    }
    return null;
}

function isInsideInPageFunction(node) {
    for (let current = node.parent; current; current = current.parent) {
        if (
            (current.type === 'ArrowFunctionExpression' || current.type === 'FunctionExpression') &&
            current.parent?.type === 'CallExpression' &&
            current.parent.arguments.includes(current) &&
            IN_PAGE_FUNCTION_CALLEES.has(getCalleeName(current.parent.callee))
        ) {
            return true;
        }
    }
    return false;
}

// Without type information the rule cannot tell Puppeteer's
// ElementHandle.click() or page.click(selector) from the DOM's element.click(),
// so it allows only clicks in a function handed to the page.
const e2eClickAsUserRule = {
    meta: {
        type: 'problem',
        docs: {
            description: 'Require E2E element clicks to go through clickAsUser',
            recommended: false,
        },
        schema: [],
    },
    create(context) {
        return {
            CallExpression(node) {
                const callee = node.callee;
                if (
                    callee.type !== 'MemberExpression' ||
                    callee.computed ||
                    callee.property.type !== 'Identifier' ||
                    callee.property.name !== 'click' ||
                    getCalleeName(callee.object) === 'mouse'
                ) {
                    return;
                }
                if (isInsideInPageFunction(node)) {
                    return;
                }
                context.report({
                    node,
                    message:
                        'Click through clickAsUser from tests/e2e/electron/helpers/userInput.ts; ElementHandle.click and page.click do not check what covers the target.',
                });
            },
        };
    },
};

function makeArchitectureRule(description, create) {
    return {
        meta: {
            type: 'problem',
            docs: { description },
            schema: [],
        },
        create,
    };
}

function hasRepoPathPrefix(fileName, prefix) {
    return fileName === prefix || fileName.startsWith(`${prefix}/`);
}

function isTestSource(fileName) {
    return /\.(?:test|spec)\.[cm]?[jt]sx?$/u.test(fileName) || fileName.includes('/__tests__/');
}

function isProductionSource(fileName) {
    return (isApplicationSource(fileName) || hasRepoPathPrefix(fileName, 'packages')) && !isTestSource(fileName);
}

function getMemberName(node) {
    if (node?.type !== 'MemberExpression') {
        return null;
    }
    return !node.computed && node.property.type === 'Identifier' ? node.property.name : getLiteralValue(node.property);
}

function getReferenceName(node) {
    return node?.type === 'Identifier' ? node.name : getMemberName(node);
}

export const RAW_WASM_INSTANTIATION_OWNERS = new Set([
    // First-party browser, Node, and CLI gateways.
    'app/platform/browser-api/browserRasterIoWasm.ts',
    'app/platform/browser-api/browserToolPanelCompile.worker.ts',
    'app/platform/browser/loadWasmWithDeadline.ts',
    'app/platform/browser/nativeWasmThread.worker.ts',
    'app/platform/browser/nativeWasmThreadedTool.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineThreadWorker.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineThreadsController.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineWorker.ts',
    'electron/features/search/pdfSearchWasmRunner.ts',
    'electron/pdf/sourceDpiDetection.ts',
    'packages/contracts/nativeWasmThreadHost.ts',
    'packages/node-runtime/pdfImageCombineHostBindings.ts',
    'packages/node-runtime/verifiedWasmLoader.ts',
    'packages/node-runtime/pdfPageOpsWasmRunner.ts',
    'packages/wasm-runtime/nativeWasmTool.ts',
    'scripts/benchmark-wasm-engines.mjs',
    'scripts/qualifyPdfPageOpsRaster.ts',
    'scripts/scanCleanupCliAdapters.ts',
    // Artifact ABI and deployment verification.
    'scripts/check-web-deploy-assets.mjs',
    'scripts/lib/raster-io-codec.mjs',
    'scripts/lib/wasm-binary-abi.mjs',
    'scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs',
    // Hosts for the pinned third-party Emscripten engines.
    'app/platform/browser-api/browserOcrEngine.worker.ts',
    'app/platform/browser-api/browserQpdfEngine.worker.ts',
    'electron/features/djvu/main/djvuEnginePool.ts',
    'electron/features/djvu/main/djvuEngineWorker.ts',
    'electron/features/ocr/main/ocrEngineWorker.ts',
    'packages/djvu-core/djvuLibreEngine.ts',
    'packages/node-runtime/qpdfWasmRunner.ts',
    'packages/node-runtime/rasterIoWasm.ts',
    'packages/ocr-core/tesseractEngine.ts',
    'scripts/test-ocr-quality-corpus.mjs',
]);

export const WASM_DEADLINE_LOADER_OWNERS = new Set([
    'app/platform/browser/loadWasmWithDeadline.ts',
    'app/platform/browser/nativeWasmTool.ts',
    'app/platform/browser/nativeWasmThreadedTool.ts',
    'app/platform/browser-api/browserRasterIoWasm.ts',
    'app/platform/browser-api/browserDjvuEngine.worker.ts',
    'app/platform/browser-api/browserOcrEngine.worker.ts',
    'app/platform/browser-api/browserQpdfEngine.worker.ts',
]);

const RAW_WASM_PATHS = new Set([
    'WebAssembly.instantiate',
    'WebAssembly.instantiateStreaming',
    'WebAssembly.compile',
    'WebAssembly.compileStreaming',
    'WebAssembly.Instance',
    'WebAssembly.Module',
]);
const WASM_GLOBAL_OBJECTS = new Set(['globalThis', 'window', 'self']);
const WASM_DEADLINE_LOADERS = new Set(['loadWasmWithDeadline', 'compileWasmWithDeadline']);
const TRANSPARENT_EXPRESSIONS = new Set([
    'ChainExpression',
    'ParenthesizedExpression',
    'TSAsExpression',
    'TSTypeAssertion',
    'TSNonNullExpression',
    'TSSatisfiesExpression',
]);

function getBinding(sourceCode, identifier) {
    for (let scope = sourceCode.getScope(identifier); scope; scope = scope.upper) {
        const variable = scope.set.get(identifier.name);
        if (variable) {
            return variable;
        }
    }
    return null;
}

const WASM_LOADER_NAMESPACE_MARKER = '@loadWasmWithDeadline';
const WASM_LOADER_PATHS = new Set([...WASM_DEADLINE_LOADERS].map((name) => `${WASM_LOADER_NAMESPACE_MARKER}.${name}`));

function isWasmDeadlineLoaderSource(source) {
    return typeof source === 'string' && /(?:^|\/)loadWasmWithDeadline(?:\.[cm]?[jt]s)?$/u.test(source);
}

function appendWasmMember(paths, name) {
    return paths.map((receiver) => (name === 'WebAssembly' && WASM_GLOBAL_OBJECTS.has(receiver) ? 'WebAssembly' : `${receiver}.${name}`));
}

function getDestructuredKeys(identifier) {
    const keys = [];
    let current = identifier;
    while (current.parent) {
        if (current.parent.type === 'AssignmentPattern' && current.parent.left === current) {
            current = current.parent;
            continue;
        }
        if (current.parent.type === 'Property' && current.parent.value === current && current.parent.parent?.type === 'ObjectPattern') {
            const name = current.parent.computed ? getLiteralValue(current.parent.key) : getStaticPropertyName(current.parent);
            if (!name) {
                return null;
            }
            keys.push(name);
            current = current.parent.parent;
            continue;
        }
        break;
    }
    return keys.reverse();
}

function getWasmPaths(sourceCode, expression, seen = new Set()) {
    if (!expression || seen.has(expression)) {
        return [];
    }
    if (TRANSPARENT_EXPRESSIONS.has(expression.type)) {
        return getWasmPaths(sourceCode, expression.expression, seen);
    }
    if (expression.type === 'ConditionalExpression') {
        return [...getWasmPaths(sourceCode, expression.consequent, seen), ...getWasmPaths(sourceCode, expression.alternate, seen)];
    }
    if (expression.type === 'MemberExpression') {
        const member = getMemberName(expression);
        return member ? appendWasmMember(getWasmPaths(sourceCode, expression.object, seen), member) : [];
    }
    if (expression.type !== 'Identifier') {
        return [];
    }

    const variable = getBinding(sourceCode, expression);
    if (!variable?.defs.length) {
        return expression.name === 'WebAssembly' || WASM_GLOBAL_OBJECTS.has(expression.name) ? [expression.name] : [];
    }

    const importPaths = variable.defs.flatMap((def) => {
        if (def.type !== 'ImportBinding') {
            return [];
        }
        const source = getLiteralValue(def.parent?.source);
        if (!isWasmDeadlineLoaderSource(source)) {
            return [];
        }
        if (def.node.type === 'ImportNamespaceSpecifier') {
            return [WASM_LOADER_NAMESPACE_MARKER];
        }
        if (def.node.type === 'ImportSpecifier') {
            const imported = getReferenceName(def.node.imported) ?? getLiteralValue(def.node.imported);
            return imported ? [`${WASM_LOADER_NAMESPACE_MARKER}.${imported}`] : [];
        }
        return [];
    });

    // Consider possible writes in any source order, including assignments from
    // a different branch or a function defined after the call site.
    const aliasChain = new Set(seen).add(expression);
    const writePaths = variable.references.flatMap(({ identifier, writeExpr }) => {
        if (!writeExpr) {
            return [];
        }
        const paths = getWasmPaths(sourceCode, writeExpr, aliasChain);
        const keys = getDestructuredKeys(identifier);
        if (keys === null) {
            return [];
        }
        return keys.reduce((acc, key) => appendWasmMember(acc, key), paths);
    });
    return [...importPaths, ...writePaths];
}

const noRawWasmInstantiationRule = makeArchitectureRule('Keep WASM compilation and instantiation in the gateway owners', (context) => {
    const fileName = toRepoPath(context.physicalFilename ?? context.filename);
    const guarded = isApplicationSource(fileName) || hasRepoPathPrefix(fileName, 'packages') || hasRepoPathPrefix(fileName, 'scripts');
    if (!guarded || fileName.includes('/__tests__/') || /\.(?:test|spec)\.[^/]+$/u.test(fileName)) {
        return {};
    }

    const { sourceCode } = context;
    // Skip alias resolution when this file cannot reference WebAssembly.
    // A backslash could be part of an escaped identifier or property name.
    const checkRaw = !RAW_WASM_INSTANTIATION_OWNERS.has(fileName) && /WebAssembly|\\/u.test(sourceCode.text);
    const checkLoader = !WASM_DEADLINE_LOADER_OWNERS.has(fileName);
    const checkLoaderAlias = checkLoader && /loadWasmWithDeadline|compileWasmWithDeadline|\\/u.test(sourceCode.text);

    function reportLoader(node) {
        context.report({ node, message: 'Use createNativeWasmToolLoader instead of calling a generic WASM deadline loader.' });
    }

    function checkRawCall(node) {
        if (checkRaw && getWasmPaths(sourceCode, node.callee).some((member) => RAW_WASM_PATHS.has(member))) {
            context.report({ node, message: 'Compile and instantiate WASM through an approved gateway.' });
        }
    }

    return {
        ImportSpecifier(node) {
            const name = getReferenceName(node.imported) ?? getLiteralValue(node.imported);
            if (checkLoader && node.parent.importKind !== 'type' && node.importKind !== 'type' && WASM_DEADLINE_LOADERS.has(name)) {
                reportLoader(node);
            }
        },
        CallExpression(node) {
            if (
                checkLoader &&
                (WASM_DEADLINE_LOADERS.has(getReferenceName(node.callee)) ||
                    (checkLoaderAlias && getWasmPaths(sourceCode, node.callee).some((member) => WASM_LOADER_PATHS.has(member))))
            ) {
                reportLoader(node);
            }
            checkRawCall(node);
        },
        NewExpression: checkRawCall,
    };
});

const LOG_LEVELS = new Set(['debug', 'info', 'warn', 'error']);
const ORIGINAL_WRITE_PORTS = new Set([
    'saveFileStructured',
    'commitStagedPdfNativeMutations',
    'repairPdf',
    'optimizePdfForInteraction',
    'savePdfData',
    'saveWorkingBytesToSource',
    'saveWorkingBytesToSourceStructured',
]);
const ORIGINAL_WRITE_OWNERS = new Set([
    'app/modules/workspace-shell/composables/document-session/createDocumentPersistence.ts',
    'app/platform/browser-api/createBrowserDocumentsCapability.ts',
    'app/platform/browser-api/createBrowserDocumentsFileCapability.ts',
]);

function isWorkingCopyOnly(options) {
    if (options?.type !== 'ObjectExpression') {
        return false;
    }
    // A later spread or dynamic key could overwrite the explicit option.
    for (const property of [...options.properties].reverse()) {
        if (property.type !== 'Property' || (property.computed && getLiteralValue(property.key) === null)) {
            return false;
        }
        const name = property.computed ? getLiteralValue(property.key) : getStaticPropertyName(property);
        if (name === 'workingCopyOnly') {
            return property.kind === 'init' && property.value.type === 'Literal' && property.value.value === true;
        }
    }
    return false;
}

const architectureRules = {
    'no-interpolated-log-message': makeArchitectureRule('Keep structured log messages constant', (context) => {
        if (!isProductionSource(toRepoPath(context.physicalFilename ?? context.filename))) {
            return {};
        }
        return {
            CallExpression(node) {
                if (!LOG_LEVELS.has(getMemberName(node.callee))) {
                    return;
                }
                const receiver = node.callee.object;
                const name = getReferenceName(receiver);
                const fromFactory = receiver.type === 'CallExpression' && getReferenceName(receiver.callee) === 'createLogger';
                if (!fromFactory && name !== 'log' && name !== 'logger' && !name?.endsWith('Logger')) {
                    return;
                }

                // BrowserLogger takes a section before the message.
                const message = node.arguments[name?.toLowerCase() === 'browserlogger' && node.arguments.length > 1 ? 1 : 0];
                if (
                    (message?.type === 'TemplateLiteral' && message.expressions.length > 0) ||
                    (message?.type === 'BinaryExpression' && message.operator === '+') ||
                    (message?.type === 'CallExpression' &&
                        getMemberName(message.callee) === 'stringify' &&
                        message.callee.object.type === 'Identifier' &&
                        message.callee.object.name === 'JSON')
                ) {
                    context.report({ node: message, message: 'Use a stable log message and pass variable details as structured data.' });
                }
            },
        };
    }),
    'pdfjs-read-only-surface': makeArchitectureRule(
        'Forbid member-style saveDocument calls in production source files regardless of receiver (free-function saveDocument is allowed)',
        (context) => {
            if (!isProductionSource(toRepoPath(context.physicalFilename ?? context.filename))) {
                return {};
            }
            return {
                CallExpression(node) {
                    // Rejects member-style `saveDocument` calls on any receiver in production source; the document-store save is a free function.
                    if (getMemberName(node.callee) === 'saveDocument') {
                        context.report({
                            node,
                            message:
                                'Member-style saveDocument() calls are forbidden in production source regardless of receiver. Write PDFs through pdf-page-ops and the free-function document-store save.',
                        });
                    }
                },
            };
        },
    ),
    'save-to-original-boundary': makeArchitectureRule('Keep original publication inside the document persistence owner', (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (!hasRepoPathPrefix(fileName, 'app') || isTestSource(fileName) || ORIGINAL_WRITE_OWNERS.has(fileName)) {
            return {};
        }

        function report(node) {
            context.report({
                node,
                message:
                    'Publish to the original through useWorkspaceSaveService; only createDocumentPersistence calls the original-write ports.',
            });
        }

        return {
            ImportSpecifier(node) {
                if (
                    node.parent.importKind !== 'type' &&
                    node.importKind !== 'type' &&
                    ORIGINAL_WRITE_PORTS.has(getReferenceName(node.imported) ?? getLiteralValue(node.imported))
                ) {
                    report(node);
                }
            },
            MemberExpression(node) {
                const name = getMemberName(node);
                if (!ORIGINAL_WRITE_PORTS.has(name)) {
                    return;
                }
                const parent = node.parent;
                if (parent.type === 'UnaryExpression' && parent.operator === 'typeof') {
                    return;
                }
                if (
                    name === 'savePdfData' &&
                    parent.type === 'CallExpression' &&
                    parent.callee === node &&
                    isWorkingCopyOnly(parent.arguments[2])
                ) {
                    return;
                }
                report(node);
            },
            Property(node) {
                if (
                    node.parent.type === 'ObjectPattern' &&
                    ORIGINAL_WRITE_PORTS.has(node.computed ? getLiteralValue(node.key) : getStaticPropertyName(node))
                ) {
                    report(node);
                }
            },
        };
    }),
    'annotation-storage-public-access': makeArchitectureRule(
        'Scan source text (including scripts) for legacy annotationStorage internal members (serializable, modifiedIds, resetModified, resetModifiedIds) on annotationStorage or recognized assignment aliases',
        (context) => {
            const fileName = toRepoPath(context.filename);
            if (!['app', 'electron', 'landing', 'packages', 'scripts', 'server'].some((root) => hasRepoPathPrefix(fileName, root))) {
                return {};
            }
            const source = context.sourceCode.text;
            const aliases = new Set(['annotationStorage']);
            for (const match of source.matchAll(/\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*[^;]*?\??\.\s*annotationStorage\b/gu)) {
                if (match[1]) {
                    aliases.add(match[1]);
                }
            }
            const members = '(?:serializable|modifiedIds|resetModified|resetModifiedIds)';
            return {
                Program() {
                    if (
                        [...aliases].some((alias) =>
                            new RegExp(
                                `\\b${alias}\\s*(?:\\?\\.)?\\s*(?:\\.\\s*${members}|\\?\\.\\s*${members}|\\[\\s*["']${members}["']\\s*\\])`,
                                'u',
                            ).test(source),
                        )
                    ) {
                        context.report({
                            node: context.sourceCode.ast,
                            message:
                                'Forbidden legacy annotationStorage member access (serializable, modifiedIds, resetModified, or resetModifiedIds) matched in source text (including scripts and comments) on annotationStorage or a recognized assignment alias. The EVB annotation store owns annotation state.',
                        });
                    }
                },
            };
        },
    ),
    'platform-api-narrow-getter': makeArchitectureRule('Require narrow platform capability getters', (context) => {
        const fileName = toRepoPath(context.filename);
        if (!hasRepoPathPrefix(fileName, 'app') || isTestSource(fileName)) {
            return {};
        }
        const allowed = new Set([
            'app/utils/platformDocuments.ts',
            'app/utils/getShellCapability.ts',
            'app/utils/getSettingsCapability.ts',
            'app/utils/getDjvuCapability.ts',
            'app/utils/getOcrCapability.ts',
            'app/utils/getScanCleanupCapability.ts',
            'app/utils/getSearchCapability.ts',
            'app/utils/platformUpdates.ts',
            'app/utils/platformWindowTabs.ts',
            'app/utils/getAgentCapability.ts',
            'app/utils/getHostCapability.ts',
            'app/utils/getSystemCapability.ts',
        ]);
        if (allowed.has(fileName)) {
            return {};
        }
        const direct = new Set();
        const namespace = new Set();
        const normalize = (value) =>
            value.startsWith('@app/')
                ? `app/${value.slice(5)}`
                : value.startsWith('~/')
                  ? `app/${value.slice(2)}`
                  : value.startsWith('./') || value.startsWith('../')
                    ? path.posix.normalize(path.posix.join(path.posix.dirname(fileName), value))
                    : value;
        function isPlatformHelper(value) {
            return path.posix.normalize(normalize(value).replace(/\.[cm]?[jt]sx?$/u, '')) === 'app/utils/platform';
        }
        return {
            ImportDeclaration(node) {
                if (!isPlatformHelper(node.source.value) || node.importKind === 'type') {
                    return;
                }
                for (const specifier of node.specifiers) {
                    if (specifier.importKind === 'type') {
                        continue;
                    }
                    if (specifier.type === 'ImportNamespaceSpecifier') {
                        namespace.add(specifier.local.name);
                    }
                    if (
                        specifier.type === 'ImportSpecifier' &&
                        (specifier.imported.name ?? specifier.imported.value) === 'getPlatformAPI'
                    ) {
                        direct.add(specifier.local.name);
                    }
                }
            },
            CallExpression(node) {
                const callee = node.callee;
                if (
                    (callee.type === 'Identifier' && direct.has(callee.name)) ||
                    (callee.type === 'MemberExpression' &&
                        !callee.computed &&
                        callee.property.name === 'getPlatformAPI' &&
                        callee.object.type === 'Identifier' &&
                        namespace.has(callee.object.name))
                ) {
                    context.report({
                        node,
                        message: 'App code must use a narrow platform capability getter instead of calling getPlatformAPI() directly.',
                    });
                }
            },
        };
    }),
    'workspace-format-comparison': makeArchitectureRule('Avoid format comparisons in workspace shell', (context) => {
        if (!hasRepoPathPrefix(toRepoPath(context.filename), 'app/modules/workspace-shell')) {
            return {};
        }
        const formatLiterals = new Set(['pdf', 'native-pdf', 'pdfjs', 'djvu', 'image']);
        const isLiteral = (node) => node?.type === 'Literal' && typeof node.value === 'string' && formatLiterals.has(node.value);
        const unwrap = (node) => {
            let current = node;
            while (
                current &&
                ['ChainExpression', 'TSAsExpression', 'TSTypeAssertion', 'TSNonNullExpression', 'TSSatisfiesExpression'].includes(
                    current.type,
                )
            ) {
                current = current.expression;
            }
            return current;
        };
        const liveName = (name) =>
            name === 'adapter' ||
            name === 'document' ||
            name === 'driver' ||
            name === 'format' ||
            name === 'sourceKind' ||
            name === 'viewer' ||
            /^(?:active|workspace)?(?:adapter|document|driver|viewer)(?:adapter|driver|viewer|id|type|kind|format|identifier|state)?$/iu.test(
                name,
            ) ||
            /^(?:document|driver|viewer)(?:id|type|kind|format|identifier|state)$/iu.test(name);
        const memberNames = (node) => {
            const item = unwrap(node);
            if (item?.type === 'Identifier') {
                return [item.name];
            }
            if (item?.type !== 'MemberExpression') {
                return [];
            }
            const property = item.property.type === 'Identifier' ? item.property.name : item.property.value;
            return [...memberNames(item.object), property].filter(Boolean);
        };
        const isDiscriminant = (node) => {
            const item = unwrap(node);
            return item?.type === 'Identifier'
                ? liveName(item.name)
                : item?.type === 'MemberExpression' && memberNames(item).some(liveName);
        };
        const text = (node) => context.sourceCode.getText(node);
        return {
            BinaryExpression(node) {
                if (!['==', '===', '!=', '!=='].includes(node.operator)) {
                    return;
                }
                const literal = isLiteral(node.left) ? node.left : isLiteral(node.right) ? node.right : null;
                const discriminant = literal === node.left ? node.right : node.left;
                if (literal && isDiscriminant(discriminant)) {
                    context.report({
                        node,
                        message: `Format comparison on ${text(discriminant)} uses "${literal.value}".`,
                    });
                }
            },
            SwitchStatement(node) {
                if (!isDiscriminant(node.discriminant)) {
                    return;
                }
                for (const item of node.cases) {
                    if (isLiteral(item.test)) {
                        context.report({
                            node: item,
                            message: `Format switch case on ${text(node.discriminant)} uses "${item.test.value}".`,
                        });
                    }
                }
            },
        };
    }),
    'component-directory-source': makeArchitectureRule('Keep component directories limited to Vue SFCs', (context) => ({
        Program() {
            const fileName = toRepoPath(context.filename);
            if (
                ['app', 'electron', 'landing', 'packages', 'scripts', 'server'].some((root) => hasRepoPathPrefix(fileName, root)) &&
                fileName.split('/').includes('components') &&
                !fileName.endsWith('.vue') &&
                !/\.d\.(?:ts|mts|cts)$/u.test(fileName)
            ) {
                context.report({
                    node: context.sourceCode.ast,
                    message: 'Component directories must contain Vue SFCs only; move helpers, state, and schedulers into feature modules.',
                });
            }
        },
    })),
    'top-level-pdf-composable': makeArchitectureRule('Keep PDF composables in feature modules', (context) => ({
        Program() {
            const fileName = toRepoPath(context.filename);
            if (
                fileName.startsWith('app/composables/usePdf') &&
                fileName.endsWith('.ts') &&
                !fileName.endsWith('.d.ts') &&
                fileName !== 'app/composables/usePdfFile.ts'
            ) {
                context.report({
                    node: context.sourceCode.ast,
                    message: 'Top-level app/composables/usePdf*.ts files are blocked; keep PDF composables in feature modules.',
                });
            }
        },
    })),
};

const NESTED_FUNCTION_TYPES = new Set([
    'ArrowFunctionExpression',
    'FunctionDeclaration',
    'FunctionExpression',
    'StaticBlock',
    'TSCallSignatureDeclaration',
    'TSConstructSignatureDeclaration',
    'TSDeclareFunction',
    'TSEmptyBodyFunctionExpression',
    'TSFunctionType',
    'TSMethodSignature',
]);

const SKIPPED_AST_KEYS = new Set(['comments', 'end', 'loc', 'parent', 'range', 'start', 'tokens']);

function unwrapParenthesized(node) {
    let current = node;
    while (current?.type === 'ParenthesizedExpression') {
        current = current.expression;
    }
    return current;
}

function containsAwaitInCurrentFunction(root) {
    if (!root || typeof root !== 'object') {
        return false;
    }
    if (Array.isArray(root)) {
        return root.some((item) => containsAwaitInCurrentFunction(item));
    }
    if (typeof root.type !== 'string') {
        return false;
    }
    if (root.type === 'AwaitExpression') {
        return true;
    }
    if (root.type === 'ForOfStatement' && root.await === true) {
        return true;
    }
    if (NESTED_FUNCTION_TYPES.has(root.type)) {
        return false;
    }
    for (const [key, value] of Object.entries(root)) {
        if (SKIPPED_AST_KEYS.has(key) || !value || typeof value !== 'object') {
            continue;
        }
        if (containsAwaitInCurrentFunction(value)) {
            return true;
        }
    }
    return false;
}

const NON_PROMISE_VALUE_TYPES = new Set([
    'ArrayExpression',
    'ArrowFunctionExpression',
    'BinaryExpression',
    'ClassExpression',
    'FunctionExpression',
    'Literal',
    'ObjectExpression',
    'TemplateLiteral',
    'UnaryExpression',
    'UpdateExpression',
]);

function getUselessTailAwaitMessage(operand) {
    const unwrapped = unwrapParenthesized(operand);
    if (unwrapped && NON_PROMISE_VALUE_TYPES.has(unwrapped.type)) {
        return 'Useless tail await on a non-promise value: remove await (keep async if a Promise is required).';
    }
    return 'Useless tail await: remove await, and drop async only when parameter evaluation and the expression cannot throw synchronously and always return a Promise (otherwise keep async to preserve the rejection boundary).';
}

const noUselessAsyncRule = {
    meta: {
        type: 'suggestion',
        docs: {
            description: 'Disallow useless single-statement tail async/await wrappers',
            recommended: false,
        },
        schema: [],
    },
    create(context) {
        function checkFunction(node) {
            if (!node.async || node.generator || !node.body) {
                return;
            }

            let tailAwait = null;
            if (node.type === 'ArrowFunctionExpression' && node.body.type !== 'BlockStatement') {
                const body = unwrapParenthesized(node.body);
                if (body?.type === 'AwaitExpression') {
                    tailAwait = body;
                }
            } else if (node.body.type === 'BlockStatement' && node.body.body.length === 1) {
                const [statement] = node.body.body;
                if (statement?.type === 'ReturnStatement' && statement.argument) {
                    const returned = unwrapParenthesized(statement.argument);
                    if (returned?.type === 'AwaitExpression') {
                        tailAwait = returned;
                    }
                }
            }

            if (!tailAwait || containsAwaitInCurrentFunction(tailAwait.argument)) {
                return;
            }

            context.report({
                node: tailAwait,
                message: getUselessTailAwaitMessage(tailAwait.argument),
            });
        }

        return {
            ArrowFunctionExpression: checkFunction,
            FunctionDeclaration: checkFunction,
            FunctionExpression: checkFunction,
        };
    },
};

const isOpeningBraceToken = (token) => token.type === 'Punctuator' && token.value === '{';
const isClosingBraceToken = (token) => token.type === 'Punctuator' && token.value === '}';

const objectCurlySpacingRule = {
    meta: {
        type: 'layout',
        docs: {
            description: 'Enforce consistent spacing inside curly braces for objects, destructuring, imports, exports, and object types',
            recommended: false,
        },
        fixable: 'whitespace',
        schema: [],
    },
    create(context) {
        const { sourceCode } = context;

        function checkBraces(openingBrace, closingBrace, isEmpty) {
            if (!openingBrace || !closingBrace) {
                return;
            }
            const first = sourceCode.getTokenAfter(openingBrace, { includeComments: true });
            if (!first) {
                return;
            }
            if (isEmpty) {
                if (
                    first === closingBrace &&
                    openingBrace.loc.end.line === closingBrace.loc.start.line &&
                    openingBrace.range[1] !== closingBrace.range[0]
                ) {
                    context.report({
                        loc: { start: openingBrace.loc.end, end: closingBrace.loc.start },
                        message: 'There should be no space inside empty curly braces.',
                        fix(fixer) {
                            return fixer.removeRange([openingBrace.range[1], closingBrace.range[0]]);
                        },
                    });
                }
                return;
            }

            if (openingBrace.loc.end.line === first.loc.start.line) {
                const between = sourceCode.text.slice(openingBrace.range[1], first.range[0]);
                if (between === '') {
                    context.report({
                        loc: openingBrace.loc,
                        message: "A space is required after '{'.",
                        fix(fixer) {
                            return fixer.insertTextAfter(openingBrace, ' ');
                        },
                    });
                } else if (between !== ' ') {
                    context.report({
                        loc: { start: openingBrace.loc.end, end: first.loc.start },
                        message: "Expected a single space after '{'.",
                        fix(fixer) {
                            return fixer.replaceTextRange([openingBrace.range[1], first.range[0]], ' ');
                        },
                    });
                }
            }

            const last = sourceCode.getTokenBefore(closingBrace, { includeComments: true });
            if (last && last.loc.end.line === closingBrace.loc.start.line) {
                const between = sourceCode.text.slice(last.range[1], closingBrace.range[0]);
                if (between === '') {
                    context.report({
                        loc: closingBrace.loc,
                        message: "A space is required before '}'.",
                        fix(fixer) {
                            return fixer.insertTextBefore(closingBrace, ' ');
                        },
                    });
                } else if (between !== ' ') {
                    context.report({
                        loc: { start: last.loc.end, end: closingBrace.loc.start },
                        message: "Expected a single space before '}'.",
                        fix(fixer) {
                            return fixer.replaceTextRange([last.range[1], closingBrace.range[0]], ' ');
                        },
                    });
                }
            }
        }

        function checkAttributes(node) {
            if (!node.source) {
                return;
            }
            if (node.attributes?.length) {
                const openingBrace = sourceCode.getTokenBefore(node.attributes[0], isOpeningBraceToken);
                const closingBrace = sourceCode.getTokenAfter(node.attributes.at(-1), isClosingBraceToken);
                checkBraces(openingBrace, closingBrace, false);
                return;
            }
            const lastToken = sourceCode.getLastToken(node);
            if (!lastToken || lastToken.range[0] <= node.source.range[1]) {
                return;
            }
            const openingBrace = sourceCode.getFirstTokenBetween(node.source, lastToken, isOpeningBraceToken);
            if (!openingBrace) {
                return;
            }
            const closingBrace = sourceCode.getTokenAfter(openingBrace, isClosingBraceToken);
            if (closingBrace && closingBrace.range[1] <= node.range[1]) {
                checkBraces(openingBrace, closingBrace, true);
            }
        }

        return {
            ObjectExpression(node) {
                checkBraces(sourceCode.getFirstToken(node), sourceCode.getLastToken(node), node.properties.length === 0);
            },
            ObjectPattern(node) {
                const openingBrace = sourceCode.getFirstToken(node, isOpeningBraceToken);
                if (!openingBrace) {
                    return;
                }
                const isEmpty = node.properties.length === 0;
                const closingBrace = isEmpty
                    ? sourceCode.getTokenAfter(openingBrace, isClosingBraceToken)
                    : sourceCode.getTokenAfter(node.properties.at(-1), isClosingBraceToken);
                checkBraces(openingBrace, closingBrace, isEmpty);
            },
            ImportDeclaration(node) {
                const namedSpecifiers = node.specifiers.filter((specifier) => specifier.type === 'ImportSpecifier');
                if (namedSpecifiers.length > 0) {
                    const openingBrace = sourceCode.getTokenBefore(namedSpecifiers[0], isOpeningBraceToken);
                    const closingBrace = sourceCode.getTokenAfter(namedSpecifiers.at(-1), isClosingBraceToken);
                    checkBraces(openingBrace, closingBrace, false);
                } else {
                    const openingBrace = sourceCode.getFirstToken(node, isOpeningBraceToken);
                    if (openingBrace && openingBrace.range[1] < node.source.range[0]) {
                        const closingBrace = sourceCode.getTokenAfter(openingBrace, isClosingBraceToken);
                        if (closingBrace && closingBrace.range[1] <= node.source.range[0]) {
                            checkBraces(openingBrace, closingBrace, true);
                        }
                    }
                }
                checkAttributes(node);
            },
            ExportNamedDeclaration(node) {
                if (!node.declaration) {
                    if (node.specifiers.length > 0) {
                        const openingBrace = sourceCode.getTokenBefore(node.specifiers[0], isOpeningBraceToken);
                        const closingBrace = sourceCode.getTokenAfter(node.specifiers.at(-1), isClosingBraceToken);
                        checkBraces(openingBrace, closingBrace, false);
                    } else {
                        const openingBrace = sourceCode.getFirstToken(node, isOpeningBraceToken);
                        if (openingBrace && (!node.source || openingBrace.range[1] < node.source.range[0])) {
                            const closingBrace = sourceCode.getTokenAfter(openingBrace, isClosingBraceToken);
                            if (closingBrace && closingBrace.range[1] <= (node.source ? node.source.range[0] : node.range[1])) {
                                checkBraces(openingBrace, closingBrace, true);
                            }
                        }
                    }
                }
                checkAttributes(node);
            },
            ExportAllDeclaration(node) {
                checkAttributes(node);
            },
            TSTypeLiteral(node) {
                checkBraces(sourceCode.getFirstToken(node), sourceCode.getLastToken(node), node.members.length === 0);
            },
            TSMappedType(node) {
                checkBraces(sourceCode.getFirstToken(node), sourceCode.getLastToken(node), false);
            },
        };
    },
};

function isFrontendVueSource(fileName) {
    return (hasRepoPathPrefix(fileName, 'app') || hasRepoPathPrefix(fileName, 'landing/app')) && !isTestSource(fileName);
}

function walkAst(root, visitor, { skipNestedFunctions = false } = {}) {
    if (!root || typeof root !== 'object') {
        return;
    }
    if (Array.isArray(root)) {
        for (const item of root) {
            walkAst(item, visitor, { skipNestedFunctions });
        }
        return;
    }
    if (typeof root.type !== 'string') {
        return;
    }
    if (root.type.startsWith('TS') && !TRANSPARENT_EXPRESSIONS.has(root.type)) {
        return;
    }
    if (visitor(root) === false) {
        return;
    }
    for (const [key, value] of Object.entries(root)) {
        if (SKIPPED_AST_KEYS.has(key) || !value || typeof value !== 'object') {
            continue;
        }
        if (skipNestedFunctions && NESTED_FUNCTION_TYPES.has(value.type)) {
            continue;
        }
        if (root.type === 'MemberExpression' && key === 'property' && !root.computed && value.type === 'Identifier') {
            continue;
        }
        if (root.type === 'Property' && key === 'key' && !root.computed && value.type === 'Identifier') {
            continue;
        }
        walkAst(value, visitor, { skipNestedFunctions });
    }
}

function collectPatternNames(pattern, out = new Set()) {
    if (!pattern) {
        return out;
    }
    if (pattern.type === 'Identifier') {
        out.add(pattern.name);
        return out;
    }
    if (pattern.type === 'AssignmentPattern') {
        return collectPatternNames(pattern.left, out);
    }
    if (pattern.type === 'RestElement') {
        return collectPatternNames(pattern.argument, out);
    }
    if (pattern.type === 'ArrayPattern') {
        for (const element of pattern.elements) {
            collectPatternNames(element, out);
        }
        return out;
    }
    if (pattern.type === 'ObjectPattern') {
        for (const property of pattern.properties) {
            collectPatternNames(property.type === 'Property' ? property.value : property, out);
        }
    }
    return out;
}

function getRootIdentifier(node) {
    let current = node;
    while (current) {
        if (TRANSPARENT_EXPRESSIONS.has(current.type)) {
            current = current.expression;
            continue;
        }
        if (current.type === 'MemberExpression') {
            current = current.object;
            continue;
        }
        if (current.type === 'Identifier') {
            return current;
        }
        return null;
    }
    return null;
}

function isCallTo(node, name) {
    return node?.type === 'CallExpression' && node.callee?.type === 'Identifier' && node.callee.name === name;
}

function getWatchFlushOption(optionsNode) {
    if (optionsNode?.type !== 'ObjectExpression') {
        return null;
    }
    for (const property of optionsNode.properties) {
        if (property.type === 'Property' && getStaticPropertyName(property) === 'flush') {
            return getLiteralValue(property.value);
        }
    }
    return null;
}

const VUE_MUTATING_METHODS = new Set(['add', 'clear', 'delete', 'pop', 'push', 'reverse', 'set', 'shift', 'sort', 'splice', 'unshift']);
const VUE_DOM_QUERY_METHODS = new Set([
    'getElementById',
    'getElementsByClassName',
    'getElementsByTagName',
    'querySelector',
    'querySelectorAll',
]);
const VUE_HEAVY_REF_TYPE_NAMES = new Set([
    'AbortController',
    'ArrayBuffer',
    'ILiveDiagnosticLease',
    'IMountedDocumentViewer',
    'IPdfImagePlacementDraft',
    'IPdfViewerExpose',
    'IntersectionObserver',
    'MutationObserver',
    'PDFDocumentProxy',
    'PDFPageProxy',
    'ResizeObserver',
    'Uint8Array',
    'Worker',
]);
const VUEUSE_EFFECT_COMPOSABLES = new Set([
    'onClickOutside',
    'useEventListener',
    'useIntersectionObserver',
    'useIntervalFn',
    'useLocalStorage',
    'useMutationObserver',
    'useRafFn',
    'useResizeObserver',
    'useSessionStorage',
    'useStorage',
    'useTimeoutFn',
]);
const VUE_LIFECYCLE_HOOKS = new Set(['onBeforeMount', 'onBeforeUnmount', 'onBeforeUpdate', 'onMounted', 'onUnmounted', 'onUpdated']);
const VUE_WATCH_CALLS = new Set(['watch', 'watchEffect', 'watchPostEffect', 'watchSyncEffect']);
const VUE_UTILS_FORBIDDEN_CALLS = new Set([
    'inject',
    'onBeforeUnmount',
    'onMounted',
    'onScopeDispose',
    'onUnmounted',
    'provide',
    'watch',
    'watchEffect',
    'watchPostEffect',
    'watchSyncEffect',
]);

function getDefinePropsCall(init) {
    const unwrapped = unwrapParenthesized(init);
    if (isCallTo(unwrapped, 'defineProps')) {
        return unwrapped;
    }
    if (isCallTo(unwrapped, 'withDefaults') && isCallTo(unwrapParenthesized(unwrapped.arguments[0]), 'defineProps')) {
        return unwrapped;
    }
    return null;
}

function collectFunctionLocalNames(fnNode) {
    const locals = new Set();
    for (const param of fnNode.params ?? []) {
        collectPatternNames(param, locals);
    }
    walkAst(
        fnNode.body,
        (node) => {
            if (node.type === 'VariableDeclarator') {
                collectPatternNames(node.id, locals);
            } else if (node.type === 'FunctionDeclaration' && node.id?.type === 'Identifier') {
                locals.add(node.id.name);
            } else if (node.type === 'CatchClause' && node.param) {
                collectPatternNames(node.param, locals);
            }
        },
        { skipNestedFunctions: true },
    );
    return locals;
}

function collectTypeReferenceNames(typeNode, out = new Set()) {
    if (!typeNode || typeof typeNode !== 'object') {
        return out;
    }
    if (Array.isArray(typeNode)) {
        for (const item of typeNode) {
            collectTypeReferenceNames(item, out);
        }
        return out;
    }
    if (typeNode.type === 'TSTypeReference' && typeNode.typeName?.type === 'Identifier') {
        out.add(typeNode.typeName.name);
    }
    for (const [key, value] of Object.entries(typeNode)) {
        if (SKIPPED_AST_KEYS.has(key) || !value || typeof value !== 'object') {
            continue;
        }
        collectTypeReferenceNames(value, out);
    }
    return out;
}

const vueSetupPropsIntegrityRule = makeArchitectureRule(
    'Prevent Vue 3.5 defineProps destructuring and watch source pitfalls',
    (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (!isFrontendVueSource(fileName)) {
            return {};
        }

        const destructuredProps = new Set();
        const propsObjects = new Set();

        function checkWatchSource(sourceNode) {
            const unwrapped = unwrapParenthesized(sourceNode);
            if (!unwrapped) {
                return;
            }
            if (unwrapped.type === 'ArrayExpression') {
                for (const element of unwrapped.elements) {
                    if (element) {
                        checkWatchSource(element);
                    }
                }
                return;
            }
            if (unwrapped.type === 'Identifier' && destructuredProps.has(unwrapped.name)) {
                context.report({
                    node: unwrapped,
                    message: `Wrap destructured prop "${unwrapped.name}" in a getter function () => ${unwrapped.name} when passing it to watch().`,
                });
                return;
            }
            if (unwrapped.type === 'MemberExpression') {
                const root = getRootIdentifier(unwrapped);
                if (root && propsObjects.has(root.name)) {
                    context.report({
                        node: unwrapped,
                        message: 'Wrap prop property access in a getter function () => ... when passing it to watch().',
                    });
                }
            }
        }

        function reportEagerPropRead(expr) {
            walkAst(
                expr,
                (node) => {
                    if (node.type === 'Identifier' && destructuredProps.has(node.name)) {
                        context.report({
                            node,
                            message: `Avoid eagerly evaluating destructured prop "${node.name}" at top-level setup; wrap in computed() or a getter () => ${node.name}.`,
                        });
                    }
                },
                { skipNestedFunctions: true },
            );
        }

        function isInsideNestedFunction(node) {
            for (let current = node.parent; current; current = current.parent) {
                if (NESTED_FUNCTION_TYPES.has(current.type)) {
                    return true;
                }
            }
            return false;
        }

        return {
            VariableDeclarator(node) {
                if (!getDefinePropsCall(node.init)) {
                    return;
                }
                if (node.id.type === 'Identifier') {
                    propsObjects.add(node.id.name);
                    return;
                }
                if (node.id.type !== 'ObjectPattern') {
                    return;
                }

                const siblingNames = collectPatternNames(node.id);
                for (const name of siblingNames) {
                    destructuredProps.add(name);
                }

                for (const property of node.id.properties) {
                    if (property.type === 'Property' && property.value?.type === 'AssignmentPattern') {
                        walkAst(property.value.right, (child) => {
                            if (child.type === 'Identifier' && siblingNames.has(child.name)) {
                                context.report({
                                    node: child,
                                    message: `Destructured defineProps default cannot reference sibling prop "${child.name}"; Vue hoists defaults out of setup().`,
                                });
                            }
                        });
                    }
                }
            },
            CallExpression(node) {
                if (isCallTo(node, 'watch') && node.arguments[0]) {
                    checkWatchSource(node.arguments[0]);
                }
            },
            IfStatement(node) {
                if (destructuredProps.size > 0 && !isInsideNestedFunction(node)) {
                    reportEagerPropRead(node.test);
                }
            },
            ConditionalExpression(node) {
                if (destructuredProps.size > 0 && !isInsideNestedFunction(node)) {
                    reportEagerPropRead(node.test);
                }
            },
            BinaryExpression(node) {
                if (destructuredProps.size > 0 && !isInsideNestedFunction(node)) {
                    reportEagerPropRead(node.left);
                    reportEagerPropRead(node.right);
                }
            },
            LogicalExpression(node) {
                if (destructuredProps.size > 0 && !isInsideNestedFunction(node)) {
                    reportEagerPropRead(node.left);
                    reportEagerPropRead(node.right);
                }
            },
        };
    },
);

const vueComputedPurityRule = makeArchitectureRule('Keep Vue computed() getters pure and reactive', (context) => {
    const fileName = toRepoPath(context.physicalFilename ?? context.filename);
    if (!isFrontendVueSource(fileName)) {
        return {};
    }

    const nonReactiveBindings = new Set();

    function checkGetterFunction(fnNode) {
        if (!fnNode || (fnNode.type !== 'ArrowFunctionExpression' && fnNode.type !== 'FunctionExpression')) {
            return;
        }
        const locals = collectFunctionLocalNames(fnNode);
        walkAst(
            fnNode.body,
            (node) => {
                if (node.type === 'Identifier' && nonReactiveBindings.has(node.name) && !locals.has(node.name)) {
                    context.report({
                        node,
                        message:
                            'useSlots() and useAttrs() are non-reactive; read them in the template or on render instead of inside computed().',
                    });
                    return;
                }
                if (node.type === 'AssignmentExpression' || node.type === 'UpdateExpression') {
                    const target = node.type === 'AssignmentExpression' ? node.left : node.argument;
                    const root = getRootIdentifier(target);
                    if (root && !locals.has(root.name)) {
                        context.report({
                            node,
                            message: 'computed() getters must be pure and must not mutate outer state.',
                        });
                    }
                    return;
                }
                if (node.type === 'CallExpression') {
                    const memberName = getMemberName(node.callee);
                    if (memberName && VUE_MUTATING_METHODS.has(memberName)) {
                        const root = getRootIdentifier(node.callee.object);
                        if (root && !locals.has(root.name)) {
                            context.report({
                                node,
                                message: `computed() getters must be pure; do not call mutating method .${memberName}() on non-local "${root.name}".`,
                            });
                        }
                    }
                    if (
                        (node.callee.type === 'Identifier' && node.callee.name === 'getComputedStyle') ||
                        (memberName && VUE_DOM_QUERY_METHODS.has(memberName) && getRootIdentifier(node.callee.object)?.name === 'document')
                    ) {
                        context.report({
                            node,
                            message: 'Do not query or measure the DOM inside computed(); DOM reads are not tracked by Vue reactivity.',
                        });
                    }
                }
            },
            { skipNestedFunctions: true },
        );
    }

    return {
        VariableDeclarator(node) {
            if (node.id.type === 'Identifier' && (isCallTo(node.init, 'useSlots') || isCallTo(node.init, 'useAttrs'))) {
                nonReactiveBindings.add(node.id.name);
            }
        },
        CallExpression(node) {
            if (isCallTo(node, 'computed') && node.arguments[0]) {
                const arg = unwrapParenthesized(node.arguments[0]);
                if (arg?.type === 'ArrowFunctionExpression' || arg?.type === 'FunctionExpression') {
                    checkGetterFunction(arg);
                } else if (arg?.type === 'ObjectExpression') {
                    const getter = arg.properties.find(
                        (property) => property.type === 'Property' && getStaticPropertyName(property) === 'get',
                    );
                    if (getter?.type === 'Property') {
                        checkGetterFunction(unwrapParenthesized(getter.value));
                    }
                }
            }
            if (isCallTo(node, 'watch') && node.arguments[0] && nonReactiveBindings.size > 0) {
                walkAst(node.arguments[0], (child) => {
                    if (child.type === 'Identifier' && nonReactiveBindings.has(child.name)) {
                        context.report({
                            node: child,
                            message: 'useSlots() and useAttrs() are non-reactive and cannot be watched.',
                        });
                    }
                });
            }
        },
    };
});

const vueReactivityIntegrityRule = makeArchitectureRule('Enforce Vue reactivity boundaries and typed injection keys', (context) => {
    const fileName = toRepoPath(context.physicalFilename ?? context.filename);
    if (!isFrontendVueSource(fileName)) {
        return {};
    }

    const shallowRefNames = new Set();
    const computedNames = new Set();

    function isInsideComputedOrWatch(node) {
        for (let current = node.parent; current; current = current.parent) {
            if (
                current.type === 'CallExpression' &&
                current.callee?.type === 'Identifier' &&
                (current.callee.name === 'computed' || VUE_WATCH_CALLS.has(current.callee.name))
            ) {
                return true;
            }
        }
        return false;
    }

    return {
        VariableDeclarator(node) {
            if (node.id.type !== 'Identifier') {
                return;
            }
            const init = unwrapParenthesized(node.init);
            if (isCallTo(init, 'shallowRef')) {
                shallowRefNames.add(node.id.name);
            } else if (isCallTo(init, 'computed')) {
                computedNames.add(node.id.name);
            }
        },
        CallExpression(node) {
            if (isCallTo(node, 'readonly') && node.arguments[0]) {
                const arg = unwrapParenthesized(node.arguments[0]);
                if (arg?.type === 'Identifier' && shallowRefNames.has(arg.name)) {
                    context.report({
                        node,
                        message: 'Use shallowReadonly() instead of readonly() on a shallowRef to avoid deep proxying.',
                    });
                } else if (arg?.type === 'Identifier' && computedNames.has(arg.name)) {
                    context.report({
                        node,
                        message: 'ComputedRef is already read-only; return it directly instead of wrapping it in deep readonly().',
                    });
                }
            }

            if (isCallTo(node, 'reactive') && node.arguments[0]) {
                const arg = unwrapParenthesized(node.arguments[0]);
                if (arg?.type === 'CallExpression' && arg.callee?.type === 'Identifier' && /^use[A-Z]/u.test(arg.callee.name)) {
                    context.report({
                        node,
                        message:
                            'Do not wrap a composable return object in reactive(); it deeply proxies non-reactive handles and ref wrappers.',
                    });
                }
            }

            if ((isCallTo(node, 'provide') || isCallTo(node, 'inject')) && node.arguments[0]) {
                if (getLiteralValue(node.arguments[0]) !== null) {
                    context.report({
                        node: node.arguments[0],
                        message: 'Use a typed Symbol InjectionKey<T> instead of a string literal for provide()/inject().',
                    });
                }
            }

            if (isCallTo(node, 'ref') && node.typeArguments?.params?.length) {
                const typeNames = collectTypeReferenceNames(node.typeArguments.params);
                for (const typeName of typeNames) {
                    if (VUE_HEAVY_REF_TYPE_NAMES.has(typeName)) {
                        context.report({
                            node,
                            message: `Use shallowRef() (or a plain non-reactive variable) instead of deep ref() for "${typeName}".`,
                        });
                        break;
                    }
                }
            }

            if (
                isInsideComputedOrWatch(node) &&
                (isCallTo(node, 'getScanCleanupPageOverrideDefaults') ||
                    (isCallTo(node, 'getScanCleanupPageOverride') && node.arguments.length < 3))
            ) {
                context.report({
                    node,
                    message:
                        'Pass explicit reactive pageOverrideDefaults to getScanCleanupPageOverride() inside computed()/watch() instead of relying on the non-reactive WeakMap fallback.',
                });
            }
        },
    };
});

const vueLifecycleAndScopeRule = makeArchitectureRule('Enforce Vue lifecycle, watcher cleanup, and effect-scope discipline', (context) => {
    const fileName = toRepoPath(context.physicalFilename ?? context.filename);
    if (!isFrontendVueSource(fileName)) {
        return {};
    }

    const isVueFile = fileName.endsWith('.vue');
    const isUtilsFile = hasRepoPathPrefix(fileName, 'app/utils');
    const isPluginFile = hasRepoPathPrefix(fileName, 'app/plugins');
    const localAsyncFunctions = new Map();
    let hotDisposeNode = null;
    let hasVueAppOnUnmount = false;

    function getEnclosingCallbackKind(node) {
        let sawFunction = false;
        for (let current = node.parent; current; current = current.parent) {
            if (current.type === 'ArrowFunctionExpression' || current.type === 'FunctionExpression') {
                sawFunction = true;
                const parent = current.parent;
                if (parent?.type === 'CallExpression' && parent.arguments.includes(current)) {
                    const calleeName = getCalleeName(parent.callee);
                    if (calleeName === 'run' && getCalleeName(parent.callee?.object) !== 'window') {
                        return 'effect-scope';
                    }
                    if (calleeName && VUE_LIFECYCLE_HOOKS.has(calleeName)) {
                        return `lifecycle:${calleeName}`;
                    }
                    if (calleeName && VUE_WATCH_CALLS.has(calleeName)) {
                        return `watch:${calleeName}`;
                    }
                    if (calleeName === 'addEventListener') {
                        return 'event-listener';
                    }
                }
            } else if (current.type === 'FunctionDeclaration') {
                sawFunction = true;
            }
        }
        return sawFunction ? 'function' : 'module-top';
    }

    function hasSsrClientGuard(node) {
        for (let current = node.parent; current; current = current.parent) {
            if (current.type === 'IfStatement') {
                const testText = context.sourceCode.getText(current.test);
                if (/typeof\s+(?:window|document)|import\.meta\.client/u.test(testText)) {
                    return true;
                }
            }
            if (current.type === 'ConditionalExpression') {
                const testText = context.sourceCode.getText(current.test);
                if (/typeof\s+(?:window|document)|import\.meta\.client/u.test(testText)) {
                    return true;
                }
            }
        }
        return false;
    }

    function callbackCallsOnWatcherCleanup(fnNode) {
        let found = false;
        walkAst(
            fnNode.body,
            (child) => {
                if (isCallTo(child, 'onWatcherCleanup')) {
                    found = true;
                    return false;
                }
                return true;
            },
            { skipNestedFunctions: true },
        );
        return found;
    }

    function checkPostFlushNoNextTick(fnNode) {
        if (!fnNode?.body) {
            return;
        }
        walkAst(
            fnNode.body,
            (child) => {
                if (isCallTo(child, 'nextTick')) {
                    context.report({
                        node: child,
                        message:
                            'Avoid calling nextTick() inside a {flush: "post"} watcher or watchPostEffect; post-flush callbacks already run after DOM updates.',
                    });
                }
            },
            { skipNestedFunctions: true },
        );
    }

    function resolveWatchCallback(argNode) {
        const unwrapped = unwrapParenthesized(argNode);
        if (!unwrapped) {
            return null;
        }
        if (unwrapped.type === 'ArrowFunctionExpression' || unwrapped.type === 'FunctionExpression') {
            return unwrapped;
        }
        if (unwrapped.type === 'Identifier') {
            return localAsyncFunctions.get(unwrapped.name) ?? null;
        }
        return null;
    }

    return {
        Program(programNode) {
            for (const stmt of programNode.body) {
                if (stmt.type === 'FunctionDeclaration' && stmt.async && stmt.id?.type === 'Identifier') {
                    localAsyncFunctions.set(stmt.id.name, stmt);
                } else if (stmt.type === 'VariableDeclaration') {
                    for (const decl of stmt.declarations) {
                        const init = unwrapParenthesized(decl.init);
                        if (
                            decl.id.type === 'Identifier' &&
                            init &&
                            (init.type === 'ArrowFunctionExpression' || init.type === 'FunctionExpression') &&
                            init.async
                        ) {
                            localAsyncFunctions.set(decl.id.name, init);
                        }
                    }
                }
            }
        },
        CallExpression(node) {
            const calleeName = node.callee?.type === 'Identifier' ? node.callee.name : null;

            if (isUtilsFile && calleeName && VUE_UTILS_FORBIDDEN_CALLS.has(calleeName)) {
                context.report({
                    node,
                    message: `Keep Vue lifecycle/watcher call "${calleeName}()" out of app/utils/; move composable logic into app/composables/ with a use* name.`,
                });
            }

            if (isPluginFile) {
                if (getMemberName(node.callee) === 'onUnmount') {
                    hasVueAppOnUnmount = true;
                }
                const disposeReceiver = node.callee?.type === 'MemberExpression' ? unwrapParenthesized(node.callee.object) : null;
                if (
                    getMemberName(node.callee) === 'dispose' &&
                    disposeReceiver?.type === 'MemberExpression' &&
                    getMemberName(disposeReceiver) === 'hot' &&
                    disposeReceiver.object?.type === 'MetaProperty'
                ) {
                    hotDisposeNode = node;
                }
            }

            if (calleeName && VUEUSE_EFFECT_COMPOSABLES.has(calleeName)) {
                const enclosing = getEnclosingCallbackKind(node);
                if (!isVueFile && enclosing === 'module-top') {
                    context.report({
                        node,
                        message: `Do not call "${calleeName}()" at module top level outside an active EffectScope; wrap inside a composable or createSharedComposable().`,
                    });
                } else if (enclosing.startsWith('lifecycle:') || enclosing.startsWith('watch:') || enclosing === 'event-listener') {
                    context.report({
                        node,
                        message: `Do not call VueUse composable "${calleeName}()" inside a lifecycle hook, watcher, or event listener; hoist to top-level setup or use native APIs with explicit cleanup.`,
                    });
                }
            }

            if (calleeName === 'useEventListener' && node.arguments[0]) {
                const target = unwrapParenthesized(node.arguments[0]);
                if (
                    target?.type === 'Identifier' &&
                    (target.name === 'window' || target.name === 'document') &&
                    getEnclosingCallbackKind(node) !== 'event-listener' &&
                    !hasSsrClientGuard(node)
                ) {
                    const replacement = target.name === 'window' ? 'defaultWindow (or omit target)' : 'defaultDocument';
                    context.report({
                        node: target,
                        message: `Pass ${replacement} instead of bare "${target.name}" to useEventListener() for SSR safety.`,
                    });
                }
            }

            if (calleeName === 'watch') {
                const cb = resolveWatchCallback(node.arguments[1]);
                const flush = getWatchFlushOption(node.arguments[2]);
                if (flush === 'post' && cb) {
                    checkPostFlushNoNextTick(cb);
                }
                if (cb?.async && cb.params.length < 3 && !callbackCallsOnWatcherCleanup(cb)) {
                    context.report({
                        node: node.arguments[1],
                        message:
                            'Async watch() callbacks must register cancellation via the 3rd onCleanup parameter or onWatcherCleanup() to prevent stale races and post-unmount writes.',
                    });
                }
            } else if (calleeName === 'watchEffect' || calleeName === 'watchPostEffect' || calleeName === 'watchSyncEffect') {
                const cb = resolveWatchCallback(node.arguments[0]);
                const flush = calleeName === 'watchPostEffect' ? 'post' : getWatchFlushOption(node.arguments[1]);
                if (flush === 'post' && cb) {
                    checkPostFlushNoNextTick(cb);
                }
                if (cb?.async && cb.params.length < 1 && !callbackCallsOnWatcherCleanup(cb)) {
                    context.report({
                        node: node.arguments[0],
                        message:
                            'Async watchEffect() callbacks must register cancellation via the onCleanup parameter or onWatcherCleanup().',
                    });
                }
            }
        },
        'Program:exit'() {
            if (isPluginFile && hotDisposeNode && !hasVueAppOnUnmount) {
                context.report({
                    node: hotDisposeNode,
                    message:
                        'Client plugins registering import.meta.hot.dispose() cleanup must also wire nuxtApp.vueApp.onUnmount() cleanup.',
                });
            }
        },
    };
});

const TS_PRODUCTION_ROOT_RE = /^(?:app|electron|packages|server|landing|scripts)\//u;
const TS_ROOT_CONFIG_FILES = new Set(['nuxt.config.ts', 'vitest.config.ts', 'vitest.shared.config.ts']);

function isProductionTsSource(fileName) {
    if (
        !/\.(?:ts|tsx|mts|cts|vue)$/u.test(fileName) ||
        fileName.endsWith('.d.ts') ||
        fileName.endsWith('.d.mts') ||
        fileName.endsWith('.generated.ts') ||
        /\.(?:test|spec)\.[^.]+$/u.test(fileName)
    ) {
        return false;
    }
    return TS_PRODUCTION_ROOT_RE.test(fileName) || TS_ROOT_CONFIG_FILES.has(fileName);
}

function isJsonParseCall(node) {
    return (
        node?.type === 'CallExpression' &&
        node.callee?.type === 'MemberExpression' &&
        !node.callee.computed &&
        node.callee.object?.type === 'Identifier' &&
        node.callee.object.name === 'JSON' &&
        node.callee.property?.type === 'Identifier' &&
        node.callee.property.name === 'parse'
    );
}

function isAwaitResponseJsonCall(node) {
    if (node?.type !== 'AwaitExpression') {
        return false;
    }
    const call = unwrapParenthesized(node.argument);
    return call?.type === 'CallExpression' && getMemberName(call.callee) === 'json' && call.arguments.length === 0;
}

function isPromiseLikeTypeNode(node) {
    return (
        node?.type === 'TSTypeReference' &&
        node.typeName?.type === 'Identifier' &&
        (node.typeName.name === 'Promise' || node.typeName.name === 'PromiseLike')
    );
}

const tsNoUnsafeTypeEscapesRule = makeArchitectureRule(
    'Disallow unsafe TypeScript type escapes (double casts, as never, JSON.parse casts, catch error casts, boolean widening, void value unions)',
    (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (!isProductionTsSource(fileName)) {
            return {};
        }

        const catchParamStack = [];

        return {
            CatchClause(node) {
                const names = new Set();
                if (node.param) {
                    collectPatternNames(node.param, names);
                }
                catchParamStack.push(names);
            },
            'CatchClause:exit'() {
                catchParamStack.pop();
            },
            TSAsExpression(node) {
                const inner = unwrapParenthesized(node.expression);
                const targetType = node.typeAnnotation;

                if (
                    inner?.type === 'TSAsExpression' &&
                    (inner.typeAnnotation?.type === 'TSUnknownKeyword' || inner.typeAnnotation?.type === 'TSAnyKeyword')
                ) {
                    context.report({
                        node,
                        message:
                            'Avoid double type assertions (`as unknown as T`); fix the underlying type contract or validate at the boundary.',
                    });
                    return;
                }

                if (
                    targetType?.type === 'TSNeverKeyword' ||
                    (targetType?.type === 'TSArrayType' && targetType.elementType?.type === 'TSNeverKeyword')
                ) {
                    context.report({
                        node,
                        message: 'Avoid `as never` type escapes; model the generic or discriminated union contract directly.',
                    });
                    return;
                }

                if ((isJsonParseCall(inner) || isAwaitResponseJsonCall(inner)) && targetType?.type !== 'TSUnknownKeyword') {
                    context.report({
                        node,
                        message:
                            'Do not assert the result of JSON.parse() or response.json() directly; parse as unknown and validate with Valibot or a type guard.',
                    });
                    return;
                }

                if (inner?.type === 'Literal' && typeof inner.value === 'boolean' && targetType?.type === 'TSBooleanKeyword') {
                    context.report({
                        node,
                        message:
                            'Annotate the variable (`let flag: boolean = false`) instead of widening a boolean literal with `as boolean`.',
                    });
                    return;
                }

                if (
                    inner?.type === 'Identifier' &&
                    targetType?.type !== 'TSUnknownKeyword' &&
                    catchParamStack.some((names) => names.has(inner.name))
                ) {
                    context.report({
                        node,
                        message: `Do not cast caught error "${inner.name}" with \`as\`; narrow it with \`instanceof Error\`, \`isErrnoException()\`, or a type guard.`,
                    });
                }
            },
            TSUnionType(node) {
                const voidNode = node.types.find((member) => member.type === 'TSVoidKeyword');
                if (!voidNode) {
                    return;
                }
                const otherMembers = node.types.filter((member) => member.type !== 'TSVoidKeyword');
                if (otherMembers.length > 0 && otherMembers.every((member) => isPromiseLikeTypeNode(member))) {
                    return;
                }
                context.report({
                    node: voidNode,
                    message: 'Do not use `void` inside a value union; use `undefined` instead.',
                });
            },
            TSEnumDeclaration(node) {
                context.report({
                    node,
                    message: 'Do not use TypeScript `enum`; use `as const` object/tuple tables and string literal unions instead.',
                });
            },
        };
    },
);

const AUTO_INFERRED_ARRAY_PREDICATE_METHODS = new Set(['filter', 'find', 'every']);

function isNullOrUndefinedExpr(node) {
    const expr = unwrapParenthesized(node);
    return (expr?.type === 'Literal' && expr.value === null) || (expr?.type === 'Identifier' && expr.name === 'undefined');
}

function isSimpleNarrowingCheck(node, paramName) {
    const expr = unwrapParenthesized(node);
    if (!expr) {
        return false;
    }
    if (expr.type === 'BinaryExpression') {
        const left = unwrapParenthesized(expr.left);
        const right = unwrapParenthesized(expr.right);
        if (expr.operator === '!==' || expr.operator === '!=') {
            if (left?.type === 'Identifier' && left.name === paramName && isNullOrUndefinedExpr(right)) {
                return true;
            }
            if (right?.type === 'Identifier' && right.name === paramName && isNullOrUndefinedExpr(left)) {
                return true;
            }
        }
        if (expr.operator === '===') {
            const isTypeofParam = (n) =>
                n?.type === 'UnaryExpression' &&
                n.operator === 'typeof' &&
                unwrapParenthesized(n.argument)?.type === 'Identifier' &&
                unwrapParenthesized(n.argument).name === paramName;
            if ((isTypeofParam(left) && right?.type === 'Literal') || (isTypeofParam(right) && left?.type === 'Literal')) {
                return true;
            }
            const isParamProp = (n) =>
                n?.type === 'MemberExpression' &&
                !n.computed &&
                unwrapParenthesized(n.object)?.type === 'Identifier' &&
                unwrapParenthesized(n.object).name === paramName;
            if (
                (isParamProp(left) && (right?.type === 'Literal' || right?.type === 'Identifier')) ||
                (isParamProp(right) && (left?.type === 'Literal' || left?.type === 'Identifier'))
            ) {
                return true;
            }
            if (
                (left?.type === 'Identifier' && left.name === paramName && (right?.type === 'Literal' || right?.type === 'Identifier')) ||
                (right?.type === 'Identifier' && right.name === paramName && (left?.type === 'Literal' || left?.type === 'Identifier'))
            ) {
                return true;
            }
        }
        if (expr.operator === 'instanceof' && left?.type === 'Identifier' && left.name === paramName) {
            return true;
        }
    }
    if (expr.type === 'LogicalExpression' && expr.operator === '||') {
        return isSimpleNarrowingCheck(expr.left, paramName) && isSimpleNarrowingCheck(expr.right, paramName);
    }
    return false;
}

function isBooleanWrapperOnParam(node, paramName) {
    const expr = unwrapParenthesized(node);
    if (
        expr?.type !== 'CallExpression' ||
        expr.callee?.type !== 'Identifier' ||
        expr.callee.name !== 'Boolean' ||
        expr.arguments.length !== 1
    ) {
        return false;
    }
    const arg = unwrapParenthesized(expr.arguments[0]);
    if (arg?.type === 'Identifier' && arg.name === paramName) {
        return true;
    }
    if (arg?.type === 'ChainExpression') {
        const inner = unwrapParenthesized(arg.expression);
        if (
            inner?.type === 'CallExpression' &&
            inner.callee?.type === 'MemberExpression' &&
            !inner.callee.computed &&
            unwrapParenthesized(inner.callee.object)?.type === 'Identifier' &&
            unwrapParenthesized(inner.callee.object).name === paramName
        ) {
            return true;
        }
    }
    return false;
}

const tsNoRedundantInlineTypePredicateRule = makeArchitectureRule(
    'Disallow redundant inline array-callback type predicates that TypeScript 5.5+ infers automatically',
    (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (!isProductionTsSource(fileName)) {
            return {};
        }

        return {
            CallExpression(node) {
                const methodName = getMemberName(node.callee);
                if (!methodName || !AUTO_INFERRED_ARRAY_PREDICATE_METHODS.has(methodName)) {
                    return;
                }
                const callback = unwrapParenthesized(node.arguments[0]);
                if (
                    callback?.type !== 'ArrowFunctionExpression' ||
                    callback.body?.type === 'BlockStatement' ||
                    callback.params.length !== 1 ||
                    callback.params[0]?.type !== 'Identifier'
                ) {
                    return;
                }
                const predicate = callback.returnType?.typeAnnotation;
                if (
                    predicate?.type !== 'TSTypePredicate' ||
                    predicate.asserts ||
                    predicate.parameterName?.type !== 'Identifier' ||
                    predicate.parameterName.name !== callback.params[0].name
                ) {
                    return;
                }

                const paramName = callback.params[0].name;
                const body = unwrapParenthesized(callback.body);
                if (isBooleanWrapperOnParam(body, paramName)) {
                    context.report({
                        node: predicate,
                        message:
                            'Avoid `Boolean(...)` with an explicit type predicate; write an explicit narrowing check (e.g. `value !== null && value.length > 0`) so TypeScript infers and verifies the predicate automatically.',
                    });
                    return;
                }
                if (
                    isSimpleNarrowingCheck(body, paramName) ||
                    (body?.type === 'LogicalExpression' &&
                        body.operator === '&&' &&
                        (isSimpleNarrowingCheck(body.left, paramName) || isSimpleNarrowingCheck(body.right, paramName)))
                ) {
                    context.report({
                        node: predicate,
                        message:
                            'Remove redundant inline type predicate (`x is T`); TypeScript 5.5+ infers and verifies this narrowing check automatically.',
                    });
                }
            },
        };
    },
);

const MESSAGE_LISTENER_METHODS = new Set(['on', 'once', 'addListener']);

const tsNoAsyncMessageListenerRule = makeArchitectureRule(
    'Disallow passing async callbacks directly to EventEmitter/MessagePort "message" listeners',
    (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (!isProductionTsSource(fileName)) {
            return {};
        }

        return {
            CallExpression(node) {
                const methodName = getMemberName(node.callee);
                if (!methodName || !MESSAGE_LISTENER_METHODS.has(methodName) || getLiteralValue(node.arguments[0]) !== 'message') {
                    return;
                }
                const listener = unwrapParenthesized(node.arguments[1]);
                if ((listener?.type === 'ArrowFunctionExpression' || listener?.type === 'FunctionExpression') && listener.async) {
                    context.report({
                        node: listener,
                        message:
                            'Do not pass an async listener directly to `.on("message", ...)`; wrap it in a synchronous callback with explicit rejection handling.',
                    });
                }
            },
        };
    },
);

const noLegacyEslintDisableRule = makeArchitectureRule('Disallow legacy eslint-disable comments in an oxlint repository', (context) => ({
    Program() {
        const sourceCode = context.sourceCode ?? context.getSourceCode?.();
        const comments = sourceCode?.getAllComments?.() ?? [];
        for (const comment of comments) {
            if (/^\s*eslint-disable(?:-next-line|-line)?\b/u.test(comment.value)) {
                context.report({
                    loc: comment.loc,
                    message: 'Use oxlint-disable directives (or remove the suppression) instead of legacy eslint-disable comments.',
                });
            }
        }
    },
}));

const tsInterfaceNamingRule = makeArchitectureRule(
    'Enforce I-prefix naming on TypeScript interface declarations outside ambient module augmentations',
    (context) => {
        const fileName = toRepoPath(context.physicalFilename ?? context.filename);
        if (
            !/\.(?:ts|tsx|mts|cts|vue)$/u.test(fileName) ||
            fileName.endsWith('.d.ts') ||
            fileName.endsWith('.d.mts') ||
            fileName.endsWith('.generated.ts')
        ) {
            return {};
        }

        let ambientModuleDepth = 0;

        return {
            TSModuleDeclaration() {
                ambientModuleDepth += 1;
            },
            'TSModuleDeclaration:exit'() {
                ambientModuleDepth -= 1;
            },
            TSInterfaceDeclaration(node) {
                if (ambientModuleDepth > 0 || node.id?.type !== 'Identifier') {
                    return;
                }
                if (!/^I[A-Z]/u.test(node.id.name)) {
                    context.report({
                        node: node.id,
                        message: `TypeScript interface "${node.id.name}" must start with "I" followed by an uppercase letter (e.g. "I${node.id.name}").`,
                    });
                }
            },
        };
    },
);

const SINGLE_RENDERER_APP_VERSION_OWNER_MESSAGE =
    'Read the application version through resolveRendererAppVersion() from @app/utils/appVersion instead of runtimeConfig.public.appVersion.';

function isPublicConfigObject(node) {
    if (!node) {
        return false;
    }
    if (node.type === 'ChainExpression') {
        return isPublicConfigObject(node.expression);
    }
    return (
        node.type === 'MemberExpression' &&
        !node.computed &&
        node.property?.type === 'Identifier' &&
        node.property.name === 'public' &&
        (getStaticMemberPath(node.object)?.toLowerCase().includes('runtimeconfig') ||
            (node.object?.type === 'CallExpression' &&
                node.object.callee?.type === 'Identifier' &&
                node.object.callee.name === 'useRuntimeConfig'))
    );
}

const singleRendererAppVersionOwnerRule = {
    meta: {
        type: 'problem',
        docs: {
            description: 'Enforce reading renderer appVersion through the single owner app/utils/appVersion.ts',
            recommended: false,
        },
        schema: [],
    },
    create(context) {
        const repoPath = getSentryRepoPath(context);
        if (!repoPath.startsWith('app/') || repoPath === 'app/utils/appVersion.ts' || /\.(?:test|spec)\.[^.]+$/u.test(repoPath)) {
            return {};
        }

        return {
            MemberExpression(node) {
                if (
                    !node.computed &&
                    node.property?.type === 'Identifier' &&
                    node.property.name === 'appVersion' &&
                    isPublicConfigObject(node.object)
                ) {
                    context.report({
                        node,
                        message: SINGLE_RENDERER_APP_VERSION_OWNER_MESSAGE,
                    });
                }
            },
            VariableDeclarator(node) {
                if (node.id?.type !== 'ObjectPattern' || !isPublicConfigObject(node.init)) {
                    return;
                }
                for (const property of node.id.properties) {
                    if (property?.type === 'Property' && getStaticPropertyName(property) === 'appVersion') {
                        context.report({
                            node: property,
                            message: SINGLE_RENDERER_APP_VERSION_OWNER_MESSAGE,
                        });
                    }
                }
            },
        };
    },
};

const LEGACY_BROWSER_BUILTINS_MODULE = '@app/platform/legacyBrowserBuiltins';

// Each worker has its own globals, so every worker entry installs the
// Firefox 115 ESR fallbacks itself, before its other imports evaluate.
const workerLegacyBrowserBuiltinsRule = {
    meta: {
        type: 'problem',
        messages: { first: `A worker entry must import '${LEGACY_BROWSER_BUILTINS_MODULE}' before its other imports.` },
    },
    create(context) {
        const file = toRepoPath(context.physicalFilename ?? context.filename);
        if (!file.startsWith('app/') || !file.endsWith('.worker.ts')) {
            return {};
        }
        return {
            Program(node) {
                const first = node.body.find((statement) => statement.type === 'ImportDeclaration');
                if (first?.source.value !== LEGACY_BROWSER_BUILTINS_MODULE || first.specifiers.length > 0) {
                    context.report({ node: first ?? node, messageId: 'first' });
                }
            },
        };
    },
};

const noShellIdentityBranching = {
    meta: { type: 'problem', messages: { shell: 'Select platform capabilities at the composition root, not by shell identity.' } },
    create(context) {
        const file = toRepoPath(context.physicalFilename ?? context.filename);
        if (
            !file.startsWith('app/') ||
            file.startsWith('app/platform/android/') ||
            file === 'app/platform/androidPlatformApi.ts' ||
            file === 'app/utils/platform.ts'
        ) {
            return {};
        }
        const report = (node) => context.report({ node, messageId: 'shell' });
        const allowUa = file === 'app/platform/browser/browserPickedFileCopies.ts' || file === 'app/utils/browserEngine.ts';
        const identity = new Set(['Capacitor', '__EVB_ANDROID_SHELL__', 'EVB_ANDROID_BUILD']);
        function checkLiteral(node) {
            const text = getLiteralValue(node);
            if (
                identity.has(text) ||
                text?.startsWith('@capacitor/') ||
                (!allowUa && (/android/iu.test(node.regex?.pattern ?? '') || text?.toLowerCase() === 'android'))
            ) {
                report(node);
            }
        }
        return {
            Program(node) {
                if (/\.android\.(?:ts|vue)$/u.test(file)) {
                    report(node);
                }
            },
            Identifier(node) {
                if (identity.has(node.name)) {
                    report(node);
                }
            },
            Literal: checkLiteral,
            TemplateLiteral: checkLiteral,
        };
    },
};

const BODY_MUTATION_OBSERVER_ALLOWLIST = new Set([
    // Dev-only <DevOnly> wrapper for agentation-vue3; excluded from production builds.
    'app/components/AgentationWidget.vue',
]);

function referencesDocumentBody(node) {
    if (!node) {
        return false;
    }
    if (TRANSPARENT_EXPRESSIONS.has(node.type)) {
        return referencesDocumentBody(node.expression);
    }
    if (node.type === 'ConditionalExpression') {
        return referencesDocumentBody(node.consequent) || referencesDocumentBody(node.alternate);
    }
    if (node.type === 'LogicalExpression') {
        return referencesDocumentBody(node.left) || referencesDocumentBody(node.right);
    }
    if (node.type === 'ArrowFunctionExpression' || node.type === 'FunctionExpression') {
        return referencesDocumentBody(node.body);
    }
    if (node.type === 'MemberExpression' && getMemberName(node) === 'body') {
        const object = node.object?.type === 'ChainExpression' ? node.object.expression : node.object;
        const objectName = getReferenceName(object);
        return objectName === 'document';
    }
    return false;
}

const noBodyMutationObserverRule = makeArchitectureRule('Do not attach MutationObserver to document.body in app code', (context) => {
    const fileName = toRepoPath(context.physicalFilename ?? context.filename);
    if (!hasRepoPathPrefix(fileName, 'app') || isTestSource(fileName) || BODY_MUTATION_OBSERVER_ALLOWLIST.has(fileName)) {
        return {};
    }

    const message = 'Do not observe document.body with MutationObserver; update shell state directly from its owner.';
    return {
        CallExpression(node) {
            const calleeName = getReferenceName(node.callee);
            if (calleeName === 'useMutationObserver' && referencesDocumentBody(node.arguments[0])) {
                context.report({ node, message });
                return;
            }
            if (calleeName === 'observe' && node.callee.type === 'MemberExpression' && referencesDocumentBody(node.arguments[0])) {
                context.report({ node, message });
            }
        },
    };
});

export default {
    rules: {
        ...architectureRules,
        'no-body-mutation-observer': noBodyMutationObserverRule,
        'no-raw-wasm-instantiation': noRawWasmInstantiationRule,
        'object-curly-spacing': objectCurlySpacingRule,
        'single-renderer-app-version-owner': singleRendererAppVersionOwnerRule,
        'no-core-correctness-timers': {
            meta: {
                type: 'problem',
                docs: {
                    description: 'Disallow correctness timers in the new viewer core',
                    recommended: true,
                },
                schema: [],
            },
            create(context) {
                const repoPath = toRepoPath(context.physicalFilename ?? context.filename);
                const guarded = ['app/modules/document-viewer/viewport/', 'app/modules/pdf-viewer/runtime/viewport/'].some((root) =>
                    repoPath.startsWith(root),
                );
                if (!guarded) {
                    return {};
                }

                const timers = new Set(['setTimeout', 'setInterval']);
                const timerGlobals = new Set(['window', 'globalThis', 'self']);
                return {
                    CallExpression(node) {
                        const { callee } = node;
                        const isBareTimer = callee.type === 'Identifier' && timers.has(callee.name);
                        const isGlobalTimer =
                            callee.type === 'MemberExpression' &&
                            !callee.computed &&
                            callee.object.type === 'Identifier' &&
                            timerGlobals.has(callee.object.name) &&
                            callee.property.type === 'Identifier' &&
                            timers.has(callee.property.name);
                        if (isBareTimer || isGlobalTimer) {
                            context.report({
                                node,
                                message: 'New viewer-core coordination must use abortable state/epochs, not correctness timers.',
                            });
                        }
                    },
                };
            },
        },
        'no-raw-red-presentation': noRawRedPresentationRule,
        'no-useless-async': noUselessAsyncRule,
        'e2e-click-as-user': e2eClickAsUserRule,
        'vue-setup-props-integrity': vueSetupPropsIntegrityRule,
        'vue-computed-purity': vueComputedPurityRule,
        'vue-reactivity-integrity': vueReactivityIntegrityRule,
        'vue-lifecycle-and-scope': vueLifecycleAndScopeRule,
        'ts-no-unsafe-type-escapes': tsNoUnsafeTypeEscapesRule,
        'ts-no-redundant-inline-type-predicate': tsNoRedundantInlineTypePredicateRule,
        'ts-no-async-message-listener': tsNoAsyncMessageListenerRule,
        'no-shell-identity-branching': noShellIdentityBranching,
        'worker-legacy-browser-builtins': workerLegacyBrowserBuiltinsRule,
        'no-legacy-eslint-disable': noLegacyEslintDisableRule,
        'ts-interface-naming': tsInterfaceNamingRule,
    },
};
