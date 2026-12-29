"""Prepare Luna on a fresh checkout with Python 3.11+, Docker (linux/arm64), curl and tar.

From the repository root:
    printf '\\n/.amp/in/\\n' >> "$(git rev-parse --git-path info/exclude)"
    python3 bench/luna/setup.py
"""

import hashlib
import subprocess as sp
import tempfile
from pathlib import Path

import clients

ROOT = Path(__file__).resolve().parents[2]
LUNA = ROOT / '.amp/in/luna'
BASE = 'tk-luna-base:latest'
UBUNTU = 'ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09'
DOCKERFILE = f'''FROM {UBUNTU}
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends python3 git ca-certificates ripgrep curl && rm -rf /var/lib/apt/lists/*
'''
URL = 'https://github.com/tschk/telekinesis/releases/download/v0.6.31/tk-aarch64-unknown-linux-gnu.tar.gz'
ARCHIVE_SHA = 'e99cb85209f7d7a73de805156c2aae55d38c5faa9e5d8945991bdf694e35fce5'
TK_SHA = 'dbbef6458cfa00145798c6681454dc5aa58677fede18575e6c61c0909f19bf9d'
LIBS = {
    'ld-linux-aarch64.so.1': 'acdf33063ca493829e874f3f458e6f4f7d5fbb7ced05837a10a09d246a277455',
    'libc.so.6': '6eed7e5389a9d692988c624d153b1b963a3d4a8759985b0d6db215c7514f7c4e',
    'libgcc_s.so.1': '4b1fc3679b4d1a1881b53e8f86c68c204f36964719676f9caf367b44da547926',
    'libm.so.6': '5324b340093a58cb069cc81fca712b2c4adf8e18925b2839c507338f46a3df47',
}


def check_exclusion():
    path = sp.check_output(['git', 'rev-parse', '--git-path', 'info/exclude'], cwd=ROOT, text=True)
    exclude = ROOT / path.strip()
    if not exclude.exists() or '/.amp/in/' not in exclude.read_text().splitlines():
        raise SystemExit(f'Add /.amp/in/ to {exclude} before setup')
    sp.run(['git', 'check-ignore', '-q', '.amp/in/luna/bin/tk'], cwd=ROOT, check=True)


def ensure_base():
    if not sp.check_output(['docker', 'image', 'ls', '-q', BASE]).strip():
        sp.run(['docker', 'build', '--platform=linux/arm64', '--load', '-t', BASE, '-'],
               input=DOCKERFILE, text=True, check=True)
    fmt = '{{.Os}}/{{.Architecture}} {{index .Config.Labels "org.opencontainers.image.version"}}'
    platform = sp.check_output(['docker', 'image', 'inspect', '--format', fmt, BASE], text=True)
    if platform.strip() != 'linux/arm64 24.04':
        raise SystemExit(f'Expected Ubuntu 24.04 linux/arm64; refusing to replace {BASE}')


def verify(path, expected):
    with path.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != expected:
            raise SystemExit(f'Checksum mismatch for {path}')


def install_tk():
    dest = LUNA / 'bin'
    if dest.exists():
        verify(dest / 'tk', TK_SHA)
        for name, digest in LIBS.items():
            verify(dest / name, digest)
        return
    with tempfile.TemporaryDirectory(dir=LUNA) as tmp:
        archive = Path(tmp) / 'tk.tar.gz'
        stage = Path(tmp) / 'bin'
        stage.mkdir()
        sp.run(['curl', '-qfsSL', '--retry', '2', URL, '-o', archive], check=True)
        verify(archive, ARCHIVE_SHA)
        sp.run(['tar', 'xzf', archive, '-C', stage, 'tk'], check=True)
        verify(stage / 'tk', TK_SHA)
        (stage / 'tk').chmod(0o755)
        # Use the original Ubuntu layer, independent of later apt upgrades in the base.
        with (Path(tmp) / 'libs.tar').open('wb') as out:
            sp.run(['docker', 'run', '--rm', '--network=none', '--platform=linux/arm64', UBUNTU,
                    'tar', 'cf', '-', '-C', '/usr/lib/aarch64-linux-gnu', *LIBS], stdout=out, check=True)
        sp.run(['tar', 'xf', Path(tmp) / 'libs.tar', '-C', stage], check=True)
        for name, digest in LIBS.items():
            verify(stage / name, digest)
        stage.rename(dest)


if __name__ == '__main__':
    check_exclusion()
    ensure_base()
    LUNA.mkdir(parents=True, exist_ok=True)
    install_tk()
    clients.install()
