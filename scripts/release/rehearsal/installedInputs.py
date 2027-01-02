"""Download just this system's installers from the paired run and public Stable."""
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import zipfile

env = os.environ
repo = 'evb0110/evb-viewer'
run, attempt = env['GITHUB_RUN_ID'], env['GITHUB_RUN_ATTEMPT']
assert env['GITHUB_REPOSITORY'] == repo
assert env['RUNNER_ENVIRONMENT'] == 'github-hosted'
assert env['GITHUB_REF'] == 'refs/heads/main' and env['GITHUB_REF_PROTECTED'] == 'true'
assert env['GITHUB_SHA'] == env['EVB_RELEASE_TARGET_SHA']
assert re.fullmatch(r'[1-9][0-9]*', run) and re.fullmatch(r'[1-9][0-9]*', attempt)
system = env['SYSTEM']
suffix = env['SUFFIX']
root = pathlib.Path('installed-packages')
root.mkdir()

def api(path):
    return json.loads(subprocess.check_output(['gh', 'api', 'repos/' + repo + '/' + path], timeout=45))

def verify(path, size, digest):
    with path.open('rb') as file:
        sha = hashlib.sha256()
        for block in iter(lambda: file.read(1048576), b''):
            sha.update(block)
        actual = 'sha256:' + sha.hexdigest()
    if not size or size != path.stat().st_size or digest != actual:
        raise ValueError('Bad size or digest for ' + path.name)

def names(version):
    prefix = 'EVB-Viewer-' + version + '-'
    return [prefix + suffix] + ([prefix + 'arm64.zip'] if suffix == 'arm64.dmg' else [])

feeds = {'mac-arm64': ['latest-mac.yml'], 'win-x64': ['latest-win-x64.yml'], 'win-arm64': ['latest-win-arm64.yml']}
listing = api('actions/runs/' + run + '/artifacts?per_page=100')
if listing['total_count'] != len(listing['artifacts']):
    raise ValueError('Incomplete artifact list')
binding = dict(run=run, attempt=attempt)
leg_binding_name = 'native-build-binding-' + system + '.json'
roles = [('outgoing', 'low_', '0.1.999'), ('incoming', '', env['EVB_RELEASE_VERSION'])]
for role, prefix, version in roles:
    identifier = env[role.upper() + '_ID']
    digest = 'sha256:' + env[role.upper() + '_DIGEST'].removeprefix('sha256:')
    expected_name = f'stable-{system}-{prefix}{attempt}'
    item, = [a for a in listing['artifacts'] if str(a['id']) == identifier and not a['expired']
             and a['workflow_run']['id'] == int(run)]
    if item['name'] != expected_name or item['digest'] != digest:
        raise ValueError('Wrong paired leg artifact for ' + role)
    binding[role] = dict(id=identifier, digest=digest, version=version)
    archive = root / (role + '.zip')
    with archive.open('xb') as dest:
        subprocess.run(['gh', 'api', f'repos/{repo}/actions/artifacts/{identifier}/zip'], stdout=dest, check=True, timeout=600)
    verify(archive, item['size_in_bytes'], digest)
    directory = root / role
    directory.mkdir()
    expected = names(version) + feeds.get(system, []) + [leg_binding_name]
    with zipfile.ZipFile(archive) as z:
        if sorted(z.namelist()) != sorted(expected):
            raise ValueError('Unexpected paired leg contents')
        receipt = json.loads(z.read(leg_binding_name))
        if (receipt.get('schemaVersion') != 1 or receipt.get('leg') != system
                or receipt.get('commit') != env['EVB_RELEASE_TARGET_SHA']
                or receipt.get('version') != version or receipt.get('identity') != 'stable'):
            raise ValueError('Wrong paired leg binding')
        by_name = {entry['name']: entry for entry in receipt['assets']}
        for name in names(version):
            dest_path = directory / name
            with z.open(name) as src, dest_path.open('xb') as dest:
                shutil.copyfileobj(src, dest)
            asset = by_name[name]
            verify(dest_path, asset['size'], 'sha256:' + asset['sha256'])
    archive.unlink()

release = api('releases/latest')
tag = release['tag_name']
if release['draft'] or release['prerelease'] or not re.fullmatch(r'v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)', tag):
    raise ValueError('Expected the public Stable release')
public = tag[1:]
directory = root / 'public'
directory.mkdir()
for name in names(public):
    asset, = [a for a in release['assets'] if a['name'] == name and a['state'] == 'uploaded']
    subprocess.run(['gh', 'release', 'download', tag, '-R', repo, '-p', name, '-D', str(directory)], check=True, timeout=300)
    verify(directory / name, asset['size'], asset['digest'])
binding['publicVersion'] = public
(root / 'binding.json').write_text(json.dumps(binding), encoding='utf-8')
with open(env['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
    print('outgoing=' + binding['outgoing']['version'], file=output)
    print('public=' + public, file=output)
