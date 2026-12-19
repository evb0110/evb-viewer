#!/usr/bin/env node
// Build report for one release build of evb-viewer-next (docs/gpui-migration.md, M02).
// Prints binary size, duplicate dependencies and runtime library dependencies,
// and fails when reader, codec or OCR code reaches the UI executable (D09).
//
// Usage: node desktop/scripts/build-report.mjs [--target TRIPLE]
// Without --target it reads desktop/target/release for the host.
// Runtime libraries need `rustup component add llvm-tools`.
import { execFileSync } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const targetIndex = process.argv.indexOf('--target');
const requestedTarget = targetIndex === -1 ? null : process.argv[targetIndex + 1];
if (targetIndex !== -1 && !requestedTarget) {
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
if (!existsSync(binary)) {
    throw new Error(`No release build at ${binary}`);
}
const size = statSync(binary).size;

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
const FORBIDDEN_PACKAGE =
    /^(evb-(?!(?:desktop|updater) )|hayro|lopdf |pdf|djvu|jbig2|jpeg2000|openjpeg|mupdf|tesseract|leptonica|ort |ort-sys |onnx|ocr|scan-)/u;
const forbiddenPackages = packages.filter((name) => FORBIDDEN_PACKAGE.test(name));
const bytes = readFileSync(binary);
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
const forbiddenMarkers = FORBIDDEN_MARKERS.filter((marker) => bytes.includes(marker));

/** @returns {string[]} */
function runtimeLibraries() {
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

const report = [
    `# evb-viewer-next build report: ${target}`,
    '',
    `- Compiler: ${rustcVersion.split('\n')[0]}`,
    `- Binary: ${size} bytes (${(size / 1048576).toFixed(2)} MiB)`,
    `- Linked packages: ${packages.length}`,
    `- D09 reader, codec and OCR check: ${forbiddenPackages.length + forbiddenMarkers.length === 0 ? 'pass' : 'FAIL'}`,
    ...forbiddenPackages.map((name) => `  - forbidden package: ${name}`),
    ...forbiddenMarkers.map((marker) => `  - forbidden marker in binary: ${marker}`),
    '',
    `## Duplicate dependencies (${duplicates.length})`,
    '',
    ...duplicates.map((line) => `- ${line}`),
    '',
    `## Runtime libraries (${libraries.length})`,
    '',
    ...libraries.map((name) => `- ${name}`),
    '',
].join('\n');
process.stdout.write(report);
if (process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
}
if (forbiddenPackages.length + forbiddenMarkers.length > 0) {
    process.exitCode = 1;
}
