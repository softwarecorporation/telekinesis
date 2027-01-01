"""Select three disjoint Pro V2 panels offline, before image checks or inference."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import tarfile
import tomllib

from official_grade import pro_test_names
from panel import PRO

REV = '66f92766bba642462d4bbe5479e83f91f9211862'
MANIFEST_SHA = 'fb55281f78d431d9a12f9677ad68a8af2cb0a4a7919f603e72c0eec71186b84c'
PANEL_ONE_SHA = '5193e90a52421d07f32b24953dd3d4330866ab3214e0e063f240e7d3ffd71e8e'
INCOMPLETE = {'element-hq__element-web': 2, 'internetarchive__openlibrary': 11}
CALIBRATION = 'instance_internetarchive__openlibrary-00bec1e7c8f3272c469a58e1377df03f955ed478-v13642507b4fc1f8d234172bf8129942da2c2ca26'
REPOS = ('element-hq__element-web', 'ansible__ansible', 'internetarchive__openlibrary',
         'NodeBB__NodeBB', 'qutebrowser__qutebrowser')
SEED = 'tk-pro-v2:1:'
EXCLUDE = re.compile(r'auth|secur|password|credential|encrypt|decrypt|token|certificat|vulnerab|ssh|'
                     r'attack|exploit|malware|privilege|injection|session|permission|private key|'
                     r'cryptograph|sandbox|secret|xss|cve-|bypass|firewall|scann|payload', re.I)


def manifest(archive, *, panel_one=False):
    prefix = f'SWE-bench_Pro-os-{REV}/v2/tasks/'
    images = json.loads(Path(__file__).with_name('pro_images.json').read_bytes())
    prior = sorted([*PRO, CALIBRATION])
    panels = [[], [], []]
    seen = set()
    tasks = {}
    with tarfile.open(archive, 'r|gz') as source:
        for member in source:
            if not member.isfile() or not member.name.startswith(prefix):
                continue
            task, name = member.name.removeprefix(prefix).split('/', 1)
            if not name.startswith('solution/'):
                tasks.setdefault(task, {})[name] = source.extractfile(member).read()
    if len(tasks) != 642 or not set(prior).issubset(tasks):
        raise ValueError('wrong Pro V2 pool')
    for repo in REPOS:
        pool = [task for task in tasks.keys() - prior if task.startswith(f'instance_{repo}-')]
        replacement = INCOMPLETE.get(repo) if panel_one else None
        needed = 13 if replacement is not None else 12
        selected = 0
        for task in sorted(pool, key=lambda t: sha256((SEED + t).encode()).digest()):
            files = tasks[task]
            prompt = files['instruction.md']
            tests = json.loads(files['tests/config.json'])
            fixes = pro_test_names(tests['fail_to_pass'])
            regressions = pro_test_names(tests['pass_to_pass'])
            if EXCLUDE.search(prompt.decode()) or not fixes or not regressions or fixes & regressions:
                continue
            config = tomllib.loads(files['task.toml'].decode())
            image = config['environment']['docker_image']
            if (config['agent']['network_mode'] != 'no-network' or
                    image != 'ghcr.io/scaleapi/swe-bench_pro-v2:' + task or prompt in seen):
                raise ValueError(f'unexpected task: {task}')
            seen.add(prompt)
            hashes = {name: sha256(data).hexdigest() for name, data in files.items()}
            pinned = f'{image}@{images[task]}'
            entry = dict(repo=repo, task=task, image=pinned, hashes=hashes)
            if selected == 12:
                entry['replaces'] = panels[0][replacement]['task']
                panels[0][replacement] = entry
            else:
                panels[selected % 3].append(entry)
            selected += 1
            if selected == needed:
                break
        if selected != needed:
            raise ValueError(f'insufficient tasks: {repo}')
    data = dict(rev=REV, seed=SEED, excluded_prior=prior, panels=panels)
    encoded = json.dumps(data, sort_keys=True, indent=2).encode()
    if sha256(encoded).hexdigest() != (PANEL_ONE_SHA if panel_one else MANIFEST_SHA):
        raise ValueError('Pro V2 holdout differs from the frozen selection')
    return encoded


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--panel-one', action='store_true', help='apply the two panel-one control substitutions')
    args = parser.parse_args()
    encoded = manifest(args.archive, panel_one=args.panel_one)
    with args.output.open('xb') as out:
        out.write(encoded)
    print(sha256(encoded).hexdigest())
