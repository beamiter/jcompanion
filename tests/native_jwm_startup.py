#!/usr/bin/env python3
"""Real JWM default coordinator startup and default-enabled four-host handoff.

No explicit shared-mode flag, coordinator launch, fake host, grant or receipt.
Private HOME/XDG/DBus/Xvfb; screenshots and the real authority journal are sampled.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import socket
import time

from native_windows import NativeSession, host

parser = argparse.ArgumentParser(description=__doc__)
for name in ('daemon', 'wm', 'shell'):
    parser.add_argument('--' + name, type=Path, required=True)
parser.add_argument('--host', type=host, action='append', required=True)
restart = parser.add_mutually_exclusive_group()
restart.add_argument('--restart', action='store_true', help='After the four-host journey, also require body resumption after a WM restart')
restart.add_argument('--restart-only', action='store_true', help='Verify default startup and WM restart with one real frontend')
parser.add_argument('--trace-focus', action='store_true', help='Archive private native focus events and frontend socket writes for diagnosis')
args = parser.parse_args()
if args.restart_only and (len(args.host) != 1 or args.host[0][0] == 'aether'):
    parser.error('provide one Rust terminal for the independent restart probe')
if not args.restart_only and ({n for n, _ in args.host} != {'anvil', 'forge', 'ember', 'frost'} or len(args.host) != 4):
    parser.error('provide all four frontends exactly once')
args.renderer, args.compositor, args.frame_sync = 'cairo', 'glx', True
args.task_canvas, args.components, args.screen = True, True, '6000x1200'
if args.restart_only:
    args.task_canvas, args.screen = False, '1700x1100'
args.anvil_block_palette = True


class DefaultSession(NativeSession):
    def focus(self, name):
        self.command('xdotool', 'mousemove', '--window', self.windows[name], '80', '40')
        super().focus(name)
        if args.trace_focus:
            self.focus_snapshot('focus-' + name)

    def focus_snapshot(self, label):
        native_focus = self.command('xdotool', 'getwindowfocus', '-f', check=False).stdout.strip()
        active = self.command('xdotool', 'getactivewindow', check=False).stdout.strip()
        desktop = ipc('get_companion_desktop_state')
        selected = next((row for row in ipc('get_windows') if row['is_focused']), None)
        result.setdefault('focus_timeline', []).append({
            'label': label, 'unix_ns': time.time_ns(), 'x11_focus': native_focus,
            'ewmh_active_window': active, 'jwm_window': selected,
            'desktop_observer': desktop, 'windows': self.windows.copy(),
        })

    def launch(self, name, argv, **kwargs):
        if name == 'jwm':
            self.env.pop('JWM_X11_FRAME_SYNC', None)
        if args.trace_focus and name in dict(args.host):
            argv = ['strace', '-D', '-f', '-ttt', '-s', '1024', '-yy',
                    '-e', 'trace=write,writev,sendto,sendmsg', '-o',
                    str(self.root / f'{name}-focus-wire.log'), *argv]
        return super().launch(name, argv, **kwargs)

    def journal(self):
        try:
            state = json.loads((self.root / 'state/jcompanion-eva/residence.json').read_text())
            return {k: state[k] for k in ('phase', 'possible_body', 'revoke_intent', 'target', 'retired_tokens')}
        except FileNotFoundError:
            return None


session = DefaultSession(args)
session.env.pop('EVA_COMPANION_SOCKET', None)
session.env.pop('EVA_COMPANION_MODE', None)
session.env['JWM_COMPANION_DAEMON'] = str(session.binaries['jcompaniond'])
for app, _ in args.host:
    p = session.root / 'config' / app / 'config.toml'
    text = '\n'.join(line for line in p.read_text().splitlines()
                     if not line.startswith(('eva_companion_enabled', 'ascii_organism_enabled')))
    p.write_text(text.replace('shell = "/bin/sh"', 'shell = ' + json.dumps(str(session.binaries['jsh']))) + '\n')


def ipc(command):
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(5)
        peer.connect(str(session.root / 'jwm-ipc.sock'))
        key = 'query' if command.startswith('get_') else 'command'
        peer.sendall(json.dumps({key: command, 'args': {}}).encode() + b'\n')
        with peer.makefile('rb') as stream:
            reply = json.loads(stream.readline())
    if not reply.get('success'):
        raise RuntimeError(reply)
    return reply.get('data')


def daemon_pids():
    found = []
    for p in Path('/proc').iterdir():
        if not p.name.isdigit():
            continue
        try:
            argv = (p / 'cmdline').read_bytes().split(b'\0')
            if argv[0] == str(session.binaries['jcompaniond']).encode():
                found.append(int(p.name))
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            pass
    return found


def place_default_window(index, app, window):
    session.focus(app)
    pid = session.window_pids[app]
    clients = [row for row in ipc('get_windows') if row.get('pid') == pid and not row['is_dock']]
    if len(clients) != 1 or not clients[0]['is_focused']:
        raise AssertionError('the intended native fixture window did not gain JWM focus')
    if not clients[0]['is_floating']:
        ipc('toggle_floating')
    session.command('xdotool', 'windowsize', window, '1400', '1000')
    session.command('xdotool', 'windowmove', window, str(10 + index * 1450), '40')
    session.focus(app)


def wait_observer(timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            data = ipc('get_companion_desktop_state')
            if data and data.get('desktop_observer_connected'):
                return data
        except (OSError, ValueError):
            pass
        time.sleep(.1)
    raise AssertionError('default JWM observer did not connect')


result = dict(passed=False, scope=__doc__, restart_probe=args.restart or args.restart_only)
try:
    session.start_display()
    result['desktop_before_hosts'] = wait_observer()
    result['daemon_pids_before'] = daemon_pids()
    if len(result['daemon_pids_before']) != 1:
        raise AssertionError('JWM did not start exactly one coordinator')
    identity = None
    for i, (app, _) in enumerate(args.host):
        session.launch_host(i, place_window=place_default_window)
        if not session.wait_for(app, 15):
            raise AssertionError('default-enabled body did not settle on ' + app)
        current = session.journal()['possible_body']['companion_id']
        if identity is not None and identity != current:
            raise AssertionError('identity changed')
        identity = current
        session.capture('default-' + app)
    for app, _ in reversed(args.host[:-1]):
        session.focus(app)
        if not session.wait_for(app, 15):
            raise AssertionError('default return did not settle on ' + app)
        session.capture('returned-' + app)
    if args.restart or args.restart_only:
        def socket_identity():
            stat = (session.root / 'jwm-ipc.sock').stat()
            return stat.st_ino, stat.st_ctime_ns

        previous_socket = socket_identity()
        prior_body = session.journal()['possible_body']
        ipc('restart')
        deadline = time.monotonic() + 15
        while True:
            try:
                replacement = socket_identity()
                if replacement != previous_socket:
                    break
            except FileNotFoundError:
                pass
            if time.monotonic() >= deadline:
                raise AssertionError('JWM did not replace the IPC listener after restart')
            time.sleep(.05)
        result['jwm_ipc_replaced'] = True
        result['desktop_after_restart'] = wait_observer()
        if result['desktop_after_restart']['wm_instance_id'] == result['desktop_before_hosts']['wm_instance_id']:
            raise AssertionError('JWM did not publish a new instance after restart')
        result['daemon_pids_after'] = daemon_pids()
        if result['daemon_pids_before'] != result['daemon_pids_after']:
            raise AssertionError('JWM restart replaced or duplicated the coordinator')
        # Default restart may restore the normal layout with overlapping
        # windows. Separate the private fixture before attributing root pixels.
        for i, (app, _) in enumerate(args.host):
            place_default_window(i, app, session.windows[app])
        owner = args.host[0][0]
        session.focus(owner)
        if not session.wait_for(owner, 15):
            if args.trace_focus:
                session.focus_snapshot('restart-timeout')
            raise AssertionError('body did not resume after JWM restart')
        journal = session.journal()
        current = journal['possible_body']
        if (current['companion_id'] != identity or current['host_id'] != prior_body['host_id']
                or current['epoch'] <= prior_body['epoch'] or prior_body not in journal['retired_tokens']):
            raise AssertionError('JWM restart did not retire the original token and resume its native host')
        session.verify_tiling(session.capture('after-jwm-restart'))
    result.update(passed=True, companion_id=identity, settled_stops=2 * len(args.host) - 1)
except Exception as error:
    result['error'] = str(error)
    try:
        session.capture('failed-default-startup')
    except Exception:
        pass
finally:
    result.update(binary_sha256=session.binary_hashes, samples=session.samples,
                  task_canvas_fixture=args.task_canvas, task_canvas_completed=session.task_canvas_completed,
                  archive=str(session.root), ended_unix=time.time())
    report = session.root / 'default-startup-report.json'
    report.write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
    session.close()
    for pid in daemon_pids():
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
print(json.dumps(dict(passed=result['passed'], report=str(report), error=result.get('error'))))
raise SystemExit(0 if result['passed'] else 1)
