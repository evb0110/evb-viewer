'use strict';
/** @type {TManifest} */
const manifest = JSON.parse(String.raw`{
    "electronBuilderPlatformKeys": {
        "darwin": "mac",
        "linux": "linux",
        "win32": "win"
    },
    "families": [
        {
            "binaryName": null,
            "id": "pdf-print-dialog",
            "label": "macOS PDF print dialog helper",
            "packagedEntries": [
                {
                    "id": "pdf-print-dialog",
                    "label": "pdf-print-dialog binary",
                    "pathSegments": [
                        "bin",
                        "pdf-print-dialog{exeSuffix}"
                    ],
                    "platforms": [
                        "darwin"
                    ],
                    "type": "file"
                }
            ],
            "sourceRootSegments": [
                ".tmp",
                "pdf-print-dialog"
            ],
            "stagedRootSegments": [
                "pdf-print-dialog"
            ]
        },
        {
            "binaryName": "evb-windows-job-launcher",
            "id": "windows-job-launcher",
            "label": "Windows native process Job Object launcher",
            "packagedEntries": [
                {
                    "id": "evb-windows-job-launcher",
                    "label": "evb-windows-job-launcher binary",
                    "pathSegments": [
                        "bin",
                        "evb-windows-job-launcher{exeSuffix}"
                    ],
                    "type": "file"
                }
            ],
            "sourceRootSegments": [
                ".tmp",
                "windows-job-launcher"
            ],
            "stagedRootSegments": [
                "windows-job-launcher"
            ]
        },
        {
            "binaryName": "evb-engine",
            "id": "evb-engine",
            "label": "Document engine",
            "packagedEntries": [
                {
                    "id": "evb-engine",
                    "label": "evb-engine binary",
                    "pathSegments": [
                        "bin",
                        "evb-engine{exeSuffix}"
                    ],
                    "type": "file"
                }
            ],
            "sourceRootSegments": [
                ".tmp",
                "evb-engine"
            ],
            "stagedRootSegments": [
                "evb-engine"
            ]
        }
    ],
    "globalResources": [
        {
            "filters": [
                "eng.traineddata",
                "rus.traineddata"
            ],
            "id": "tessdata",
            "label": "tessdata directory",
            "sourceSegments": [
                "resources",
                "tesseract",
                "tessdata"
            ],
            "stagedSegments": [
                "tesseract",
                "tessdata"
            ],
            "type": "directory"
        },
        {
            "id": "application-resource-icon",
            "label": "application resource icon",
            "sourceSegments": [
                "resources",
                "icon.png"
            ],
            "stagedSegments": [
                "icon.png"
            ],
            "type": "file"
        },
        {
            "id": "third-party-notices",
            "label": "third-party license notices",
            "sourceSegments": [
                "resources",
                "third-party-notices"
            ],
            "stagedSegments": [
                "third-party-notices"
            ],
            "type": "directory"
        }
    ],
    "platformArches": [
        "darwin-x64",
        "darwin-arm64",
        "linux-x64",
        "linux-arm64",
        "win32-x64",
        "win32-arm64"
    ],
    "schemaVersion": 1,
    "signing": {
        "entitlementsPathSegments": [
            "build",
            "entitlements.mac.plist"
        ],
        "executableRoots": [
            [
                "pdf-print-dialog"
            ],
            [
                "windows-job-launcher"
            ],
            [
                "evb-engine"
            ]
        ],
        "platforms": [
            "darwin"
        ]
    }
}`);
/** @typedef {{id: string, label: string, pathSegments: string[], platforms?: string[], type: string}} TPackagedEntry */
/** @typedef {{binaryName: string | null, id: string, label: string, packagedEntries: TPackagedEntry[], packageFiltersByPlatform?: Record<string, string[]>, sourceRootSegments: string[], stagedRootSegments: string[]}} TFamily */
/** @typedef {{filters?: string[], id: string, label: string, requiredFiles?: string[], sourceSegments: string[], stagedSegments: string[], type: string}} TGlobalResource */
/** @typedef {{entitlementsPathSegments: string[], executableRoots: unknown[][], platforms: string[]}} TSigning */
/** @typedef {{electronBuilderPlatformKeys: Record<string, string>, families: TFamily[], globalResources: TGlobalResource[], platformArches: string[], schemaVersion: number, signing: TSigning}} TManifest */

/** @param {unknown} item @returns {item is Record<string, unknown>} */
function isRecord(item) {
    return item !== null && typeof item === 'object' && !Array.isArray(item);
}

/** @param {unknown} item @returns {item is string} */
function isNonEmptyString(item) {
    return typeof item === 'string' && item.length > 0;
}

/** @param {unknown} item @returns {item is string[]} */
function isStringList(item) {
    return Array.isArray(item) && item.length > 0 && item.every(isNonEmptyString);
}

/** @param {unknown} item @returns {item is string[]} */
function isPathList(item) {
    return isStringList(item) && item.every(part => !['.', '..'].includes(part) && !/[\\/:]/u.test(part));
}

/** @param {unknown} item @returns {item is 'directory' | 'file'} */
function isResourceType(item) {
    return item === 'directory' || item === 'file';
}

/** @param {TManifest} value @returns {TManifest} */
function assertManifest(value) {
    const record = isRecord, string = isNonEmptyString;
    const strings = isStringList;
    const paths = isPathList;
    const resourceType = isResourceType, platforms = new Set(['darwin', 'linux', 'win32']), platformArches = new Set(['darwin-x64', 'darwin-arm64', 'linux-x64', 'linux-arm64', 'win32-x64', 'win32-arm64']);
    /** @param {unknown} item @param {Set<string>} allowed @returns {boolean} */
    const allowedList = (item, allowed) => strings(item) && new Set(item).size === item.length && item.every(part => allowed.has(part)), builderKeys = {darwin: 'mac', linux: 'linux', win32: 'win'};
    if (!record(value) || value.schemaVersion !== 1 || !Array.isArray(value.families) || value.families.length === 0) throw new Error('[release manifest] Invalid root'); if (!allowedList(value.platformArches, platformArches) || value.platformArches.length !== platformArches.size) throw new Error('[release manifest] Invalid platformArches');
    if (!record(value.electronBuilderPlatformKeys) || Object.keys(value.electronBuilderPlatformKeys).length !== platforms.size || Object.entries(builderKeys).some(([platform, key]) => value.electronBuilderPlatformKeys[platform] !== key)) throw new Error('[release manifest] Invalid electronBuilderPlatformKeys');
    const familyIds = new Set(), entryIds = new Set(), familyRoots = new Set(); for (const family of value.families) {
        if (!record(family) || !string(family.id) || !string(family.label) || familyIds.has(family.id) || !paths(family.sourceRootSegments) || !paths(family.stagedRootSegments) || familyRoots.has(family.stagedRootSegments.join('/')) || !Array.isArray(family.packagedEntries) || family.packagedEntries.length === 0) throw new Error('[release manifest] Invalid family'); familyIds.add(family.id); familyRoots.add(family.stagedRootSegments.join('/'));
        if (!(family.binaryName === null || string(family.binaryName))) throw new Error('[release manifest] Invalid family binary');
        if (family.packageFiltersByPlatform !== undefined && (!record(family.packageFiltersByPlatform) || Object.keys(family.packageFiltersByPlatform).length === 0 || Object.entries(family.packageFiltersByPlatform).some(([platform, filters]) => !platforms.has(platform) || !strings(filters)))) throw new Error('[release manifest] Invalid package filters');
        for (const entry of family.packagedEntries) {
            if (!record(entry) || !string(entry.id) || !string(entry.label) || entryIds.has(entry.id) || !paths(entry.pathSegments) || !resourceType(entry.type)) throw new Error('[release manifest] Invalid packaged entry'); entryIds.add(entry.id);
            if (entry.platforms !== undefined && !allowedList(entry.platforms, platforms)) throw new Error('[release manifest] Invalid packaged entry platforms');
        } }
    if (!Array.isArray(value.globalResources) || value.globalResources.length === 0) throw new Error('[release manifest] globalResources must be a non-empty array'); const globalIds = new Set();
    for (const resource of value.globalResources) {
        if (!record(resource) || !string(resource.id) || !string(resource.label) || globalIds.has(resource.id) || !paths(resource.sourceSegments) || !paths(resource.stagedSegments) || !resourceType(resource.type) || (resource.filters !== undefined && !strings(resource.filters)) || (resource.requiredFiles !== undefined && !strings(resource.requiredFiles))) throw new Error('[release manifest] Invalid global resource');
        globalIds.add(resource.id); }
    const expectedRoots = new Set(value.families.map(family => family.stagedRootSegments.join('/'))); if (!record(value.signing) || !allowedList(value.signing.platforms, platforms) || !paths(value.signing.entitlementsPathSegments) || !Array.isArray(value.signing.executableRoots) || new Set(value.signing.executableRoots.map(root => Array.isArray(root) ? root.join('/') : '')).size !== expectedRoots.size || value.signing.executableRoots.length !== expectedRoots.size || !value.signing.executableRoots.every(root => paths(root) && expectedRoots.has(root.join('/')))) throw new Error('[release manifest] Invalid signing inputs');
    return value; }
/** @param {string} tag @returns {string} */
function renderPackagedEntries(tag) { const platform = tag.slice(0, tag.lastIndexOf('-'));
    if (!manifest.platformArches.includes(tag)) throw new Error(`[release manifest] Unsupported platform-arch: ${tag}`);
    const suffix = platform === 'win32' ? '.exe' : '';
    return [
        ...manifest.families.flatMap(family => family.packagedEntries
        .filter(entry => !entry.platforms || entry.platforms.includes(platform))
        .map(entry => ['native', family.stagedRootSegments.join('/'), entry.pathSegments.join('/').replaceAll('{exeSuffix}', suffix), entry.type, entry.label, entry.id].join('\u001f'))),
        ...manifest.globalResources.map(resource => ['global', '', resource.stagedSegments.join('/'), resource.type, resource.label, resource.id].join('\u001f')),
    ].join('\n');
}
module.exports = {manifest: assertManifest(manifest), renderPackagedEntries, validateReleaseTargetManifest: assertManifest};
