#!/usr/bin/env python3
"""Stage a relocatable FFmpeg and its non-system libraries for the macOS app."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
STAGE = ROOT / 'src-tauri/binaries/macos'

def run(*args):
    return subprocess.check_output(args, text=True).strip()

def dependencies(path):
    return [line.strip().split(' (compatibility')[0] for line in run('otool', '-L', str(path)).splitlines()[1:]]

def stage(output=STAGE, companion_tools=False):
    source = Path(os.environ.get('WONDERSHOT_FFMPEG', shutil.which('ffmpeg') or '/opt/homebrew/bin/ffmpeg')).resolve()
    if not source.is_file():
        raise SystemExit('FFmpeg is required to build Wondershot. Install it with brew install ffmpeg.')
    if output.exists():
        shutil.rmtree(output)
    libs = output / 'libs'
    libs.mkdir(parents=True)
    copied = {}

    def copy(path, executable_name=None):
        path = path.resolve()
        if path in copied:
            return copied[path]
        name = executable_name or path.name
        if not executable_name and any(p.name == name for p in copied.values()):
            name = hashlib.sha256(str(path).encode()).hexdigest()[:8] + '-' + name
        dest = output / name if executable_name else libs / name
        shutil.copy2(path, dest)
        dest.chmod(0o755)
        copied[path] = dest
        if not executable_name:
            subprocess.run(['install_name_tool', '-id', '@rpath/' + name, str(dest)], check=True)
        for dep in dependencies(path):
            if dep.startswith(('/System/', '/usr/lib/')):
                continue
            resolved = Path(dep.replace('@loader_path', str(path.parent)))
            if dep.startswith('@rpath/'):
                # Homebrew libraries normally use absolute install names.
                # Fail rather than produce an app with unresolved dependencies.
                raise RuntimeError(f'Cannot stage unresolved dependency {dep} in {path}')
            if resolved.resolve() == path:
                continue
            if not resolved.is_file():
                raise RuntimeError(f'Missing dependency {dep} in {path}')
            target = copy(resolved)
            load = ('@executable_path/libs/' if executable_name else '@loader_path/') + target.name
            subprocess.run(['install_name_tool', '-change', dep, load, str(dest)], check=True)
        subprocess.run(['codesign', '--force', '--sign', '-', str(dest)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return dest

    tools = [copy(source, 'ffmpeg')]
    if companion_tools:
        for name in ('ffprobe', 'ffplay'):
            tools.append(copy(source.with_name(name), name))
    (output / 'FFMPEG-LICENSE.txt').write_text(run(str(source), '-L') + '\n')
    for binary in tools:
        # ffplay can wait for a macOS GUI session even with -version in CI.
        if binary.name != 'ffplay':
            subprocess.run([str(binary), '-version'], check=True, stdout=subprocess.DEVNULL, timeout=30)
    print(f'Staged {", ".join(tool.name for tool in tools)} with {len(copied) - len(tools)} relocatable libraries')

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, help='stage into a new directory')
    parser.add_argument('--companion-tools', action='store_true')
    args = parser.parse_args()
    if args.output is not None and (args.output.exists() or args.output.is_symlink()):
        parser.error('--output must be a new directory')
    stage(args.output or STAGE, args.companion_tools)
