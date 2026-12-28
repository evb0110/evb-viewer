// A scheduling hint only. No release or CI verdict depends on this API.
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

/** @param {string} path @param {AbortSignal} signal */
async function read(path, signal) {
    const response = await fetch('https://api.github.com/repos/' + process.env.GITHUB_REPOSITORY + '/actions/' + path, {
        headers: { Authorization: 'Bearer ' + process.env.GH_TOKEN },
        signal: AbortSignal.any([signal, AbortSignal.timeout(10000)]),
    });
    if (!response.ok) {
        throw new Error('GitHub Actions returned ' + response.status);
    }
    const body = await response.json();
    if (!body || typeof body !== 'object') {
        throw new Error('Invalid Actions response');
    }
    return body;
}

export async function admitMac(get = read, wait = delay) {
    const deadline = AbortSignal.timeout(30 * 60 * 1000);
    try {
        const runs = await get('workflows/release.yml/runs?branch=main&event=workflow_dispatch&status=in_progress', deadline);
        const workflows = 'workflow_runs' in runs ? runs.workflow_runs : null;
        if (!Array.isArray(workflows)) {
            throw new Error('Missing workflow runs');
        }
        const release = workflows.find((run) => run.display_title.startsWith('Release '));
        if (!release) {
            return;
        }
        const path = 'runs/' + release.id + '/attempts/' + release.run_attempt + '/jobs?per_page=100';
        for (;;) {
            const page = await get(path, deadline);
            const jobs = 'jobs' in page ? page.jobs : null;
            if (!Array.isArray(jobs)) {
                throw new Error('Missing release jobs');
            }
            /** @param {string} name */
            const done = (name) =>
                jobs.some(
                    (job) => job.name === name && (job.status === 'completed' || (job.status === 'in_progress' && job.runner_id > 0)),
                );
            if (done('Build Stable Mac app') && done('Build Stable Mac engine')) {
                return;
            }
            // Older workflows have a single Mac package job. Other cuts skip the builders.
            if (jobs.some((job) => job.name === 'Native package (macos-15, arm64)' && job.runner_id > 0)) {
                return;
            }
            if (jobs.every((job) => job.status === 'completed') && (jobs.length > 1 || jobs[0]?.conclusion !== 'success')) {
                return;
            }
            console.log('Waiting for Stable Mac builders in run ' + release.id);
            await wait(15000, undefined, { signal: deadline });
        }
    } catch (error) {
        console.warn('::warning::Proceeding with Mac work. ' + (deadline.aborted ? 'Admission reached 30 minutes.' : String(error)));
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    await admitMac();
}
