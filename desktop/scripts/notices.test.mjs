// Integration check against the actual frozen workspace and cached sources.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { reviewedPhosphorIcons } from './notices.mjs';

const script = fileURLToPath(new URL('notices.mjs', import.meta.url));

test('desktop notices accept exact Phosphor subsets and reject changed or unlicensed assets', (t) => {
    const dir = mkdtempSync(path.join(tmpdir(), 'phosphor-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const license = path.join(dir, 'LICENSE');
    const book = path.join(dir, 'book-open.svg');
    const hand = path.join(dir, 'hand.svg');
    const extra = path.join(dir, 'unlicensed-example.svg');
    const assets = new URL('../assets/phosphor/', import.meta.url);
    copyFileSync(new URL('LICENSE', assets), license);
    copyFileSync(new URL('book-open.svg', assets), book);
    assert.deepEqual(reviewedPhosphorIcons(dir), [book]);
    copyFileSync(new URL('hand.svg', assets), hand);
    assert.deepEqual(reviewedPhosphorIcons(dir).sort(), [book, hand]);
    copyFileSync(book, extra);
    assert.throws(() => reviewedPhosphorIcons(dir), /Unknown Phosphor asset: unlicensed-example\.svg/u);
    rmSync(extra);
    copyFileSync(book, hand);
    assert.throws(() => reviewedPhosphorIcons(dir), /Phosphor SVG mismatch: hand\.svg/u);
    rmSync(hand);
    writeFileSync(license, 'MIT');
    assert.throws(() => reviewedPhosphorIcons(dir), /Phosphor license mismatch/u);
});

test('desktop notices are reproducible, complete and checked byte for byte', (t) => {
    const dir = mkdtempSync(path.join(tmpdir(), 'desktop-notices-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const output = path.join(dir, 'Third Party Notices.txt');
    const run = (...args) => execFileSync(process.execPath, [script, ...args, output], { cwd: dir });
    run();
    const text = readFileSync(output, 'utf8');
    run('--check');
    assert.doesNotMatch(text, /<copyright holders>|<year> <owner>|\[year\] \[fullname\]|\.cargo[\\/]registry/iu);
    const references = new Set([...text.matchAll(/^\[(\d+)\]$/gmu)].map((m) => m[1]));
    const entries = [...text.matchAll(/^([\w-]+) ([^ ]+) \| (.+?) \| (.+)\n  Source: (.+)\n  (.+)$/gmu)];
    assert.match(text, /self_cell [^ ]+ \| Apache-2\.0/u);
    assert.match(text, /r-efi [^ ]+ \| Apache-2\.0/u);
    assert.ok(text.includes(`Desktop Cargo packages (${entries.length})`));
    for (const [, name, version, selected, authors, url, refs] of entries) {
        assert.ok(authors.trim());
        // Name the vendored directory and any backports after the upstream crate.
        const [crate, vendored] = url.split(' (');
        assert.equal(crate, `https://static.crates.io/crates/${name}/${name}-${version}.crate`);
        assert.ok(vendored === undefined || vendored.startsWith(`modified in desktop/vendor/${name}: `), name);
        assert.doesNotMatch(selected, /GPL| OR /u);
        for (const id of selected.split(' AND ')) {
            assert.ok(refs.includes(`${id} [`), name);
        }
        for (const ref of refs.matchAll(/\[(\d+)\]/gu)) {
            assert.ok(references.has(ref[1]), name);
        }
    }
    for (const crate of ['clipboard-win', 'error-code']) {
        assert.ok(
            entries.some(([, name, , license]) => name === crate && license === 'BSL-1.0'),
            crate,
        );
    }
    assert.ok(text.includes('Boost Software License - Version 1.0'));
    assert.ok(text.includes('DEALINGS IN THE SOFTWARE.'));
    if (entries.some(([, name]) => name === 'aws-lc-sys')) {
        assert.match(text, /aws-lc-rs [^ ]+ \| ISC AND Apache-2\.0 \|/u);
        assert.match(text, /aws-lc-sys [^ ]+ \| ISC AND Apache-2\.0 AND MIT AND BSD-3-Clause \|/u);
        assert.ok(text.includes('AWS Libcrypto (AWS-LC)'));
        assert.ok(text.includes('Copyright (c) 2014-2024 Google Inc.'));
        assert.ok(text.includes('aws-lc/third_party/fiat/LICENSE'));
    }
    for (const crate of ['dwrote', 'cbindgen', 'option-ext']) {
        assert.ok(
            entries.some(([, name, , license]) => name === crate && license === 'MPL-2.0'),
            crate,
        );
    }
    for (const needle of [
        'desktop/vendor/accesskit_atspi_common: AccessKit #788 and heading levels)',
        'desktop/vendor/gpui_platform_linux: GPUI #848, XI2 and Wayland tablet input, X11 HiDPI min-size hints)',
        'desktop/vendor/gpui_platform_macos: GPUI #959, applicationShouldTerminate:, native menu helpers, scroll momentum and tablet input)',
        'desktop/vendor/gpui_platform_windows: GPUI #4598 and tablet input)',
        'desktop/vendor/gpui_renderer_d3d11: software drawing after a driver failure)',
        'MIT AND BSD-3-Clause',
        'MIT AND Unicode-3.0',
        'Copyright 2022 - 2025 Zed Industries, Inc.',
        'Mozilla Public License Version 2.0',
        'Exhibit B - "Incompatible With Secondary Licenses"',
        'Copyright (c) 2017 Eric Lengyel.',
        'Copyright (c) Microsoft Corporation.',
        'Copyright (c) 2018 Visly Inc.',
        'Copyright (c) HarfBuzz developers',
        'NotoSansHebrew-OFL.txt',
        'Phosphor Icons 2.1.1',
        'desktop/assets/phosphor/LICENSE',
        'Copyright (c) 2023 Phosphor Icons',
        'NotoSansSyriac-OFL.txt',
        'SIL OPEN FONT LICENSE Version 1.1',
        'Bitstream Vera',
        'DejaVu-source.txt',
        'Hayro-and-Rust-PDF-Crates.txt',
        'Visual C++',
        'shaders',
        'metallib',
        'HLSL',
        'WGSL',
        'Apache License',
        'END OF TERMS AND CONDITIONS',
    ]) {
        assert.ok(text.includes(needle), needle);
    }
    writeFileSync(output, text.replace('Copyright (c) 2017 Eric Lengyel.', ''));
    const rejected = spawnSync(process.execPath, [script, '--check', output], { cwd: dir, encoding: 'utf8' });
    assert.equal(rejected.status, 1);
    assert.match(rejected.stderr, /altered desktop notices/u);
    assert.notEqual(readFileSync(output, 'utf8'), text);
});
