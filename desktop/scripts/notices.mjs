#!/usr/bin/env node
// node desktop/scripts/notices.mjs [--check] FILE
// Requires the frozen pnpm install and cargo fetch --locked. No network or compilation here.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.dirname(desktop);
const native = path.join(root, 'resources/third-party-notices');
const fonts = path.join(root, 'public/fonts/annotation');
const read = (...parts) =>
    readFileSync(path.join(...parts), 'utf8')
        .replaceAll('\r\n', '\n')
        .trim();
const key = (pkg) => `${pkg.name} ${pkg.version}`;
const vendored = new Map([
    ['accesskit_atspi_common 0.19.1', 'AccessKit #788 and heading levels'],
    ['gpui_platform_linux 0.3.0', 'GPUI #848, XI2 and Wayland tablet input, X11 HiDPI min-size hints'],
    ['gpui_platform_macos 0.3.0', 'GPUI #959, applicationShouldTerminate:, native menu helpers, scroll momentum and tablet input'],
    ['gpui_platform_windows 0.3.0', 'GPUI #4598 and tablet input'],
    ['gpui_renderer_d3d11 0.3.0', 'software drawing after a driver failure'],
]);
const sha256 = (data) => createHash('sha256').update(data).digest('hex');

function inventory() {
    const packages = new Map();
    const members = new Set();
    const graph = JSON.parse(
        execFileSync('cargo', ['metadata', '--format-version', '1', '--frozen', '--all-features'], {
            cwd: desktop,
            encoding: 'utf8',
            maxBuffer: 64 << 20,
        }),
    );
    // Independently reconcile Cargo's canonical v4 package headers. Never
    // silently lose a target, an optional dependency or a second version.
    const locked = read(desktop, 'Cargo.lock').split('\n[[package]]\n').slice(1);
    const remaining = new Set(graph.packages.map(key));
    for (const entry of locked) {
        const match = /^name = "([^"]+)"\nversion = "([^"]+)"/u.exec(entry);
        if (!match || !remaining.delete(`${match[1]} ${match[2]}`)) {
            throw new Error(`Unaccounted lock entry: ${entry.split('\n', 2).join(' ')}`);
        }
    }
    if (remaining.size || locked.length !== graph.packages.length) {
        throw new Error('Cargo metadata and lock disagree');
    }
    for (const pkg of graph.packages) {
        if (graph.workspace_members.includes(pkg.id) && pkg.license === 'MIT' && pkg.name.startsWith('evb-')) {
            members.add(pkg.name);
        } else if (
            pkg.source === 'registry+https://github.com/rust-lang/crates.io-index' ||
            (pkg.source === null &&
                vendored.has(key(pkg)) &&
                ['Apache-2.0', 'MIT OR Apache-2.0'].includes(pkg.license) &&
                pkg.manifest_path === path.join(desktop, 'vendor', pkg.name, 'Cargo.toml'))
        ) {
            packages.set(key(pkg), pkg);
        } else {
            throw new Error(`Review non-registry dependency or workspace license: ${key(pkg)}`);
        }
    }
    if (!members.has('evb-desktop') || !members.has('evb-updater')) {
        throw new Error('Missing desktop or updater workspace member');
    }
    return packages;
}

// Only the reviewed expression shapes are accepted. Keep both halves of AND,
// prefer a supplied MIT notice, and use Apache when an MIT file is absent.
function licenses(pkg, files) {
    const expression = pkg.license?.replaceAll(/\s*\/\s*/gu, ' OR ');
    // unarray's LICENSE-MIT has unfilled copyright fields.
    const preferMit = pkg.name !== 'unarray' && files.some((file) => /^licen[cs]e[-_]mit/iu.test(file));
    const allowed = [
        ...(preferMit ? ['MIT', 'Apache-2.0'] : ['Apache-2.0', 'MIT']),
        ...Object.keys(terms).filter((id) => id !== 'MIT' && id !== 'Apache-2.0'),
    ];
    // Accept an AND of single licenses or parenthesized OR groups, plus
    // simple OR expressions. Reject other groupings rather than dropping a term.
    const groups = (expression ?? '').split(' AND ');
    const selected = groups.map((group) => {
        const options = /^\(([^()]+)\)$/u.exec(group)?.[1] ?? group;
        const choice = allowed.find((id) => options.split(' OR ').includes(id));
        if (!choice || /[()]/u.test(options) || (groups.length > 1 && options === group && group.includes(' OR '))) {
            throw new Error(`Review license for ${key(pkg)}: ${expression}`);
        }
        return choice;
    });
    return [...new Set(selected)];
}

const projectLicense = read(root, 'LICENSE');
const mit = projectLicense.slice(projectLicense.indexOf('Permission is hereby granted'));
const apache = read(native, 'licenses/Apache-2.0.txt');

// Missing files and literal "../LICENSE" entries. Copyright lines from the
// upstream repository at the crate's .cargo_vcs_info.json revision.
function missingMit(pkg) {
    let notice;
    if (pkg.repository === 'https://github.com/madsmtm/objc2') {
        notice = 'Copyright (c) Steven Sheldon\nMads Marquart and the objc2 contributors';
    } else if (pkg.name === 'harfrust') {
        notice = 'Copyright (c) HarfBuzz developers\nCopyright (c) 2020 Yevhenii Reizner';
    } else if (pkg.name === 'taffy') {
        notice = 'Copyright (c) 2018 Visly Inc.\nCopyright (c) 2026 Taffy Authors';
    } else if (pkg.name === 'zed-xim-ctext' || pkg.name === 'zed-xim-parser') {
        notice = 'Copyright (c) 2020 Riey';
    } else if (pkg.repository === 'https://github.com/longbridge/rust-i18n') {
        // The repository LICENSE at the same revision, as shipped in rust-i18n itself.
        notice = 'Copyright (c) 2021 Longbridge';
    } else if (pkg.name === 'seahash') {
        notice = 'SeaHash authors (Cargo.toml): ticki and Tom Almeida';
    } else if (['plotters', 'plotters-svg', 'plotters-backend'].includes(pkg.name)) {
        notice = 'Copyright (c) 2019-2021 Hao Hou <haohou302@gmail.com>';
    } else {
        throw new Error(`Missing MIT notice for ${key(pkg)}`);
    }
    return `MIT License\n\n${notice}\n\n${mit}`;
}

// Reject short declarations and unrelated LICENSE files (including a second
// choice in an OR expression) in place of the elected terms.
const terms = {
    MIT: /permission\s+is\s+hereby\s+granted/iu,
    'Apache-2.0': /END OF TERMS AND CONDITIONS/iu,
    'BSD-2-Clause': /redistribution and use in source and binary forms/iu,
    'BSD-3-Clause': /redistribution and use in source and binary forms/iu,
    'BSL-1.0': /Boost Software License - Version 1\.0.*DEALINGS IN THE SOFTWARE\./iu,
    ISC: /permission to use, copy, modify, and\/or distribute/iu,
    'Unicode-3.0': /UNICODE LICENSE V3/iu,
    'MPL-2.0': /Mozilla Public License Version 2\.0[\s\S]+Exhibit B -/u,
    Zlib: /notice may not be removed or altered/iu,
    'CC0-1.0': /CC0 1\.0 Universal/iu,
    'CDLA-Permissive-2.0': /Community Data License Agreement - Permissive - Version 2\.0/iu,
    NCSA: /University of Illinois\/NCSA/u,
    '0BSD': /BSD Zero Clause License.*permission to use, copy, modify, and\/or distribute/iu,
};

const extra = {
    'aws-lc-sys': ['aws-lc/third_party/fiat/LICENSE'],
    'freetype-sys': ['freetype2/docs/FTL.TXT', 'freetype2/src/bdf/README', 'freetype2/src/pcf/README'],
    'regex-syntax': ['src/unicode_tables/LICENSE-UNICODE'],
    ring: ['LICENSE', 'LICENSE-BoringSSL', 'third_party/fiat/LICENSE', 'src/polyfill/once_cell/LICENSE-MIT'],
    'tracing-core': ['src/spin/LICENSE'],
    'wayland-protocols': ['protocols/COPYING'],
    'wayland-protocols-plasma': ['plasma-wayland-protocols/LICENSES/LGPL-2.1-or-later.txt'],
};

function crateNotices(pkg, packages, register) {
    const dir = path.dirname(pkg.manifest_path);
    const files = readdirSync(dir).sort();
    const elected = licenses(pkg, files);
    const refs = [];
    const include = (label, text) => {
        if (!text) {
            throw new Error(`Empty ${label} in ${key(pkg)}`);
        }
        refs.push(`${label} [${register(text)}]`);
    };
    for (const id of elected) {
        let text;
        if (pkg.name === 'aws-lc-rs' || pkg.name === 'aws-lc-sys') {
            // The upstream LICENSE collects all required texts and credits.
            text = read(dir, 'LICENSE');
        } else if (id === 'Apache-2.0') {
            const file = files.find((name) => /^license[-_]apache(?:-2\.0)?(?:\.md|\.txt)?$/iu.test(name));
            text = file ? read(dir, file) : apache;
        } else if (id === 'NCSA') {
            text = read(desktop, 'notices/llvm.txt');
        } else if (pkg.name === 'dwrote' && id === 'MPL-2.0') {
            // dwrote declares MPL but omits its text. Reuse the complete MPL
            // already packaged in the same dependency graph.
            const mpl = [...packages.values()].find((p) => p.name === 'option-ext' && p.license === id);
            if (!mpl) {
                throw new Error('No MPL text for dwrote');
            }
            text = read(path.dirname(mpl.manifest_path), 'LICENSE.txt');
        } else if (pkg.name === 'clipboard-win' && id === 'BSL-1.0') {
            // clipboard-win declares Boost but ships no LICENSE. Its error-code
            // dependency distributes the full, unmodified Boost Software License.
            const boost = [...packages.values()].find((p) => p.name === 'error-code' && p.license === id);
            if (!boost) {
                throw new Error('No Boost license text for clipboard-win');
            }
            text = read(path.dirname(boost.manifest_path), 'LICENSE');
        } else if (pkg.name === 'ring' && id === 'ISC') {
            text = read(dir, 'LICENSE-other-bits');
        } else {
            const specific = { MIT: 'MIT', 'BSD-3-Clause': 'WHATWG|BSD-3-Clause', 'Unicode-3.0': 'UNICODE', 'CC0-1.0': 'CC0' }[id];
            const file =
                (specific && files.find((name) => new RegExp(`^licen[cs]e[-_](${specific})(\\.txt|\\.md)?$`, 'iu').test(name))) ||
                files.find((name) => /^licen[cs]e(\.txt|\.md)?$/iu.test(name));
            text = file && read(dir, file);
            if (id === 'MIT' && (!text || text === '../LICENSE')) {
                text = missingMit(pkg);
            }
        }
        if (!text || text.length < 500 || !terms[id].test(text.replaceAll(/\s+/gu, ' '))) {
            throw new Error(`No full ${id} text for ${key(pkg)}`);
        }
        include(id, text);
    }
    const supplemental = /^(?:copyright|authors|(?:third[_-]?party[_-]?)?notices?|license-third-party)(?:\.\w+)?$/iu;
    for (const file of [...files.filter((name) => supplemental.test(name)), ...(extra[pkg.name] ?? [])]) {
        const contents = read(dir, file);
        include(file, file.endsWith('/README') ? contents.split('License\n*******')[1]?.split('Credits\n*******')[0].trim() : contents);
    }
    const authors = pkg.authors.join(', ') || `${pkg.name} contributors`;
    const upstream = `https://static.crates.io/crates/${pkg.name}/${pkg.name}-${pkg.version}.crate`;
    let source = upstream;
    if (pkg.source === null) {
        const patch = vendored.get(key(pkg));
        const dir = `desktop/vendor/${pkg.name}`;
        source += patch ? ` (modified in ${dir}: ${patch})` : ` (unmodified in ${dir})`;
    }
    return [`${key(pkg)} | ${elected.join(' AND ')} | ${authors}`, `  Source: ${source}`, `  ${refs.join(', ')}`].join('\n');
}

// Pin the licensed source, so the desktop can use any exact subset of the
// Phosphor 2.1.1 assets in @iconify-json/ph 1.2.2 without a new receipt.
export function reviewedPhosphorIcons(directory) {
    const source = readFileSync(new URL(import.meta.resolve('@iconify-json/ph/icons.json')));
    if (sha256(source) !== 'cf75b3541b06b3bb40f9e40880d4fb34a648c02c4bc8181f49b7db40e0f53d3c') {
        throw new Error('Review the updated Phosphor catalog and desktop notices');
    }
    if (sha256(readFileSync(path.join(directory, 'LICENSE'))) !== 'b5b1f1da112d18ea2147decfd48ddc1bf2b5aeb6c265381579340e95b15a2bb2') {
        throw new Error('Phosphor license mismatch');
    }
    const { icons } = JSON.parse(source.toString('utf8'));
    const files = [];
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
        if (entry.name === 'LICENSE') {
            continue;
        }
        const match = /^([a-z0-9-]+)\.svg$/u.exec(entry.name);
        if (!entry.isFile() || !match || !Object.hasOwn(icons, match[1])) {
            throw new Error(`Unknown Phosphor asset: ${entry.name}`);
        }
        const file = path.join(directory, entry.name);
        const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">${icons[match[1]].body}</svg>\n`;
        if (!readFileSync(file).equals(Buffer.from(svg))) {
            throw new Error(`Phosphor SVG mismatch: ${entry.name}`);
        }
        files.push(file);
    }
    return files;
}

// Built from EVB's own sources by desktop/build.rs, so they need no notice.
const generatedAssets = new Set(['concat!(env!("OUT_DIR"), "/mcp_contract.json.gz")']);

// Every file the desktop sources embed must be known here. `append` receives
// the notice files that belong to the reviewed assets.
export function reviewEmbeddedAssets(append = () => {}) {
    const receipts = new Map([
        ['DejaVuSans.ttf', path.join(native, 'DejaVu-source.txt')],
        ['NotoSansHebrew-Regular.ttf', path.join(fonts, 'NotoSansHebrew-NOTICE.txt')],
        ['NotoSansSyriac-Regular.ttf', path.join(fonts, 'NotoSansSyriac-NOTICE.txt')],
    ]);
    const reviewed = new Set();
    for (const [name, file] of receipts) {
        const font = path.join(fonts, name);
        const digest = sha256(readFileSync(font));
        if (!read(file).includes(`SHA-256: ${digest}`)) {
            throw new Error(`Font receipt mismatch: ${name}`);
        }
        reviewed.add(font);
        if (file.endsWith('-NOTICE.txt')) {
            append(file);
            append(file.replace('-NOTICE.txt', '-OFL.txt'));
        }
    }
    // The UI font (desktop/scripts/ui-font.py): every face carries a receipt.
    const uiFonts = path.join(desktop, 'assets/fonts');
    const uiNotice = path.join(uiFonts, 'EVBNotoSans-NOTICE.txt');
    for (const name of readdirSync(uiFonts).sort()) {
        if (name === 'EVBNotoSans-NOTICE.txt' || name === 'EVBNotoSans-OFL.txt') {
            continue;
        }
        const font = path.join(uiFonts, name);
        const data = readFileSync(font);
        if (!/^EVBNotoSans-\w+\.ttf$/u.test(name) || !read(uiNotice).includes(`${name} (${data.length} bytes) SHA-256: ${sha256(data)}`)) {
            throw new Error(`Font receipt mismatch: ${name}`);
        }
        reviewed.add(font);
    }
    append(uiNotice);
    append(path.join(uiFonts, 'EVBNotoSans-OFL.txt'));
    const icons = path.join(desktop, 'assets/phosphor');
    for (const file of reviewedPhosphorIcons(icons)) {
        reviewed.add(file);
    }
    append(path.join(icons, 'LICENSE'));
    // EVB's own icons, described in notices/assets.txt.
    for (const name of ['book-open-first-single', 'loading-circle', 'print-current-page', 'scan-text']) {
        reviewed.add(path.join(desktop, 'assets/evb', `${name}.svg`));
    }
    // The app icon in the About window, described there too.
    reviewed.add(path.join(desktop, 'assets/next/icon.png'));
    for (const source of readdirSync(path.join(desktop, 'src'), { recursive: true })) {
        if (!source.endsWith('.rs')) {
            continue;
        }
        const contents = read(desktop, 'src', source);
        for (const match of contents.matchAll(/include_bytes!\s*\(\s*(concat!\(env!\("OUT_DIR"\), "[^"]*"\)|[^)]*)\)/gu)) {
            if (generatedAssets.has(match[1])) {
                continue;
            }
            const literal = /^"([^"\\]+)"$/u.exec(match[1].trim());
            if (!literal || !reviewed.has(path.resolve(desktop, 'src', path.dirname(source), literal[1]))) {
                throw new Error(`Review embedded asset in ${source}: ${match[1]}`);
            }
        }
    }
}

function assetNotices(packages) {
    const sections = [read(desktop, 'notices/assets.txt'), 'MIT terms for the GPUI adaptations above', mit];
    const append = (file) => sections.push(`=== ${path.relative(root, file).split(path.sep).join('/')} ===\n\n${read(file)}`);
    for (const file of ['LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md']) {
        append(path.join(root, file));
    }
    append(path.join(native, 'THIRD-PARTY-NOTICES.md'));
    append(path.join(native, 'DejaVu-source.txt'));
    for (const name of readdirSync(path.join(native, 'licenses')).sort()) {
        if (name.endsWith('.txt')) {
            append(path.join(native, 'licenses', name));
        }
    }
    reviewEmbeddedAssets(append);
    for (const [name, shader] of [
        ['gpui_platform_apple', 'metal'],
        ['gpui_renderer_d3d11', 'hlsl'],
        ['gpui_renderer_wgpu', 'wgsl'],
    ]) {
        const pkg = packages.get(`${name} 0.3.0`);
        if (!pkg || pkg.license !== 'Apache-2.0') {
            throw new Error(`Review GPUI assets in ${name}`);
        }
        const code = read(path.dirname(pkg.manifest_path), `src/shaders.${shader}`);
        for (const [, notice] of code.matchAll(/^\/\/ (Copyright .+)$/gmu)) {
            if (!sections[0].includes(notice)) {
                throw new Error(`Missing shader attribution: ${notice}`);
            }
        }
    }
    return sections.join('\n\n');
}

function generate() {
    const packages = inventory();
    const texts = new Map();
    function register(text) {
        if (!texts.has(text)) {
            texts.set(text, texts.size + 1);
        }
        return texts.get(text);
    }
    const entries = [...packages.keys()].sort().map((id) => crateNotices(packages.get(id), packages, register));
    const result =
        [
            assetNotices(packages),
            `=== Desktop Cargo packages (${packages.size}) and selected licenses ===`,
            ...entries,
            '=== License texts and attribution notices ===',
            ...[...texts].map(([text, id]) => `[${id}]\n${text}`),
        ].join('\n\n') + '\n';
    if (result.includes('\0') || /\uFFFD|(?:\/Users\/|\/home\/|[A-Za-z]:\\Users\\)|\.cargo[\\/]registry/iu.test(result)) {
        throw new Error('Invalid text or local path in desktop notices');
    }
    return result;
}

if (import.meta.main) {
    const args = process.argv.slice(2);
    const check = args[0] === '--check';
    if (check) {
        args.shift();
    }
    if (args.length !== 1 || args[0].startsWith('-')) {
        throw new Error('Usage: notices.mjs [--check] FILE');
    }
    const output = generate();
    if (check) {
        if (!readFileSync(args[0]).equals(Buffer.from(output))) {
            throw new Error('Missing, stale or altered desktop notices');
        }
    } else {
        writeFileSync(args[0], output);
    }
    console.log(`${check ? 'Verified' : 'Wrote'} ${Buffer.byteLength(output)} bytes, SHA-256 ${sha256(output)}`);
}
