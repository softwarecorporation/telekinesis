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
PANEL_TWO_SHA = '1ad7729314d99783be8a3be3c6b33f7f50cbb0bdab0db5e0bba2452a844e2c45'
PANEL_THREE_SHA = '8169a2622f2e232b7e37fc6ce3298a79f002d58c90361565d3934c63eb643a56'
RELAY_SHA = '34b67f7e730945c1cd84d83dafac76150d6d015e702ed6aae26f6ea78aad7b65'
RATE_LIMIT_SHA = '58bbac6255f6605076d51396543163a0d5e64c75ccea8f91d8b0d6acfb124674'
GLM_OVERLAP_SHA = '8cccd0f9e89c2d90c7062bb78d26d7a1a31746d8889dded5f37ea3b4fb2c309b'
OVERLAP_SHA = '6e89bc57d0b4f158bde8a0047644bed3bc073008c93caab6c85bec212566d284'
MATCHED_SHA = '72e342065c26fefd89824d96f0e5a8ff37fb7d44131c76e301b993cd3b634979'
FROZEN_MANIFESTS = (MANIFEST_SHA, PANEL_ONE_SHA, PANEL_TWO_SHA, PANEL_THREE_SHA, RELAY_SHA,
                    RATE_LIMIT_SHA, GLM_OVERLAP_SHA, OVERLAP_SHA, MATCHED_SHA)
FRESH_SHA = '54c42376781043cecde8dc766af366e3a1c3ba7dc0d1a9fecd5e7749ebae70fa'
DISJOINT_SHA = '07f0a595d685bc62f8c05123d387d4a8e0b5b38e3b6280f2bf0d001064a35b2b'
RESERVE_SHA = '78e5d7547e1515cb0369fe4533e77b1091209c327c9c8801a1e81a3492f7d5a0'
CONTROL_QUEUES = (FRESH_SHA, DISJOINT_SHA, RESERVE_SHA)
SUBSTITUTIONS = (
    (0, {'element-hq__element-web': [2], 'internetarchive__openlibrary': [11]}),
    (1, {'element-hq__element-web': [1], 'NodeBB__NodeBB': [12, 15]}),
    (2, {'element-hq__element-web': [2], 'ansible__ansible': [7],
         'internetarchive__openlibrary': [9], 'qutebrowser__qutebrowser': [17, 19]}),
    (0, {'element-hq__element-web': [0, 1]}),
    (1, {'element-hq__element-web': [3], 'ansible__ansible': [5]}),
    (1, {'NodeBB__NodeBB': [12, 14]}),
    (0, {'NodeBB__NodeBB': [13]}),
)
CALIBRATION = 'instance_internetarchive__openlibrary-00bec1e7c8f3272c469a58e1377df03f955ed478-v13642507b4fc1f8d234172bf8129942da2c2ca26'
REPOS = ('element-hq__element-web', 'ansible__ansible', 'internetarchive__openlibrary',
         'NodeBB__NodeBB', 'qutebrowser__qutebrowser')
SEED = 'tk-pro-v2:1:'
EXCLUDE = re.compile(r'auth|secur|password|credential|encrypt|decrypt|token|certificat|vulnerab|ssh|'
                     r'attack|exploit|malware|privilege|injection|session|permission|private key|'
                     r'cryptograph|sandbox|secret|xss|cve-|bypass|firewall|scann|payload', re.I)


def load_tasks(archive):
    prefix = f'SWE-bench_Pro-os-{REV}/v2/tasks/'
    tasks = {}
    with tarfile.open(archive, 'r|gz') as source:
        for member in source:
            if not member.isfile() or not member.name.startswith(prefix):
                continue
            task, name = member.name.removeprefix(prefix).split('/', 1)
            if not name.startswith('solution/'):
                tasks.setdefault(task, {})[name] = source.extractfile(member).read()
    if len(tasks) != 642 or not {*PRO, CALIBRATION}.issubset(tasks):
        raise ValueError('wrong Pro V2 pool')
    return tasks


def pinned_entry(task, files, images):
    config = tomllib.loads(files['task.toml'].decode())
    image = config['environment']['docker_image']
    if config['agent']['network_mode'] != 'no-network' or image != 'ghcr.io/scaleapi/swe-bench_pro-v2:' + task:
        raise ValueError(f'unexpected task: {task}')
    return dict(task=task, image=f'{image}@{images[task]}',
                hashes={name: sha256(data).hexdigest() for name, data in files.items()})


def fresh_queue(archive, *, disjoint=False, reserves=False):
    tasks = load_tasks(archive)
    images = json.loads(Path(__file__).with_name('pro_fresh_images.json').read_bytes())
    expected = FRESH_SHA
    if disjoint or reserves:
        images.update(json.loads(Path(__file__).with_name('pro_web_images.json').read_bytes()))
        expected = DISJOINT_SHA
    prior = set(json.loads(Path(__file__).with_name('pro_images.json').read_bytes()))
    if reserves:
        prior.update(images)
        images = json.loads(Path(__file__).with_name('pro_reserve_images.json').read_bytes())
        expected = RESERVE_SHA
    prior.update([*PRO, CALIBRATION])
    # Prior exclusions without a published image pin.
    prior.update(t for t in tasks if t.startswith(('instance_ansible__ansible-1ee70fc2',
                                                  'instance_qutebrowser__qutebrowser-473a15f7',
                                                  'instance_qutebrowser__qutebrowser-e15d2663')))
    seen = set()
    used_tests = set()
    queue = []
    for task in sorted(prior) + sorted(images, key=lambda t: sha256((SEED + t).encode()).digest()):
        files = tasks[task]
        tests = json.loads(files['tests/config.json'])
        fixes = frozenset(pro_test_names(tests['fail_to_pass']))
        keys = {('prompt', files['instruction.md']), ('patch', files['tests/test_patch.patch']), ('fixes', fixes)}
        if task in prior:
            seen.update(keys)
            used_tests.update(fixes)
            continue
        if seen & keys:
            continue
        seen.update(keys)
        if (disjoint or reserves) and not used_tests.isdisjoint(fixes):
            continue
        used_tests.update(fixes)
        regressions = pro_test_names(tests['pass_to_pass'])
        if EXCLUDE.search(files['instruction.md'].decode()) or not fixes or not regressions or fixes & regressions:
            raise ValueError(f'unexpected task: {task}')
        queue.append(pinned_entry(task, files, images))
    encoded = json.dumps(dict(rev=REV, seed=SEED, queue=queue), sort_keys=True, indent=2).encode()
    if sha256(encoded).hexdigest() != expected:
        raise ValueError('Pro V2 control queue differs from the frozen selection')
    return encoded


def manifest(archive, *, checked=0):
    tasks = load_tasks(archive)
    images = json.loads(Path(__file__).with_name('pro_images.json').read_bytes())
    prior = sorted([*PRO, CALIBRATION])
    panels = [[], [], []]
    seen = set()
    for repo in REPOS:
        pool = [task for task in tasks.keys() - prior if task.startswith(f'instance_{repo}-')]
        replacements = [(panel, slot) for panel, changes in SUBSTITUTIONS[:checked]
                        for slot in changes.get(repo, [])]
        needed = 12 + len(replacements)
        selected = 0
        for task in sorted(pool, key=lambda t: sha256((SEED + t).encode()).digest()):
            files = tasks[task]
            prompt = files['instruction.md']
            tests = json.loads(files['tests/config.json'])
            fixes = pro_test_names(tests['fail_to_pass'])
            regressions = pro_test_names(tests['pass_to_pass'])
            if EXCLUDE.search(prompt.decode()) or not fixes or not regressions or fixes & regressions:
                continue
            if checked >= 2 and task.startswith('instance_element-hq__element-web-27139ca6'):
                continue  # Pristine reserve omitted three required tests.
            if checked >= 3 and task.startswith('instance_qutebrowser__qutebrowser-473a15f7'):
                continue  # All 364 intended failures were setup errors.
            if checked >= 5 and task.startswith('instance_element-hq__element-web-6205c704'):
                continue  # Pristine output omitted eight required tests.
            if prompt in seen:
                raise ValueError(f'unexpected task: {task}')
            seen.add(prompt)
            entry = dict(repo=repo, **pinned_entry(task, files, images))
            if selected >= 12:
                panel, slot = replacements[selected - 12]
                entry['replaces'] = panels[panel][slot]['task']
                panels[panel][slot] = entry
            else:
                panels[selected % 3].append(entry)
            selected += 1
            if selected == needed:
                break
        if selected != needed:
            raise ValueError(f'insufficient tasks: {repo}')
    data = dict(rev=REV, seed=SEED, excluded_prior=prior, panels=panels)
    encoded = json.dumps(data, sort_keys=True, indent=2).encode()
    if sha256(encoded).hexdigest() != FROZEN_MANIFESTS[checked]:
        raise ValueError('Pro V2 holdout differs from the frozen selection')
    return encoded


def matched_panels(archive):
    # Only the third original panel remained unseen by all four clients.
    third = json.loads(manifest(archive, checked=7))['panels'][2]
    pool = [third[i] for i in (0, 1, 2, 3, 5, 6, 7, 8, 9, 11, 17)]
    # Missing required rows, setup errors or incomplete control pairs.
    failed = {'25858f9f', '5e0d6dc1', '6dd402c0', '52708364', 'f0341c0b', 'de4a1c1a', '415e08c2'}
    for reserves in (False, True):
        queue = json.loads(fresh_queue(archive, disjoint=True, reserves=reserves))['queue']
        pool.extend(queue)
    panels = [[], [], []]
    for repo, count in [('element-hq__element-web', 1), ('ansible__ansible', 7),
                        ('internetarchive__openlibrary', 4), ('qutebrowser__qutebrowser', 8)]:
        prefix = f'instance_{repo}-'
        entries = [e for e in pool if e['task'].startswith(prefix) and e['task'][len(prefix):][:8] not in failed]
        entries.sort(key=lambda e: sha256((SEED + e['task']).encode()).digest())
        for i, entry in enumerate(entries[:3 * count]):
            entry.pop('replaces', None)
            panels[i % 3].append(dict(entry, repo=repo))
    encoded = json.dumps(dict(rev=REV, seed=SEED, panels=panels), sort_keys=True, indent=2).encode()
    if sha256(encoded).hexdigest() != MATCHED_SHA:
        raise ValueError('Pro V2 matched panels differ from the frozen selection')
    return encoded


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    parser.add_argument('output', type=Path)
    controls = parser.add_mutually_exclusive_group()
    controls.add_argument('--matched-panels', action='store_true', help='freeze three matched panels from verified controls')
    controls.add_argument('--fresh-queue', action='store_true', help='select unused controls, not scored panels')
    controls.add_argument('--disjoint-queue', action='store_true', help='exclude even partially repeated failing tests')
    controls.add_argument('--reserve-queue', action='store_true', help='select controls disjoint from all previous pins')
    controls.add_argument('--panel-one', dest='checked', action='store_const', const=1, default=0,
                          help='apply the two panel-one control substitutions')
    controls.add_argument('--panel-two', dest='checked', action='store_const', const=2,
                          help='apply control substitutions through panel two')
    controls.add_argument('--panel-three', dest='checked', action='store_const', const=3,
                          help='apply control substitutions through panel three')
    controls.add_argument('--corrected-relay', dest='checked', action='store_const', const=4,
                          help='also replace the two tasks exposed before the MiMo relay fix')
    controls.add_argument('--rate-limit-reserves', dest='checked', action='store_const', const=5,
                          help='also replace the two GLM tasks interrupted by HTTP 429')
    controls.add_argument('--glm-overlap-reserves', dest='checked', action='store_const', const=6,
                          help='also replace the two GLM tasks affected by concurrent execution')
    controls.add_argument('--overlap-reserves', dest='checked', action='store_const', const=7,
                          help='also replace the MiMo task that overlapped a local benchmark')
    args = parser.parse_args()
    if args.matched_panels:
        encoded = matched_panels(args.archive)
    elif args.fresh_queue or args.disjoint_queue or args.reserve_queue:
        encoded = fresh_queue(args.archive, disjoint=args.disjoint_queue, reserves=args.reserve_queue)
    else:
        encoded = manifest(args.archive, checked=args.checked)
    with args.output.open('xb') as out:
        out.write(encoded)
    print(sha256(encoded).hexdigest())
