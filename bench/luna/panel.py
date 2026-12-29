"""Fixed holdout, excluding the two calibration tasks. Stage one image at a time."""
import argparse
import concurrent.futures as futures
import fcntl
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import subprocess as sp
import sys
import tomllib

from official import ASTRA, CLIENTS, ROOT, WORK, check_exclusion, digest, trial

DEEP = '''aiomonitor-task-snapshots-diff sql-formatter-bigquery-pipe-formatting
awilix-async-container-initialization clack-async-autocomplete-options
scriggo-method-declarations arktype-json-schema-refs-dependencies
obsidian-linter-link-format-conversion optique-conditional-option-dependencies
happy-dom-abort-pending-body-reads expr-try-catch-errors
katex-multicolumn-array-spans yjs-map-conflict-detection'''.split()
PRO = '''instance_internetarchive__openlibrary-6e889f4a733c9f8ce9a9bd2ec6a934413adcedb9-ve8c8d62a2b60610a3c4631f5f23ed866bada9818
instance_qutebrowser__qutebrowser-6b320dc18662580e1313d2548fdd6231d2a97e6d-v363c8a7e5ccdf6968fc7ab84a2053ac78036691d
instance_navidrome__navidrome-27875ba2dd1673ddf8affca526b0664c12c3b98b
instance_element-hq__element-web-cf3c899dd1f221aa1a1f4c5a80dffc05b9c21c85-vnan
instance_NodeBB__NodeBB-767973717be700f46f06f3e7f4fc550c63509046-vnan
instance_flipt-io__flipt-3b2c25ee8a3ac247c3fad13ad8d64ace34ec8ee7
instance_internetarchive__openlibrary-7edd1ef09d91fe0b435707633c5cc9af41dedddf-v76304ecdb3a5954fcf13feb710e8c40fcf24b73c
instance_qutebrowser__qutebrowser-1943fa072ec3df5a87e18a23b0916f134c131016-vafb3e8e01b31319c66c4e666b8a3b1d8ba55db24
instance_navidrome__navidrome-dfa453cc4ab772928686838dc73d0130740f054e
instance_element-hq__element-web-aec454dd6feeb93000380523cbb0b3681c0275fd-vnan
instance_internetarchive__openlibrary-f343c08f89c772f7ba6c0246f384b9e6c3dc0add-v08d8e8889ec945ab821fb156c04c7d2e2810debb
instance_qutebrowser__qutebrowser-ff1c025ad3210506fc76e1f604d8c8c27637d88e-v363c8a7e5ccdf6968fc7ab84a2053ac78036691d'''.split()


def interrupted(folder):
    marker = folder / 'interrupted'
    if not marker.is_file():
        return False
    manifest = (folder / 'manifest.json').read_bytes()
    identity = '{suite}.{task}.{client}.{repeat}'.format(**json.loads(manifest))
    if ((folder / 'generation.json').exists() or (folder / 'result.json').exists()
            or folder.name.partition('.')[2] != identity
            or marker.read_text().strip() != hashlib.sha256(manifest).hexdigest()):
        raise ValueError(f'Invalid interruption marker: {folder.name}')
    return True


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('pro_root', type=Path, help='Pinned SWE-bench_Pro-os checkout')
    parser.add_argument('--live', action='store_true')
    args = parser.parse_args()
    if sp.check_output(['git', '-C', args.pro_root, 'rev-parse', 'HEAD'], text=True).strip() != '66f92766bba642462d4bbe5479e83f91f9211862':
        parser.error('wrong SWE-bench Pro revision')
    tasks = []
    for pro, deep in zip(PRO, DEEP, strict=True):
        tasks.extend([ROOT / 'deep/tasks' / deep, args.pro_root / 'v2/tasks' / pro])
    for task in tasks:
        print(task.name, tomllib.loads((task / 'task.toml').read_text())['environment']['docker_image'], flush=True)
    if not args.live:
        sys.exit()
    if not ASTRA or not os.getenv('TK_BENCH_OPENAI_API_KEY'):
        parser.error('Astra credentials required')
    os.umask(0o077)
    check_exclusion()
    with (WORK / 'panel.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        for task in tasks:
            suite = 'pro' if task.name.startswith('instance_') else 'deep'
            jobs = []
            for i in range(1, 6):
                for client in random.Random(20261225 + i).sample(CLIENTS, len(CLIENTS)):
                    folder = WORK / 'runs' / f'panel2.{suite}.{task.name}.{client}.{i}'
                    if interrupted(folder):
                        print('skipping interrupted trial', folder.name, flush=True)
                    elif not (folder / 'result.json').is_file():
                        jobs.append((client, i))
            if not jobs:
                continue
            image = tomllib.loads((task / 'task.toml').read_text())['environment']['docker_image']
            if not image.startswith(('ghcr.io/scaleapi/swe-bench_pro-v2:', 'public.ecr.aws/d3j8x8q7/swe-bench-202605:')):
                raise ValueError(image)
            cached = sp.run(['docker','image','inspect',image], capture_output=True).returncode == 0
            if not cached:
                if shutil.disk_usage(WORK).free < 14 * 2**30:
                    raise RuntimeError('insufficient space for another task image')
                sp.run(['docker','pull','--platform=linux/amd64',image], check=True)
            digest.cache_clear()
            options = argparse.Namespace(batch='panel2', task=task, grade_only=False, generate_only=False)
            workers = 3 if suite == 'pro' else 2
            # Ordered map can idle every other slot behind a single three-hour timeout.
            with futures.ThreadPoolExecutor(workers) as pool:
                pending = set()
                for client, repeat in jobs:
                    if len(pending) == workers:
                        done, pending = futures.wait(pending, return_when=futures.FIRST_COMPLETED)
                        for finished in done:
                            finished.result()
                    pending.add(pool.submit(trial, options, client, repeat))
                for finished in pending:
                    finished.result()
            if not cached:
                sp.run(['docker','image','rm',image], check=True)
