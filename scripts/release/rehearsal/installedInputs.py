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

listing = api('actions/runs/' + run + '/artifacts?per_page=100')
if listing['total_count'] != len(listing['artifacts']):
    raise ValueError('Incomplete artifact list')
binding = dict(run=run, attempt=attempt)
marker = 'evb-viewer-native.json'
for role in ['outgoing', 'incoming']:
    identifier = env[role.upper() + '_ID']
    digest = 'sha256:' + env[role.upper() + '_DIGEST'].removeprefix('sha256:')
    item, = [a for a in listing['artifacts'] if str(a['id']) == identifier and not a['expired']
             and a['workflow_run']['id'] == int(run)]
    match = re.fullmatch(r'native-release-((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))-' + attempt, item['name'])
    if not match or item['digest'] != digest:
        raise ValueError('Wrong paired artifact for ' + role)
    version = match[1]
    if role == 'incoming' and version != env['EVB_RELEASE_VERSION']:
        raise ValueError('Wrong incoming version')
    binding[role] = dict(id=identifier, digest=digest, version=version)
    archive = root / (role + '.zip')
    with archive.open('xb') as dest:
        subprocess.run(['gh', 'api', f'repos/{repo}/actions/artifacts/{identifier}/zip'], stdout=dest, check=True, timeout=600)
    verify(archive, item['size_in_bytes'], digest)
    directory = root / role
    directory.mkdir()
    expected = [marker, 'latest-mac.yml', 'latest-win-x64.yml', 'latest-win-arm64.yml']
    expected += ['EVB-Viewer-' + version + '-' + end for end in
                 ['arm64.dmg', 'arm64.zip', 'x64-setup.exe', 'arm64-setup.exe', 'amd64.deb', 'arm64.deb']]
    with zipfile.ZipFile(archive) as z:
        if sorted(z.namelist()) != sorted(expected):
            raise ValueError('Unexpected paired aggregate contents')
        if json.loads(z.read(marker)) != dict(schema=1, version=version, commit=env['EVB_RELEASE_TARGET_SHA']):
            raise ValueError('Wrong paired release marker')
        for name in names(version) + [marker]:
            with z.open(name) as src, (directory / name).open('xb') as dest:
                shutil.copyfileobj(src, dest)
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
