"""Linux whole-tree PSS sampling for the launched Chromium process tree."""

import os
from pathlib import Path

import psutil


def process_pss_mib(pid):
    try:
        lines = Path(f'/proc/{pid}/smaps_rollup').read_text().splitlines()
    except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
        return None
    for line in lines:
        if line.startswith('Pss:'):
            return int(line.split()[1]) / 1024.0
    return None


def sample_tree(root_pid):
    """Sum PSS and count readable processes for root_pid plus descendants."""
    try:
        root = psutil.Process(root_pid)
    except psutil.Error as exc:
        raise RuntimeError(f'chromium root process unavailable: {exc}') from exc
    try:
        processes = [root, *root.children(recursive=True)]
    except psutil.Error:
        processes = [root]
    total = 0.0
    count = 0
    for process in processes:
        pss = process_pss_mib(process.pid)
        if pss is None:
            continue
        total += pss
        count += 1
    if count == 0:
        raise RuntimeError('no readable browser process in tree')
    return {'pss_mib': round(total, 2), 'processes': count}


def find_chromium_root():
    """Find the main Chromium process below this Python/Playwright process."""
    try:
        descendants = psutil.Process(os.getpid()).children(recursive=True)
    except psutil.Error as exc:
        raise RuntimeError(f'cannot inspect process tree: {exc}') from exc
    candidates = []
    names = {'chrome', 'chromium', 'chromium-browser', 'headless_shell'}
    for process in descendants:
        try:
            cmdline = process.cmdline()
        except psutil.Error:
            continue
        if not cmdline:
            continue
        if os.path.basename(cmdline[0]) not in names:
            continue
        if any(arg.startswith('--type=') for arg in cmdline[1:]):
            continue
        candidates.append((process, cmdline))
    if not candidates:
        raise RuntimeError('could not locate main Chromium process below this process')
    # Prefer the browser launched with a Playwright DevTools connection.
    for process, cmdline in candidates:
        if any(arg.startswith('--remote-debugging-') for arg in cmdline):
            return process.pid
    return candidates[0][0].pid
