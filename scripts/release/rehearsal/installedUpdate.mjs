// No credentials are needed here. The workflow downloads and verifies both aggregates first.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const env = process.env;
assert.equal(env.RUNNER_ENVIRONMENT, 'github-hosted');
assert.equal(env.GITHUB_REPOSITORY, 'evb0110/evb-viewer');
assert.equal(env.GITHUB_EVENT_NAME, 'workflow_dispatch');
assert.ok(process.platform === 'darwin' || process.platform === 'linux' || process.platform === 'win32');
assert.equal(env.RUNNER_OS, { darwin: 'macOS', linux: 'Linux', win32: 'Windows' }[process.platform]);
assert.ok(env.RUNNER_TEMP && env.GITHUB_ACTIONS === 'true');
for (const key of [
    'GH_TOKEN',
    'GITHUB_TOKEN',
    'EVB_REHEARSAL_ORIGIN',
    'EVB_REHEARSAL_CA_DER',
    'EVB_APP_STATE_DIR',
    'EVB_AUTOMATION_USER_DATA_DIR',
]) {
    assert.ok(!env[key], 'Unexpected ' + key + ' in installed check');
}
/** @param {string} name */
const script = (name) => fileURLToPath(new URL('./update/' + name, import.meta.url));
const args = ['--import', 'tsx', script('run.ts'), ...process.argv.slice(2)];
if (process.platform === 'linux') {
    args.unshift(script('linux.sh'), process.execPath);
}
execFileSync(process.platform === 'linux' ? '/bin/bash' : process.execPath, args, {
    stdio: 'inherit',
    env: { ...env, EVB_INSTALLED_UPDATE_CHECK: 'true', EVB_USAGE_PING_DISABLED: '1', TSX_TSCONFIG_PATH: 'tsconfig.scripts.json' },
    // Windows on ARM needs about 32 minutes for both routes.
    timeout: 60 * 60_000,
});
