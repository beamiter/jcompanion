#!/usr/bin/env python3
"""Verify the same native Eva draft and PTY across two differently scaled Wayland outputs."""
import argparse
import fcntl
from html import escape
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import struct
import sys
import termios
import time
from types import SimpleNamespace

from cognition_contracts import decision, envelope
from native_windows import NativeSession, SESSION, private_shell_ttys, sha
from provider_controls import ROLES


def build_virtual_pointer(protocol, session_root):
    source = Path(__file__).with_name('native_wayland_virtual_pointer.c')
    build = session_root / 'wayland-pointer-build'
    build.mkdir(mode=0o700)
    header = build / 'pointer.h'
    implementation = build / 'pointer.c'
    output = build / 'click'
    subprocess.run(['wayland-scanner', 'client-header', str(protocol), str(header)], check=True)
    subprocess.run(['wayland-scanner', 'private-code', str(protocol), str(implementation)], check=True)
    flags = subprocess.check_output(['pkg-config', '--cflags', '--libs', 'wayland-client'], text=True).split()
    subprocess.run(['cc', '-std=c11', '-Wall', '-Wextra', '-I', str(build), str(source),
                    str(implementation), *flags, '-o', str(output)], check=True)
    return output


def run(args):
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=True)
    session = NativeSession(SimpleNamespace(
        host=[(args.host, args.binary)], daemon=args.daemon,
        wm=None, shell=args.shell,
        renderer='cairo', compositor='pixman', screen='1760x1100', frame_sync=False,
        task_canvas=False, desktop_shell=False, performance_run=True,
    ))


    def wait(label, check, seconds=8):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if value := check():
                return value
            time.sleep(.06)
        raise RuntimeError(f'{label} deadline')


    def identity(process):
        proc = Path('/proc', str(process.pid))
        ticks = (proc / 'stat').read_text().rsplit(') ', 1)[1].split()[19]
        executable = (proc / 'exe').resolve(strict=True)
        return dict(pid=process.pid, start_ticks=int(ticks), executable=str(executable),
                    executable_sha256=sha(proc / 'exe'))


    def wm(*argv):
        return json.loads(session.command(args.swaymsg, '-s', str(ipc), *argv, timeout=8).stdout)


    def control(command):
        outcomes = wm(command)
        if not all(status['success'] for status in outcomes):
            raise RuntimeError(f'Wayland compositor rejected {command!r}: {outcomes}')


    def target(node, output=None):
        if node['type'] == 'output':
            output = node['name']
        if node.get('pid') == host.pid and node.get('shell') == 'xdg_shell':
            return node, output
        for child in node.get('nodes', []) + node.get('floating_nodes', []):
            if result := target(child, output):
                return result
        return None


    def current_window():
        return target(wm('-t', 'get_tree'))


    def get_pty():
        descriptors = set(private_shell_ttys(session.binaries['jsh'], session.root))
        if len(descriptors) != 1:
            return None
        tty = Path(next(iter(descriptors))).readlink()
        stat = tty.stat()
        return dict(tty=str(tty), inode=stat.st_ino, device=stat.st_rdev)


    def pty_grid(identity):
        rows, columns = map(int, session.command('stty', '-F', identity['tty'], 'size').stdout.split())
        return [columns, rows]


    def kernel_pty_size(identity):
        fd = os.open(identity['tty'], os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
        try:
            rows, columns, pixels_x, pixels_y = struct.unpack('HHHH',
                fcntl.ioctl(fd, termios.TIOCGWINSZ, bytes(8)))
        finally:
            os.close(fd)
        return dict(columns=columns, rows=rows, physical_pixels=[pixels_x, pixels_y])


    def stable_grid(identity):
        previous = None
        repeated = 0

        def check():
            nonlocal previous, repeated
            size = pty_grid(identity)
            repeated = repeated + 1 if size == previous else 0
            previous = size
            return size if repeated >= 9 and min(size) > 0 else None

        return wait('stable kernel PTY grid', check)


    def pointer_message(expected):
        if not select.select([pointer.stdout], [], [], 5)[0] or pointer.stdout.readline().strip() != expected:
            raise RuntimeError(f'virtual pointer did not acknowledge {expected}; see pointer.log')


    def click(x, y):
        pointer.stdin.write(f'{x} {y} 3520 1100\n')
        pointer.stdin.flush()
        pointer_message('clicked')
        time.sleep(.45)


    def screenshot(label, display):
        file = output / f'{label}.png'
        session.command(args.grim, '-o', display, str(file), timeout=12)
        return dict(screenshot=file.name, sha256=sha(file))


    def received():
        if not request_log.exists():
            return []
        return [entry['input'][-2]['content'][0]['text'] for entry in (
            json.loads(line) for line in request_log.read_text().splitlines() if line)]


    profile = session.root / 'profile'
    request_log = profile / 'provider-fixture-requests.jsonl'
    draft = 'Eva retains the draft across both Wayland outputs 8062'
    report = dict(host=args.host, passed=False, binary_sha256=session.binary_hashes,
                  native_backend='Wayland', compositor='sway', moves=[], samples=[],
                  diagnostic_allow_column_change=args.diagnostic_allow_column_change,
                  error=None, expected_draft=draft, provider_inputs=[], draft_sent_after_moves=False)
    try:
        for key in ('DISPLAY', 'WAYLAND_SOCKET', 'WINIT_X11_SCALE_FACTOR', 'AT_SPI_BUS_ADDRESS'):
            session.env.pop(key, None)
        session.env.update(XDG_SESSION_TYPE='wayland', GDK_BACKEND='wayland',
            LIBGL_ALWAYS_SOFTWARE='1', LP_NUM_THREADS='2')
        bus = session.root / 'private-bus.sock'
        bus_config = session.root / 'bus.conf'
        bus_config.write_text('<busconfig><type>session</type><listen>unix:path=' + escape(str(bus))
            + '</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*"/>'
            + '<allow receive_sender="*"/><allow own="*"/></policy></busconfig>')
        session.launch('private-bus', ['dbus-daemon', '--nofork', '--config-file=' + str(bus_config)])
        wait('private D-Bus socket', bus.is_socket)
        session.env['DBUS_SESSION_BUS_ADDRESS'] = 'unix:path=' + str(bus)

        config = session.root / 'sway.conf'
        config.write_text('xwayland disable\n'
            'output HEADLESS-1 resolution 2640x1650 scale 1.5 position 0,0\n'
            'output HEADLESS-2 resolution 1760x1100 scale 1 position 1760,0\n'
            'seat seat0 fallback true\ndefault_border none\nfocus_follows_mouse no\n')
        compositor_env = dict(session.env, WLR_BACKENDS='headless', WLR_HEADLESS_OUTPUTS='2',
            WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1')
        if args.compositor_libraries is not None:
            compositor_env['LD_LIBRARY_PATH'] = str(args.compositor_libraries)
        with (session.root / 'inner-sway.log').open('wb') as log:
            compositor = subprocess.Popen([args.sway, '--unsupported-gpu', '-c', str(config)],
                env=compositor_env, stdout=log, stderr=log, start_new_session=True)
        session.processes.append(compositor)

        def socket(pattern):
            if compositor.poll() is not None:
                raise RuntimeError('private Sway exited; see inner-sway.log')
            return next((p for p in session.root.glob(pattern) if p.is_socket()), None)

        ipc = wait('Sway compositor IPC', lambda: socket('sway-ipc.*.sock'))
        display = wait('native Wayland display', lambda: socket('wayland-*'))
        session.env['WAYLAND_DISPLAY'] = display.name
        active_outputs = [row for row in wm('-t', 'get_outputs') if row['active']]
        outputs = {row['name']: row['scale'] for row in active_outputs}
        assert outputs == {'HEADLESS-1': 1.5, 'HEADLESS-2': 1.0}, outputs
        assert ipc.name.endswith(f'.{compositor.pid}.sock'), ipc.name
        source = identity(compositor)
        assert Path(source['executable']) == Path(args.sway).resolve(), source
        report['compositor_identity'] = source
        report['display'] = dict(name=display.name, ipc_socket=ipc.name, client_shell='xdg_shell')
        report['binary_sha256']['sway'] = source['executable_sha256']
        report['output_scales'] = outputs
        report['output_details'] = [{key: row[key] for key in ('name', 'scale', 'rect', 'current_mode')}
                                    for row in active_outputs]
        virtual_pointer = args.virtual_pointer or build_virtual_pointer(args.pointer_protocol, session.root)
        with (session.root / 'pointer.log').open('wb') as log:
            pointer = subprocess.Popen([str(virtual_pointer)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=log, env=session.env, text=True, start_new_session=True)
        session.processes.append(pointer)
        pointer_message('ready')

        profile.mkdir(mode=0o700)
        provider = profile / 'provider.json'
        provider.write_text(json.dumps(dict(enabled=True, provider='openai_responses',
            endpoint='https://api.openai.com/v1/responses', model='gpt-6.1-sol',
            structured_outputs=True, max_output_tokens=1024, timeout_ms=5000,
            max_requests_per_session=8, decision='v2', reasoning_effort='low',
            daily_budget_usd=.5, roles=ROLES)))
        provider.chmod(0o600)
        reply = envelope(decision(mode='reply', utterance='Private output-switch reply.',
            gesture=None, attention_ref=None, evidence_refs=[], proposal=None,
            explanation='Synthetic output-switch fixture.'))
        (profile / 'provider-fixture-responses.json').write_text(json.dumps([dict(status=200, body=reply)]))
        session.env.update(EVA_COMPANION_FIXTURE_TRANSPORT='1', EVA_COMPANION_OPENAI_API_KEY='fixture-only-no-network')
        session.daemon = session.launch('daemon', [str(session.binaries['jcompaniond']), str(profile)])
        session.env.pop('EVA_COMPANION_FIXTURE_TRANSPORT')
        session.env.pop('EVA_COMPANION_OPENAI_API_KEY')
        wait('private companion socket', (session.root / 'eva.sock').is_socket)
        host = session.launch(args.host, [str(session.binaries[args.host])], cwd=session.root / 'user')
        wait('native application Wayland surface', current_window, 14)
        report['application_identity'] = identity(host)
        report['daemon_identity'] = identity(session.daemon)
        assert report['application_identity']['executable_sha256'] == session.binary_hashes[args.host]
        assert report['daemon_identity']['executable_sha256'] == session.binary_hashes['jcompaniond']
        criteria = f'[pid={host.pid}]'
        control(f'{criteria} floating enable, move container to output HEADLESS-1, focus')
        next_resize = 0.0

        def placed(display, configure=False):
            nonlocal next_resize
            active = current_window()
            if active:
                report['last_compositor_observation'] = dict(rectangle=active[0]['rect'],
                    focused=active[0]['focused'], window_id=active[0]['id'], output=active[1])
            if active and active[1] == display and active[0]['focused']:
                rect = active[0]['rect']
                if 1560 <= rect['width'] <= 1620 and 975 <= rect['height'] <= 1025:
                    return active[0]
            if configure and time.monotonic() >= next_resize:
                control(f'{criteria} resize set width 1590 px height 1000 px')
                control(f'{criteria} move position center')
                next_resize = time.monotonic() + .5
            return None

        first = wait('approximately 1590px native window on HEADLESS-1', lambda: placed('HEADLESS-1', True))
        time.sleep(1.1)
        first = wait('stable native allocation on HEADLESS-1', lambda: placed('HEADLESS-1', True))
        tty = wait('exact foreground terminal PTY', get_pty)
        before = stable_grid(tty)
        rect = first['rect']
        click(rect['x'] + rect['width'] - 64, rect['y'] + 21)
        # Attaching a keyboard to a previously pointer-only seat can refocus
        # the native window. Do that before focusing the card's text editor.
        keyboard = session.launch('virtual-keyboard', [args.wtype, '-s', '2400',
            '-d', '28', draft, '-s', '45000'])
        keyboard_device = wait('registered private Wayland keyboard', lambda: next((
            item for item in wm('-t', 'get_inputs') if item.get('type') == 'keyboard'
        ), None), 1.6)
        report['virtual_keyboard_identifier'] = keyboard_device['identifier']
        offset = args.composer_offset_right or (327 if args.host == 'ember' else 224)
        y = args.composer_top or (409 if args.host == 'ember' else 205)
        if args.host == 'ember':
            # Give egui one displayed pass to settle the moved native pointer
            # before the editor's explicit focus click.
            click(rect['x'] + rect['width'] - offset, rect['y'] + y)
        click(rect['x'] + rect['width'] - offset, rect['y'] + y)
        time.sleep(4)
        assert keyboard.poll() is None, 'private Wayland keyboard closed before the output move'
        assert not received(), 'merely entering the draft sent a provider request'
        dock_grid = stable_grid(tty)
        initial_geometry = kernel_pty_size(tty)
        report.update(window_id=first['id'], pty=tty, before_card=before, with_card=dock_grid,
                      with_card_pty=initial_geometry)
        report['samples'].append(dict(label='initial-draft', **screenshot('initial-draft', 'HEADLESS-1')))

        for number, display in enumerate(('HEADLESS-2', 'HEADLESS-1'), start=1):
            control(f'{criteria} move container to output {display}, focus')
            active = wait(f'same Wayland allocation on {display}', lambda: placed(display))
            assert active['id'] == first['id'], 'window was replaced during output move'
            assert get_pty() == tty, 'terminal PTY was recreated during output move'
            time.sleep(.7)
            current_grid = stable_grid(tty)
            current_geometry = kernel_pty_size(tty)
            if not args.diagnostic_allow_column_change:
                assert min(current_grid[0], dock_grid[0]) >= 80, (dock_grid, current_grid)
                assert abs(current_grid[0] - dock_grid[0]) <= 1, (dock_grid, current_grid)
                if args.host == 'ember' and display == 'HEADLESS-2':
                    original_x = initial_geometry['physical_pixels'][0]
                    changed_x = current_geometry['physical_pixels'][0]
                    assert changed_x and 1.9 <= original_x / changed_x <= 2.1, (initial_geometry, current_geometry)
            if display == 'HEADLESS-1':
                assert current_grid == dock_grid, (dock_grid, current_grid)
            assert not received(), 'moving the window sent a provider request'
            label = f'move-{number}-{display.lower()}'
            picture = screenshot(label, display)
            report['moves'].append(dict(output=display, scale=outputs[display], window_id=active['id'],
               rectangle=active['rect'], same_pty=True, grid=current_grid, kernel_pty_size=current_geometry,
               requests_before_send=0, **picture))
            report['samples'].append(dict(label=label, **picture))

        # Activate the real Send button in the existing card after the round trip.
        rect = active['rect']
        send_positions = [args.send_top] if args.send_top else ([458] if args.host == 'ember' else [278, 256])
        for send_y in send_positions:
            click(rect['x'] + rect['width'] - 300, rect['y'] + send_y)
            deadline = time.monotonic() + 1.5
            while not received() and time.monotonic() < deadline:
                time.sleep(.06)
            if received():
                break
        wait('one exact provider request from the preserved draft', received)
        time.sleep(.70)
        prompts = received()
        report['provider_inputs'] = prompts
        assert prompts == [draft], prompts
        assert keyboard.poll() is None, 'private Wayland keyboard did not persist through the round trip'
        assert identity(host) == report['application_identity']
        assert identity(session.daemon) == report['daemon_identity']
        assert identity(compositor) == report['compositor_identity']
        report['draft_sent_after_moves'] = True
        report['samples'].append(dict(label='sent-after-move', **screenshot('sent-after-move', 'HEADLESS-1')))
        report['passed'] = True
    except Exception as error:
        report['error'] = str(error)
        raise
    finally:
        if 'compositor' in locals():
            report['compositor_exit_before_cleanup'] = compositor.poll()
        session.close()
        for name in (args.host, 'daemon', 'inner-sway', 'private-bus', 'pointer', 'virtual-keyboard'):
            source = session.root / f'{name}.log'
            if source.exists():
                shutil.copyfile(source, output / source.name)
        (output / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
        for binary in session.binaries.values():
            binary.unlink(missing_ok=True)


def command_path(value):
    found = shutil.which(value)
    if not found:
        raise argparse.ArgumentTypeError(f'cannot execute {value!r}')
    return str(Path(found).resolve())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', dest='host', choices=('ember', 'frost'), required=True)
    for name in ('binary', 'daemon', 'shell', 'output-dir'):
        parser.add_argument('--' + name, type=lambda name: Path(name).resolve(), required=True)
    for name in ('sway', 'swaymsg', 'grim', 'wtype'):
        parser.add_argument('--' + name, type=command_path, default=name)
    parser.add_argument('--compositor-libraries', type=lambda name: Path(name).resolve())
    pointer = parser.add_mutually_exclusive_group(required=True)
    pointer.add_argument('--virtual-pointer', type=command_path,
                         help='already built native_wayland_virtual_pointer helper')
    pointer.add_argument('--pointer-protocol', type=lambda name: Path(name).resolve(),
                         help='wlr-virtual-pointer-unstable-v1.xml (also requires cc, pkg-config, and wayland-scanner)')
    parser.add_argument('--composer-offset-right', type=int)
    parser.add_argument('--composer-top', type=int)
    parser.add_argument('--send-top', type=int)
    parser.add_argument('--diagnostic-allow-column-change', action='store_true',
                        help='diagnose a historical binary without requiring the same logical columns across outputs')
    args = parser.parse_args()
    if os.environ.get('XDG_SESSION_ID') != SESSION:
        parser.error(f'launch with XDG_SESSION_ID={SESSION}')
    run(args)


if __name__ == '__main__':
    main()
