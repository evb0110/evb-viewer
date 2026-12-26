#!/usr/bin/env node
// Build report for one release build of evb-viewer-next (docs/gpui-migration.md, M02).
// Prints binary size, duplicate dependencies and runtime library dependencies,
// and fails when reader, codec or OCR code reaches the UI executable (D09).
//
// Usage: node desktop/scripts/build-report.mjs [--target TRIPLE] [--tree-only]
// Without --target it reads desktop/target/release for the host.
// With --tree-only it checks D09 dependency-tree policy without a release binary.
// Runtime libraries need `rustup component add llvm-tools`.
import { execFileSync } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { findRejectedWindowsDlls } from './windows-dll-policy.mjs';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const targetIndex = process.argv.indexOf('--target');
const requestedTarget = targetIndex === -1 ? null : process.argv[targetIndex + 1];
const treeOnly = process.argv.includes('--tree-only');
if (targetIndex !== -1 && (!requestedTarget || requestedTarget.startsWith('-'))) {
    throw new Error('--target needs a target triple');
}

/** @param {string} command @param {string[]} args */
function run(command, args) {
    return execFileSync(command, args, { cwd: desktop, encoding: 'utf8', maxBuffer: 64 << 20 });
}

const rustcVersion = run('rustc', ['-vV']);
const host = /^host: (.+)$/mu.exec(rustcVersion)?.[1] ?? '';
const target = requestedTarget ?? host;
const exe = target.includes('windows') ? 'evb-viewer-next.exe' : 'evb-viewer-next';
const binary = path.join(desktop, 'target', ...(requestedTarget ? [requestedTarget] : []), 'release', exe);
let size = null;
if (!treeOnly) {
    if (!existsSync(binary)) {
        throw new Error(`No release build at ${binary}`);
    }
    size = statSync(binary).size;
}

// Packages linked into the UI executable on this target.
const treeArgs = ['tree', '--locked', '--package', 'evb-desktop', '--target', target, '--edges', 'normal'];
const packages = [...new Set(run('cargo', [...treeArgs, '--prefix', 'none', '--format', '{p}']).split('\n'))]
    .map((line) =>
        line
            .replace(/ \(.*\)$/u, '')
            .replace(/ \(\*\)$/u, '')
            .trim(),
    )
    .filter(Boolean)
    .sort();
const duplicates = [
    ...new Set(
        run('cargo', [...treeArgs, '--duplicates', '--depth', '0', '--prefix', 'none'])
            .split('\n')
            .map((line) => line.trim())
            .filter(Boolean),
    ),
].sort();

// D09: no PDF or DjVu reader, document codec or OCR crate in the UI process.
// evb-pointer shares native input samples using only the Rust standard library;
// evb-mcp-input holds the pure MCP argument, page-selection and schema checks.
const FORBIDDEN_PACKAGE =
    /^(evb-(?!(?:desktop|updater|pointer|mcp-input) )|hayro|lopdf |pdf|djvu|jbig2|jpeg2000|openjpeg|mupdf|tesseract|leptonica|ort |ort-sys |onnx|ocr|scan-)/u;
const forbiddenPackages = packages.filter((name) => FORBIDDEN_PACKAGE.test(name));
const FORBIDDEN_MARKERS = [
    'lopdf',
    'hayro',
    'evb_pdf',
    'pdf_page_ops',
    // DjVu crates by name. The UI names the DjVu protocol and files, so the
    // bare word is not a codec marker.
    'evb_djvu',
    'evb-djvu',
    'djvu_rs',
    'djvu-rs',
    'djvu_iw44',
    'djvu-iw44',
    'djvu_jb2',
    'djvu-jb2',
    'djvu_bzz',
    'djvu-bzz',
    'jbig2',
    'tesseract',
    'leptonica',
    'onnxruntime',
    'evb_ocr',
    'scan_cleanup',
];
const forbiddenMarkers = treeOnly
    ? []
    : (() => {
          const bytes = readFileSync(binary);
          return FORBIDDEN_MARKERS.filter((marker) => bytes.includes(marker));
      })();

/** @returns {string[]} */
function runtimeLibraries() {
    if (treeOnly) {
        return [];
    }
    const sysroot = run('rustc', ['--print', 'sysroot']).trim();
    const objdump = path.join(sysroot, 'lib', 'rustlib', host, 'bin', host.includes('windows') ? 'llvm-objdump.exe' : 'llvm-objdump');
    if (!existsSync(objdump)) {
        throw new Error(`Missing ${objdump}. Run: rustup component add llvm-tools`);
    }
    if (target.includes('apple')) {
        return run(objdump, ['--macho', '--dylibs-used', binary])
            .split('\n')
            .slice(1)
            .map((line) => line.trim().replace(/ \(compatibility.*$/u, ''))
            .filter(Boolean);
    }
    const pattern = target.includes('windows') ? /^\s*DLL Name: (.+)$/u : /^\s*NEEDED\s+(.+)$/u;
    return run(objdump, ['-p', binary])
        .split('\n')
        .map((line) => pattern.exec(line)?.[1]?.trim())
        .filter((name) => name !== undefined);
}
const libraries = [...new Set(runtimeLibraries())].sort();
const checkWindowsDlls = !treeOnly && target.includes('windows');
const rejectedWindowsDlls = checkWindowsDlls ? findRejectedWindowsDlls(libraries) : [];

const leafOptLevel = process.env.EVB_DESKTOP_RELEASE_OPT_LEVEL;
const ciFastProfile =
    process.env.CARGO_PROFILE_RELEASE_LTO === 'off' ||
    (process.env.CARGO_PROFILE_RELEASE_OPT_LEVEL !== undefined && process.env.CARGO_PROFILE_RELEASE_OPT_LEVEL !== '3') ||
    (leafOptLevel !== undefined && leafOptLevel !== '3');
const optSummary = leafOptLevel
    ? `evb-desktop opt-level=${leafOptLevel}, deps opt-level=${process.env.CARGO_PROFILE_RELEASE_OPT_LEVEL ?? 'default'}`
    : `opt-level=${process.env.CARGO_PROFILE_RELEASE_OPT_LEVEL ?? 'default'}`;
const binaryLine =
    size === null
        ? []
        : ciFastProfile
          ? [
                `- Binary (CI fast profile: LTO=${process.env.CARGO_PROFILE_RELEASE_LTO ?? 'default'}, ${optSummary} — size not comparable to shipped release baselines): ${size} bytes (${(size / 1048576).toFixed(2)} MiB)`,
            ]
          : [`- Binary: ${size} bytes (${(size / 1048576).toFixed(2)} MiB)`];

const report = [
    `# evb-viewer-next build report: ${target}${treeOnly ? ' (tree-only)' : ''}`,
    '',
    `- Compiler: ${rustcVersion.split('\n')[0]}`,
    ...binaryLine,
    `- Linked packages: ${packages.length}`,
    `- D09 reader, codec and OCR check: ${forbiddenPackages.length + forbiddenMarkers.length === 0 ? 'pass' : 'FAIL'}`,
    ...forbiddenPackages.map((name) => `  - forbidden package: ${name}`),
    ...forbiddenMarkers.map((marker) => `  - forbidden marker in binary: ${marker}`),
    ...(checkWindowsDlls
        ? [
              `- Windows system DLL allowlist check: ${rejectedWindowsDlls.length === 0 ? 'pass' : 'FAIL'}`,
              ...rejectedWindowsDlls.map((name) => `  - rejected DLL: ${name}`),
          ]
        : []),
    '',
    `## Duplicate dependencies (${duplicates.length})`,
    '',
    ...duplicates.map((line) => `- ${line}`),
    ...(treeOnly ? [] : ['', `## Runtime libraries (${libraries.length})`, '', ...libraries.map((name) => `- ${name}`)]),
    '',
].join('\n');
process.stdout.write(report);
if (process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
}
if (rejectedWindowsDlls.length > 0) {
    process.stderr.write(
        `Error: Rejected Windows DLL import(s) not allowed by nativeSystemDllPattern(): ${rejectedWindowsDlls.join(', ')}\n`,
    );
}
if (forbiddenPackages.length + forbiddenMarkers.length + rejectedWindowsDlls.length > 0) {
    process.exitCode = 1;
}
