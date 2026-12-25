// makensis runs this while it compiles a setup (installer.nsh). It unpacks the
// finished app package and writes the name, size and SHA-256 of every file, so
// setup can check its own copy before an installed version goes.
const { execFileSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } = require('node:fs');
const { createRequire } = require('node:module');
const { tmpdir } = require('node:os');
const path = require('node:path');

function packageMacro(name, folder) {
    const files = readdirSync(folder, { recursive: true, withFileTypes: true })
        .filter((entry) => !entry.isDirectory())
        .map((entry) => path.join(entry.parentPath, entry.name))
        .sort();
    if (!files.length) {
        throw new Error('The app package is empty');
    }
    const lines = files.map((file) => {
        const bytes = readFileSync(file);
        const inside = path.relative(folder, file).split(path.sep).join('\\');
        if (/["\r\n`]/u.test(inside)) {
            throw new Error('Setup cannot check a file with this name: ' + inside);
        }
        const hash = createHash('sha256').update(bytes).digest('hex');
        return `  !insertmacro evbPackageFile "${inside.replaceAll('$', '$$$$')}" ${bytes.length} ${hash}`;
    });
    return ['!macro ' + name, ...lines, '!macroend', ''].join('\n');
}

async function main([name, archive, output]) {
    const builder = createRequire(createRequire(__filename).resolve('electron-builder'));
    const { getPath7za } = builder('app-builder-lib/out/toolsets/7zip.js');
    const folder = mkdtempSync(path.join(tmpdir(), 'evb-package-'));
    try {
        execFileSync(await getPath7za(), ['x', '-y', '-bd', '-o' + folder, archive], { stdio: ['ignore', 'ignore', 'inherit'] });
        writeFileSync(output, packageMacro(name, folder));
    } finally {
        rmSync(folder, { recursive: true, force: true });
    }
}

module.exports = { packageMacro };

if (require.main === module) {
    main(process.argv.slice(2)).catch((error) => {
        console.error(error);
        process.exitCode = 1;
    });
}
