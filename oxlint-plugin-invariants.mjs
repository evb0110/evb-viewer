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
    'pdfjs-read-only-surface': makeArchitectureRule('Keep PDF.js on the read-only renderer surface', (context) => {
        if (!isProductionSource(toRepoPath(context.physicalFilename ?? context.filename))) {
            return {};
        }
        return {
            CallExpression(node) {
                // The product reserves this member name for the PDF.js writer API. The document-store save is a free function.
                if (getMemberName(node.callee) === 'saveDocument') {
                    context.report({ node, message: 'PDF.js is read-only. Write PDFs through pdf-page-ops and the document store.' });
                }
            },
        };
    }),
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
    'annotation-storage-public-access': makeArchitectureRule('Keep PDF.js annotationStorage internals unused', (context) => {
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
                            'PDF.js annotationStorage stays unused: the EVB annotation store owns annotation state. Remove this annotationStorage access.',
                    });
                }
            },
        };
    }),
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

export default {
    rules: {
        ...architectureRules,
        'no-raw-wasm-instantiation': noRawWasmInstantiationRule,
        'object-curly-spacing': objectCurlySpacingRule,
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
    },
};
