import type * as AssistantInstancesModule from '@electron/features/agent/assistantInstances';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {chmod, mkdtemp, mkdir, readFile, readdir, readlink, rm, writeFile} from 'node:fs/promises';
import {homedir, tmpdir} from 'node:os';
import {join} from 'node:path';
import type {IAssistantInstanceConfig} from '@contracts/assistant';

const state = vi.hoisted(() => ({
    root: '',
    shellEnv: undefined as NodeJS.ProcessEnv | undefined,
    encryptionAvailable: true,
    decryptionAvailable: true,
}));
vi.mock('@electron/features/agent/assistantShellEnvironment', async (importOriginal) => ({
    ...(await importOriginal()),
    getAssistantShellEnvironment: async () => state.shellEnv ?? process.env,
}));
vi.mock('@electron/te', async () => {
    const {default: en} = await import('@i18n-app/messages/en');
    return {
        te: (key: string, params: Record<string, unknown> = {}) => {
            const text: unknown = key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], en);
            return String(text).replace(/\{(\w+)\}/gu, (_match, name: string) => String(params[name]));
        },
    };
});
vi.mock('electron', () => ({
    default: {
        app: {getPath: () => state.root},
        safeStorage: {
            isEncryptionAvailable: () => state.encryptionAvailable,
            getSelectedStorageBackend: () => 'keychain',
            encryptString: (value: string) => Buffer.from(`encrypted:${Buffer.from(value).toString('base64')}`),
            decryptString: (value: Buffer) => {
                if (!state.decryptionAvailable) {
                    throw new Error('fixture storage locked');
                }
                return Buffer.from(value.toString().slice('encrypted:'.length), 'base64').toString();
            },
        },
    },
}));

const resolvers = {
    codex: async () => '/resolved/codex',
    claude: async () => '/resolved/claude',
    pi: async () => '/resolved/pi',
};
let instances: typeof AssistantInstancesModule;

beforeEach(async () => {
    vi.resetModules();
    state.root = await mkdtemp(join(tmpdir(), 'assistant-instances-'));
    state.encryptionAvailable = true;
    state.decryptionAvailable = true;
    state.shellEnv = undefined;
    instances = await import('@electron/features/agent/assistantInstances');
});
afterEach(async () => {
    vi.unstubAllEnvs();
    await rm(state.root, {
        recursive: true,
        force: true,
    });
});

async function save(config: Partial<IAssistantInstanceConfig> = {}) {
    const id = config.id ?? 'codex';
    const result = await instances.saveAssistantInstanceConfigs([
        {
            id,
            driver: 'codex',
            displayName: 'Codex',
            enabled: true,
            ...config,
        },
    ]);
    expect(result.ok, result.error).toBe(true);
    return result.instances.find((item) => item.id === id)!;
}

describe('assistant instance configuration', () => {
    it('launches both drivers with the shell environment underneath setup overrides', async () => {
        state.shellEnv = {PATH: join(state.root, 'login-bin'), EVB_SHELL_FIXTURE: 'synthetic'};
        for (const driver of ['codex', 'claude'] as const) {
            await save({id: driver, driver, environment: [{name: 'EVB_OVERRIDE', value: 'setup', secret: false}]});
            const context = await instances.resolveAssistantLaunchContext(driver, resolvers);
            expect(context.env.PATH === state.shellEnv.PATH).toBe(true);
            expect(context.env.EVB_SHELL_FIXTURE === 'synthetic').toBe(true);
            expect(context.env.EVB_OVERRIDE === 'setup').toBe(true);
        }
    });

    it('preserves Windows PATH lookup after copying the inherited environment', async () => {
        const {readAssistantShellEnvironment} = await import('@electron/features/agent/assistantShellEnvironment');
        const result = await readAssistantShellEnvironment({Path: 'synthetic-windows-path'}, 'win32');
        expect(result.PATH === 'synthetic-windows-path').toBe(true);
        expect(Object.keys(result).filter((name) => name.toUpperCase() === 'PATH')).toHaveLength(1);
    });

    it.skipIf(process.platform === 'win32')('kills a hanging login shell and its child before falling back', async () => {
        const {readAssistantShellEnvironment} = await import('@electron/features/agent/assistantShellEnvironment');
        const shell = join(state.root, 'hanging-shell');
        const pids = join(state.root, 'shell-pids');
        await writeFile(shell, `#!/bin/sh\ntrap 'wait; exit' TERM\n/bin/sleep 60 &\nprintf '%s %s' "$$" "$!" > '${pids}'\nwait\n`);
        await chmod(shell, 0o700);
        const inherited = {SHELL: shell, PATH: state.root};
        const started = Date.now();
        const result = await readAssistantShellEnvironment(inherited, process.platform, 1_000);
        expect(result.PATH === inherited.PATH).toBe(true);
        expect(Date.now() - started).toBeLessThan(3_000);
        for (const pid of (await readFile(pids, 'utf8')).split(' ').map(Number)) {
            expect(() => process.kill(pid, 0)).toThrow();
        }
    });

    it.skipIf(process.platform === 'win32')('accepts a successful capture and stops a child holding stdout open', async () => {
        const {readAssistantShellEnvironment} = await import('@electron/features/agent/assistantShellEnvironment');
        const shell = join(state.root, 'background-shell');
        const pidFile = join(state.root, 'background-pid');
        await writeFile(
            shell,
            `#!/bin/sh\n/bin/sleep 60 &\nprintf '%s' "$!" > '${pidFile}'\nexport PATH='${state.root}'\nexec /bin/sh -c "$2"\n`,
        );
        await chmod(shell, 0o700);
        const result = await readAssistantShellEnvironment({SHELL: shell, PATH: '/usr/bin:/bin'}, process.platform, 1_000);
        const pid = Number(await readFile(pidFile, 'utf8'));
        expect(() => process.kill(pid, 0)).toThrow();
        expect(result.PATH === state.root).toBe(true);
    });

    it.skipIf(process.platform === 'win32')('reads an exported login-shell PATH without retaining startup output', async () => {
        const {readAssistantShellEnvironment} = await import('@electron/features/agent/assistantShellEnvironment');
        const shell = join(state.root, 'fixture-shell');
        await writeFile(
            shell,
            `#!/bin/sh\nprintf 'startup banner\\n'\nif read ignored; then exit 1; fi\nunset EVB_UNSET_FIXTURE\nexport PATH='${state.root}'\nexec /bin/sh -c "$2"\n`,
        );
        await chmod(shell, 0o700);
        const result = await readAssistantShellEnvironment({SHELL: shell, PATH: '/usr/bin:/bin', EVB_UNSET_FIXTURE: 'synthetic'});
        expect(result.PATH === state.root).toBe(true);
        expect(result.EVB_UNSET_FIXTURE === undefined).toBe(true);
    });

    it('tokenizes quoted, escaped, concatenated and empty arguments without evaluation', () => {
        expect(instances.tokenizeLaunchArgs(String.raw` -c 'model_provider="proxy"' "two words" a"b c" '' "$HOME" `)).toEqual([
            '-c',
            'model_provider="proxy"',
            'two words',
            'ab c',
            '',
            '$HOME',
        ]);
        expect(instances.tokenizeLaunchArgs(String.raw`"a\"b\\c"`)).toEqual(['a"b\\c']);
        if (process.platform !== 'win32') {
            expect(instances.tokenizeLaunchArgs(String.raw`one\ two three\\four`)).toEqual(['one two', 'three\\four']);
        }
    });
    it.each(['"unfinished', "'unfinished"])('rejects an unmatched quote: %s', (value) => {
        expect(() => instances.tokenizeLaunchArgs(value)).toThrow('unmatched quote');
    });
    it('passes Claude launch flags as SDK extra arguments', () => {
        expect(instances.parseClaudeExtraArgs(['--fallback-model', 'opus', '--debug', '--betas=one,two'], 'Claude · B')).toEqual({
            'fallback-model': 'opus',
            debug: null,
            betas: 'one,two',
        });
    });
    it.each([['--dangerously-skip-permissions'], ['--mcp-config', 'servers.json'], ['--allowedTools=Bash'], ['positional']])(
        'refuses a Claude launch argument that would change EVB restrictions: %s',
        (...tokens) => {
            expect(() => instances.parseClaudeExtraArgs(tokens, 'Claude · B')).toThrow('is not supported in EVB');
        },
    );
    it('resolves a Codex home and configured executable with launch arguments', async () => {
        const home = join(state.root, 'base');
        await save({
            homePath: home,
            binaryPath: '/configured/codex',
            launchArgs: '-c model_provider="proxy"',
        });
        const context = await instances.resolveAssistantLaunchContext('codex', resolvers);
        expect(context).toMatchObject({
            binaryPath: '/configured/codex',
            homePath: home,
            launchArgs: ['-c', 'model_provider=proxy'],
            env: {CODEX_HOME: home},
        });
    });
    it('refuses Codex launch arguments that enable features outside EVB isolation', async () => {
        await save({launchArgs: '--enable shell_tool'});
        await expect(instances.resolveAssistantLaunchContext('codex', resolvers)).rejects.toThrow('is not supported in EVB');
    });
    it('creates a shadow home linking shared configuration but keeping credentials and scratch private', async () => {
        const home = join(state.root, 'base');
        const shadow = join(state.root, 'shadow');
        await mkdir(home);
        for (const name of ['config.toml', 'sessions', 'auth.json', 'auth.lock', 'models_cache.json', 'log', 'memories', 'tmp']) {
            await writeFile(join(home, name), name);
        }
        await save({
            homePath: home,
            shadowHomePath: shadow,
        });
        expect(await instances.resolveAssistantLaunchContext('codex', resolvers)).toMatchObject({
            homePath: shadow,
            env: {CODEX_HOME: shadow},
        });
        expect((await readdir(shadow)).sort()).toEqual(['config.toml', 'sessions']);
        expect(await readlink(join(shadow, 'config.toml'))).toBe(join(home, 'config.toml'));
        expect(await readFile(join(shadow, 'sessions'), 'utf8')).toBe('sessions');
        await writeFile(join(shadow, 'auth.json'), 'shadow login');
        await instances.resolveAssistantLaunchContext('codex', resolvers);
        expect(await readFile(join(shadow, 'auth.json'), 'utf8')).toBe('shadow login');
    });
    it('resolves Claude home and removes host Claude session markers', async () => {
        for (const name of [
            'CLAUDECODE',
            'CLAUDE_CODE_ENTRYPOINT',
            'CLAUDE_CODE_SESSION_ID',
            'CLAUDE_CODE_SSE_PORT',
            'ELECTRON_RUN_AS_NODE',
        ]) {
            vi.stubEnv(name, 'host-session');
        }
        const home = join(state.root, 'claude');
        await save({
            id: 'claude',
            driver: 'claude',
            displayName: 'Claude',
            homePath: home,
            binaryPath: '/configured/claude',
            environment: [
                {
                    name: 'ANTHROPIC_BASE_URL',
                    value: 'https://proxy.example.test',
                    secret: false,
                },
            ],
        });
        const context = await instances.resolveAssistantLaunchContext('claude', resolvers);
        expect(context).toMatchObject({
            binaryPath: '/configured/claude',
            homePath: home,
            env: {
                CLAUDE_CONFIG_DIR: home,
                ANTHROPIC_BASE_URL: 'https://proxy.example.test',
            },
        });
        expect(context.env.CLAUDECODE).toBeUndefined();
        expect(context.env.CLAUDE_CODE_ENTRYPOINT).toBeUndefined();
        expect(context.env.CLAUDE_CODE_SESSION_ID).toBeUndefined();
        expect(context.env.CLAUDE_CODE_SSE_PORT).toBeUndefined();
        expect(context.env.ELECTRON_RUN_AS_NODE).toBeUndefined();
    });
    it('keeps the native default Claude login identity without stamping a config override', async () => {
        vi.stubEnv('CLAUDE_CONFIG_DIR', undefined);
        await save({id: 'claude', driver: 'claude', homePath: join(homedir(), '.claude')});
        const context = await instances.resolveAssistantLaunchContext('claude', resolvers);
        expect(context.homePath).toBe(join(homedir(), '.claude'));
        expect(context.env.CLAUDE_CONFIG_DIR).toBeUndefined();
    });
    it('uses fallback binary resolvers when an instance has no configured executable', async () => {
        expect((await instances.resolveAssistantLaunchContext('codex', resolvers)).binaryPath).toBe('/resolved/codex');
        expect((await instances.resolveAssistantLaunchContext('claude', resolvers)).binaryPath).toBe('/resolved/claude');
    });
    it('redacts secrets and preserves their ciphertext when saving empty redacted values', async () => {
        const redacted = await save({
            launchArgs: '--token fixture-bearer',
            launchArgsSecret: true,
            environment: [
                {
                    name: 'API_KEY',
                    value: 'fixture-secret',
                    secret: true,
                },
                {
                    name: 'REGION',
                    value: 'eu',
                    secret: false,
                },
            ],
        });
        const path = join(state.root, 'assistant', 'providers.json');
        const before = await readFile(path, 'utf8');
        expect(before).not.toContain('fixture-secret');
        expect(before).not.toContain('fixture-bearer');
        expect(JSON.stringify(await instances.getAssistantInstanceConfigs())).not.toContain('fixture-');
        expect(redacted).toMatchObject({
            launchArgs: '',
            launchArgsConfigured: true,
            environment: [
                {
                    name: 'API_KEY',
                    value: '',
                    configured: true,
                },
                {
                    name: 'REGION',
                    value: 'eu',
                },
            ],
        });
        expect((await instances.saveAssistantInstanceConfigs([redacted])).ok).toBe(true);
        expect(await readFile(path, 'utf8')).toBe(before);
        vi.resetModules();
        instances = await import('@electron/features/agent/assistantInstances');
        const context = await instances.resolveAssistantLaunchContext('codex', resolvers);
        expect(context.env.API_KEY).toBe('fixture-secret');
        expect(context.launchArgs).toEqual(['--token', 'fixture-bearer']);
    });
    it('refuses to persist a secret when secure storage is unavailable', async () => {
        state.encryptionAvailable = false;
        const result = await instances.saveAssistantInstanceConfigs([
            {
                id: 'codex',
                driver: 'codex',
                displayName: 'Codex',
                enabled: true,
                environment: [
                    {
                        name: 'API_KEY',
                        value: 'fixture-secret',
                        secret: true,
                    },
                ],
            },
        ]);
        expect(result.ok).toBe(false);
        expect(result.error).toContain('Secure credential storage is unavailable');
        await expect(readFile(join(state.root, 'assistant', 'providers.json'), 'utf8')).rejects.toMatchObject({code: 'ENOENT'});
    });
});

describe('T3-style provider registry lifecycle', () => {
    it('synthesizes only the built-in default slots when unconfigured and never scans PATH for wrappers', async () => {
        const bin = join(state.root, 'bin');
        await mkdir(bin);
        const wrapper = join(bin, 'codex-proxy');
        await writeFile(wrapper, '#!/bin/sh\nprintf "codex-cli 0.169.0\\n"\n');
        await chmod(wrapper, 0o700);
        state.shellEnv = {PATH: bin, HOME: state.root};

        const configs = await instances.getAssistantInstanceConfigs();
        expect(configs).toEqual([
            {
                id: 'codex',
                driver: 'codex',
                displayName: 'Codex',
                enabled: true,
                customized: false,
            },
            {
                id: 'claude',
                driver: 'claude',
                displayName: 'Claude',
                enabled: true,
                customized: false,
            },
        ]);
    });

    it('persists disabled defaults, resets modified defaults cleanly, and permanently deletes custom instances', async () => {
        const saved = await instances.saveAssistantInstanceConfigs([
            {
                id: 'codex',
                driver: 'codex',
                displayName: 'A',
                enabled: false,
            },
            {
                id: 'codex_b',
                driver: 'codex',
                displayName: 'B',
                accentColor: '#2563eb',
                enabled: true,
                binaryPath: '/bin/codex-proxy',
                customModels: [{slug: 'gpt-custom', name: 'GPT Custom'}],
                hiddenModels: ['gpt-5.5'],
            },
        ]);
        expect(saved.ok).toBe(true);
        expect(saved.instances.map((item) => [item.id, item.enabled, item.customized])).toEqual([
            ['codex', false, true],
            ['codex_b', true, true],
            ['claude', true, false],
        ]);
        expect(saved.instances[1]).toMatchObject({
            accentColor: '#2563eb',
            customModels: [{slug: 'gpt-custom', name: 'GPT Custom'}],
            hiddenModels: ['gpt-5.5'],
        });

        // Reset codex (omit from explicit list) and delete codex_b (omit from explicit list).
        const reset = await instances.saveAssistantInstanceConfigs([]);
        expect(reset.ok).toBe(true);
        expect(reset.instances.map((item) => [item.id, item.displayName, item.enabled, item.customized])).toEqual([
            ['codex', 'Codex', true, false],
            ['claude', 'Claude', true, false],
        ]);
    });

    it('keeps runtime fingerprints stable across presentation and model-list edits', async () => {
        await save({
            id: 'codex',
            driver: 'codex',
            displayName: 'Work',
            enabled: true,
            binaryPath: '/bin/codex',
        });
        const before = (await instances.getAssistantInstanceFingerprints()).get('codex');

        await save({
            id: 'codex',
            driver: 'codex',
            displayName: 'Renamed',
            accentColor: '#059669',
            enabled: true,
            binaryPath: '/bin/codex',
            customModels: [{slug: 'custom-1'}],
            hiddenModels: ['old-1'],
        });
        const afterPresentation = (await instances.getAssistantInstanceFingerprints()).get('codex');
        expect(afterPresentation).toBe(before);

        await save({
            id: 'codex',
            driver: 'codex',
            displayName: 'Renamed',
            enabled: true,
            binaryPath: '/bin/codex-2',
        });
        const afterRuntime = (await instances.getAssistantInstanceFingerprints()).get('codex');
        expect(afterRuntime).not.toBe(before);
    });

    it('keeps two explicit homes and their IDs for the same executable', async () => {
        const configs: IAssistantInstanceConfig[] = ['one', 'two'].map((name) => ({
            id: `account-${name}`,
            driver: 'codex',
            displayName: name,
            enabled: true,
            binaryPath: '/installed/codex',
            homePath: join(state.root, name),
        }));
        expect((await instances.saveAssistantInstanceConfigs(configs)).ok).toBe(true);
        expect((await instances.getAssistantInstanceConfigs()).map((config) => config.id)).toEqual([
            'codex',
            'account-one',
            'account-two',
            'claude',
        ]);
        for (const config of configs) {
            expect(await instances.resolveAssistantLaunchContext(config.id, resolvers)).toMatchObject({
                binaryPath: '/installed/codex',
                homePath: config.homePath,
                env: {CODEX_HOME: config.homePath},
            });
        }
    });

    it('keeps other setups available when one instance’s encrypted launch arguments cannot be read', async () => {
        expect(
            (
                await instances.saveAssistantInstanceConfigs([
                    {
                        id: 'locked',
                        driver: 'codex',
                        displayName: 'Locked',
                        enabled: true,
                        launchArgs: '-c fixture=true',
                        launchArgsSecret: true,
                    },
                    {id: 'working', driver: 'claude', displayName: 'Working', enabled: true, binaryPath: '/configured/claude'},
                ])
            ).ok,
        ).toBe(true);
        state.decryptionAvailable = false;
        expect((await instances.getAssistantInstanceConfigs()).map((config) => config.id)).toEqual([
            'codex',
            'locked',
            'claude',
            'working',
        ]);
        expect((await instances.resolveAssistantLaunchContext('working', resolvers)).binaryPath).toBe('/configured/claude');
        await expect(instances.resolveAssistantLaunchContext('locked', resolvers)).rejects.toThrow();
    });

    it('reports an absent installed executable without creating an installer fallback', async () => {
        await save();
        expect(
            (await instances.resolveAssistantLaunchContext('codex', {codex: async () => null, claude: async () => null})).binaryPath,
        ).toBeNull();
    });

    it('excludes the retired EVB-managed codex directory from default executable lookup', async () => {
        const {resolveInstalledAssistantExecutable} = await import('@electron/features/agent/assistantLocalSetups');
        const managed = join(state.root, 'codex', 'bin');
        await mkdir(managed, {recursive: true});
        const retired = join(managed, 'codex');
        await writeFile(retired, '#!/bin/sh\nprintf "codex-cli 0.157.1\\n"\n');
        await chmod(retired, 0o700);
        expect(
            await resolveInstalledAssistantExecutable('codex', {
                PATH: managed,
                HOME: state.root,
                USERPROFILE: state.root,
            }),
        ).toBeNull();
        expect(await readFile(retired, 'utf8')).toContain('0.157.1');
    });

    it('normalizes legacy reserved-ID collisions without duplication and rejects mismatched reserved IDs on save', async () => {
        const storeDir = join(state.root, 'assistant');
        await mkdir(storeDir, {recursive: true});
        await writeFile(
            join(storeDir, 'providers.json'),
            JSON.stringify({
                version: 1,
                instances: [
                    {
                        id: 'codex',
                        driver: 'claude',
                        displayName: 'Legacy Claude',
                        enabled: true,
                    },
                ],
            }),
        );
        const derived = await instances.getAssistantInstanceConfigs();
        expect(derived.map((item) => [item.id, item.driver])).toEqual([
            ['codex', 'codex'],
            ['claude', 'claude'],
            ['claude_legacy_claude', 'claude'],
        ]);
        const rejected = await instances.saveAssistantInstanceConfigs([
            {
                id: 'codex',
                driver: 'claude',
                displayName: 'Bad',
                enabled: true,
            },
        ]);
        expect(rejected.ok).toBe(false);
    });

    it('preserves credentials across legacy ID normalization, handles non-ASCII names, and deduplicates legacy env rows', async () => {
        const storeDir = join(state.root, 'assistant');
        await mkdir(storeDir, {recursive: true});
        const encryptedLaunch = Buffer.from(`encrypted:${Buffer.from('--token legacy-secret').toString('base64')}`).toString('base64');
        await writeFile(
            join(storeDir, 'providers.json'),
            JSON.stringify({
                version: 1,
                instances: [
                    {
                        id: 'codex',
                        driver: 'claude',
                        displayName: '代理',
                        enabled: true,
                        launchArgsSecret: true,
                        launchArgsEncrypted: encryptedLaunch,
                        environment: [
                            {name: 'DUP_KEY', secret: false, value: 'old'},
                            {name: 'DUP_KEY', secret: false, value: 'latest'},
                        ],
                    },
                ],
            }),
        );
        const derived = await instances.getAssistantInstanceConfigs();
        const legacy = derived.find((item) => item.driver === 'claude' && item.id !== 'claude')!;
        expect(legacy.id).toBe('claude_legacy');
        expect(legacy.environment).toEqual([{name: 'DUP_KEY', secret: false, value: 'latest'}]);
        // Saving the normalized instance preserves its encrypted launch args without dropping ciphertext.
        const saved = await instances.saveAssistantInstanceConfigs([legacy]);
        expect(saved.ok, saved.error).toBe(true);
        const context = await instances.resolveAssistantLaunchContext(legacy.id, resolvers);
        expect(context.launchArgs).toEqual(['--token', 'legacy-secret']);
    });

    it('rejects duplicate environment names and preserves configured secret launch args unless explicitly cleared', async () => {
        const dup = await instances.saveAssistantInstanceConfigs([
            {
                id: 'codex',
                driver: 'codex',
                displayName: 'Codex',
                enabled: true,
                environment: [
                    {name: 'TOKEN', value: '1', secret: false},
                    {name: 'TOKEN', value: '2', secret: false},
                ],
            },
        ]);
        expect(dup.ok).toBe(false);

        const configured = await save({
            launchArgs: '--secret-token fixture-xyz',
            launchArgsSecret: true,
        });
        expect(configured.launchArgsConfigured).toBe(true);
        // Accidental unlock carrying configured=true with empty launchArgs preserves the secret.
        const preserved = await save({
            launchArgs: '',
            launchArgsSecret: false,
            launchArgsConfigured: true,
        });
        expect(preserved.launchArgsSecret).toBe(true);
        expect(preserved.launchArgsConfigured).toBe(true);
        expect((await instances.resolveAssistantLaunchContext('codex', resolvers)).launchArgs).toEqual(['--secret-token', 'fixture-xyz']);
        // Explicit clear drops the secret.
        const cleared = await save({
            launchArgs: '',
            launchArgsSecret: false,
            launchArgsConfigured: false,
        });
        expect(cleared.launchArgsConfigured).toBeUndefined();
        expect((await instances.resolveAssistantLaunchContext('codex', resolvers)).launchArgs).toEqual([]);
    });

    it('keeps Pi opt-in by default, resolves PI_CODING_AGENT_DIR, and refuses Pi flags that bypass EVB isolation', async () => {
        const defaults = await instances.getAssistantInstanceConfigs();
        expect(defaults.map((item) => item.id)).toEqual(['codex', 'claude']);

        const piHome = join(state.root, 'pi-agent');
        const saved = await save({
            id: 'pi_custom',
            driver: 'pi',
            displayName: 'Pi Local',
            homePath: piHome,
            launchArgs: '--verbose',
        });
        expect(saved.driver).toBe('pi');
        const context = await instances.resolveAssistantLaunchContext('pi_custom', resolvers);
        expect(context).toMatchObject({
            binaryPath: '/resolved/pi',
            homePath: piHome,
            launchArgs: ['--verbose'],
            env: {PI_CODING_AGENT_DIR: piHome},
        });

        for (const forbidden of [
            '--tools read,bash',
            '--extension ./evil.mjs',
            '-e ./evil.mjs',
            '--mode json',
            '--system-prompt override',
            '--mcp ./servers.json',
            '--session ./s.jsonl',
            '--skill ./my-skill',
            '--no-tools',
        ]) {
            await save({
                id: 'pi_custom',
                driver: 'pi',
                displayName: 'Pi Local',
                launchArgs: forbidden,
            });
            await expect(instances.resolveAssistantLaunchContext('pi_custom', resolvers)).rejects.toThrow('is not supported in EVB');
        }
    });
});
