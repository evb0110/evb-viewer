import {homedir} from 'node:os';
import {execFileSync} from 'node:child_process';
import {basename, dirname, join, relative, resolve} from 'node:path';
import {
    appendFileSync,
    lstatSync,
    mkdirSync,
    readFileSync,
    readlinkSync,
    realpathSync,
    statSync,
    symlinkSync,
    writeFileSync,
} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import {parseArgs} from 'node:util';

const repo = resolve(dirname(fileURLToPath(import.meta.url)), '..');
function resolveDeployedRepo() {
    // Linked task worktrees are disposable. Their installed fallback must survive them.
    if (!lstatSync(join(repo, '.git'), {throwIfNoEntry: false})?.isFile()) {
        return repo;
    }
    const commonGitDir = execFileSync('git', ['rev-parse', '--path-format=absolute', '--git-common-dir'], {
        cwd: repo,
        encoding: 'utf8',
    }).trim();
    const primaryRepo = dirname(commonGitDir);
    const runner = join(primaryRepo, 'scripts', 'electronRun.ts');
    if (!statSync(runner, {throwIfNoEntry: false})?.isFile()) {
        throw new Error(`Recording runner missing from primary checkout: ${runner}`);
    }
    return primaryRepo;
}

const home = process.env.EVB_SKILL_INSTALL_HOME ?? homedir();
const name = 'evb-viewer-recording';
const canonical = join(home, '.agents', 'skills', name);
const skill = join(canonical, 'SKILL.md');
const reference = join(canonical, 'references', 'repository.txt');
const geminiInstructions = join(home, '.gemini', 'GEMINI.md');
const loaders = ['.codex/skills', '.claude/skills', '.pi/agent/skills', '.config/opencode/skills', '.gemini/skills'];
const destinations = loaders.map((loader) => join(home, loader, name));
const marker = '<!-- Managed by EVB Viewer installRecordingSkill.mjs -->';
const geminiPointer = `${marker}\nFor EVB Viewer UI automation, read ~/.agents/skills/${name}/SKILL.md and use its recorded runner.\n`;
const content = `---
name: ${name}
description: Use to record, review, or recover EVB Viewer UI evidence in a task-owned session.
---

# EVB Viewer recorded automation

${marker}

Use the shared Electron runner from the current EVB Viewer checkout. If it lacks
the runner, use the checkout listed in \`references/repository.txt\`. Run
\`pnpm electron:run --help\` for commands and options. If the runner rejects
\`--help\`, run \`pnpm electron:run\` without arguments to print the usage. Read
\`docs/internal/agents/recorded-automation.md\` before operating the app if present.

Start a hidden session with \`pnpm electron:run -s <unique-task-name> record\`.
Use real input with readiness assertions and mark scenario steps. Stop only
your session and use \`recording review\` before sharing its footage as evidence.
Inspect full-resolution frames for each expected outcome and record the verdict,
timestamps, and coverage gaps in \`assessment.md\` beside \`review.json\`.
Report the visual review as inconclusive if you cannot inspect the images.
Retain the original recording and verify saved files separately when relevant.
`;

/** @param {string} path @returns {void} */
function validateDirectory(path) {
    const entry = lstatSync(path, {throwIfNoEntry: false});
    if (!entry) {
        const parent = dirname(path);
        if (parent !== path) {
            validateDirectory(parent);
        }
    } else if (!entry.isDirectory() && !(entry.isSymbolicLink() && statSync(path, {throwIfNoEntry: false})?.isDirectory())) {
        throw new Error(`Expected a directory at ${path}`);
    }
}

/** @param {string} path @returns {Buffer | undefined} */
function readRegularFile(path) {
    const entry = lstatSync(path, {throwIfNoEntry: false});
    if (entry && !entry.isFile()) {
        throw new Error(`Expected a regular file at ${path}`);
    }
    return entry ? readFileSync(path) : undefined;
}

/** @param {string | Buffer} bytes @returns {string} */
function sha256(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} path @returns {string} */
function resolveRealPath(path) {
    const missing = [];
    let current = resolve(path);
    while (!lstatSync(current, {throwIfNoEntry: false})) {
        const parent = dirname(current);
        if (parent === current) {
            break;
        }
        missing.push(basename(current));
        current = parent;
    }
    const base = lstatSync(current, {throwIfNoEntry: false}) ? realpathSync(current) : current;
    return join(base, ...missing.reverse());
}

/** @param {string} path @param {unknown} present @param {boolean} matches @returns {void} */
function requireInstalled(path, present, matches) {
    if (!matches) {
        throw new Error(`Recording skill check failed (${present ? 'drifted' : 'missing'}): ${path}`);
    }
}

function main() {
    const {
        values: {check},
    } = parseArgs({options: {check: {type: 'boolean'}}});
    const deployedRepo = resolveDeployedRepo();
    const paths = [canonical, ...destinations];
    const hash = sha256(content);
    const expectedReference = Buffer.from(`${deployedRepo}\n`);

    // Validate every destination and its parent before making any filesystem changes.
    for (const target of [skill, reference, geminiInstructions, ...destinations]) {
        validateDirectory(dirname(target));
    }
    const installedSkill = readRegularFile(skill);
    const installedReference = readRegularFile(reference);
    const geminiContent = readRegularFile(geminiInstructions);
    const skillMatches = installedSkill !== undefined && sha256(installedSkill) === hash;
    const referenceMatches = installedReference?.equals(expectedReference) === true;
    const geminiMatches = geminiContent?.toString().replaceAll('\r\n', '\n').includes(geminiPointer) === true;

    if (!check && installedSkill && !installedSkill.includes(marker)) {
        throw new Error(`Refusing to replace an unmanaged skill: ${skill}`);
    }
    if (!check && !installedSkill && installedReference && !referenceMatches) {
        throw new Error(`Refusing to replace an unmanaged repository reference: ${reference}`);
    }

    const installedCanonical = statSync(canonical, {throwIfNoEntry: false}) ? realpathSync(canonical) : undefined;
    const expectedCanonical = installedCanonical ?? resolveRealPath(canonical);
    const missingLinks = destinations.filter((destination) => {
        const entry = lstatSync(destination, {throwIfNoEntry: false});
        if (!entry) {
            return true;
        }
        if (!entry.isSymbolicLink()) {
            throw new Error(`Refusing to replace an unrelated skill path: ${destination}`);
        }
        const resolved = statSync(destination, {throwIfNoEntry: false});
        if (resolved) {
            if (!resolved.isDirectory() || realpathSync(destination) !== installedCanonical) {
                throw new Error(`Refusing to replace an unrelated skill path: ${destination}`);
            }
            return false;
        }
        // Allow dangling installer-managed links when only the canonical directory was removed.
        const linkTarget = resolve(realpathSync(dirname(destination)), readlinkSync(destination));
        if (installedCanonical || resolveRealPath(linkTarget) !== expectedCanonical) {
            throw new Error(`Refusing to replace an unrelated skill path: ${destination}`);
        }
        return false;
    });

    const status = {repo, deployedRepo, paths, sha256: hash};
    if (check) {
        requireInstalled(skill, installedSkill, skillMatches);
        requireInstalled(reference, installedReference, referenceMatches);
        if (missingLinks.length > 0) {
            throw new Error(`Recording skill check failed (missing): ${missingLinks[0]}`);
        }
        requireInstalled(geminiInstructions, geminiContent, geminiMatches);
        console.log(JSON.stringify({ok: true, ...status}, null, 2));
        return;
    }

    if (!skillMatches) {
        mkdirSync(canonical, {recursive: true});
        writeFileSync(skill, content);
    }
    if (!referenceMatches) {
        mkdirSync(dirname(reference), {recursive: true});
        writeFileSync(reference, expectedReference);
    }
    if (missingLinks.length > 0) {
        const target = realpathSync(canonical);
        for (const destination of missingLinks) {
            const parent = dirname(destination);
            mkdirSync(parent, {recursive: true});
            symlinkSync(relative(realpathSync(parent), target), destination, 'dir');
        }
    }
    // Older Gemini releases predate skills but read global GEMINI.md instructions.
    if (!geminiMatches) {
        mkdirSync(dirname(geminiInstructions), {recursive: true});
        appendFileSync(geminiInstructions, `\n${geminiPointer}`);
    }
    console.log(JSON.stringify(status, null, 2));
}

try {
    main();
} catch (error) {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
}
