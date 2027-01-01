"""Reproduce the preselected GLM repository panels without running agents or tests."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import tarfile
import tomllib

from deep import HUB, REV

SEED = 'tk-glm-v1:'
MANIFEST_SHA = '386ad32f8d1589d7bcdb981edd604a57a9c155a5c548f05f0b7e356afa0aadae'
PRIOR = '''adaptix-name-mapping-aliases aiomonitor-task-snapshots-diff
arktype-json-schema-refs-dependencies awilix-async-container-initialization
cattrs-partial-structuring-recovery clack-async-autocomplete-options
expr-try-catch-errors happy-dom-abort-pending-body-reads httpx-multipart-response-parsing
httpx-streaming-json-iteration katex-multicolumn-array-spans kombu-single-active-consumer-priority
mobly-grouped-test-barriers obsidian-linter-link-format-conversion
optique-conditional-option-dependencies python-statemachine-state-data-scoping
returns-validated-error-accumulation scriggo-method-declarations sql-formatter-bigquery-pipe-formatting
sqlfmt-create-table-ddl-formatting sqlite-utils-safe-import-checkpoints textual-richlog-follow-state
tomlkit-toml-table-converters yjs-map-conflict-detection'''.split()
EXCLUDED = ('bandit-', 'pwntools-', 'ipython-', 'onedump-', 'actionlint-',
            'httpx-deterministic-cookie', 'wasmi-', 'kgateway-', 'claude-code-')


def manifest(hub, archive):
    pool = json.loads(hub.read_bytes())['benchmarks']['deep-swe']
    if pool['commit'] != REV:
        raise ValueError('wrong DeepSWE revision')
    ordered = sorted(pool['subsets']['full'], key=lambda task: sha256((SEED + task).encode()).digest())
    repos = {}
    reserves = []
    with tarfile.open(archive) as source:
        for task in ordered:
            if task in PRIOR or task.startswith(EXCLUDED):
                continue
            prefix = f'deep-swe-{REV}/tasks/{task}/'
            files = {name: source.extractfile(prefix + name).read()
                     for name in ('task.toml', 'instruction.md', 'tests/config.json')}
            config = tomllib.loads(files['task.toml'].decode())
            if any(config[role]['network_mode'] != 'no-network' for role in ('agent', 'verifier')):
                raise ValueError(f'{task}: expected offline task')
            meta = config['metadata']
            url = meta['repository_url']
            row = dict(task=task, repo=url, base=meta['base_commit_hash'], language=pool['task_strata'][task],
                       hashes={name: sha256(data).hexdigest() for name, data in files.items()})
            repo = url.lower().removesuffix('.git')
            if repo in repos:
                reserves.append((repo, row))
            else:
                repos[repo] = row
    rows = sorted(repos.values(), key=lambda row: row['language'])
    panels = [rows[i::3] for i in range(3)]
    # Replace interrupted trials after dealing, preserving every other slot.
    occupied = {row['repo'].lower().removesuffix('.git') for row in panels[0]}
    interrupted = ['participle-grammar-conflict-analysis', 'opa-rego-rule-profiling']
    for task in interrupted:
        pilot = panels[0][0]
        if pilot['task'] != task:
            raise ValueError('unexpected interrupted task')
        repo, panels[0][0] = next((repo, row) for repo, row in reserves
                                  if repo not in occupied and row['language'] == pilot['language'])
        occupied.add(repo)
    data = dict(rev=REV, hub=HUB, seed=SEED, excluded_prior=sorted([*PRIOR, *interrupted]),
                excluded_prefixes=EXCLUDED, panels=panels)
    encoded = json.dumps(data, sort_keys=True, indent=2).encode()
    if sha256(encoded).hexdigest() != MANIFEST_SHA:
        raise ValueError('holdout differs from the frozen selection')
    return encoded


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('hub', type=Path, help='pinned harness-leaderboard benchmarks.json')
    parser.add_argument('archive', type=Path, help='pinned DeepSWE tarball')
    parser.add_argument('output', type=Path, help='new local manifest file')
    args = parser.parse_args()
    encoded = manifest(args.hub, args.archive)
    with args.output.open('xb') as out:
        out.write(encoded)
