#!/usr/bin/env python3
"""Sample actual X11 frontend windows in an isolated Xvfb/DBus session.

Requires Xvfb, a window manager, dbus-daemon, xdotool, ImageMagick import and Pillow.
Five-host mode uses JWM with frame feedback and Aether through WebKitWebDriver.
Exit 0 requires visible body pixels AND successful native-host handoffs. A
missing retirement/presentation proof is a failed acceptance gate, not a skip.
Screenshots sample frames; this does not certify physical scanout, GPU timing,
Wayland, IME, audio, arbitrary frozen-frame uniqueness or performance budgets.
The default-cat mint-ink detector tolerates native opacity/color conversion but
does not classify compact text, other skins or high-contrast presentations.
Absence of a match is not proof of body absence;
review screenshots as well. A positive run is only this scoped native smoke.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import select
import shlex
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import termios
import time
from xml.sax.saxutils import escape

from PIL import Image, ImageChops

SESSION = "eva-native-test"
FAMILY = {"anvil", "forge", "ember", "frost", "aether"}


def rgb_pixels(image):
    """Iterate RGB triples in scan order on both older and newer Pillow."""
    if image.mode != "RGB":
        raise ValueError("expected an RGB image")
    # Pillow 14 removes getdata(). Use packed bytes instead of materializing
    # a tuple of all the pixel tuples for a full terminal window.
    return struct.iter_unpack("BBB", image.tobytes())


def cat_ink(color):
    r, g, b = color
    # The default outline remains mint when dimmed over the native dark canvas.
    # Blue controls, neutral text and the shell's green cursor are excluded.
    # Outline/Accent have (G-B)/(G-R) >= .2; authored Dim effects are near .1.
    # An AA/opacity margin at .15 prevents a detached cloud being another body.
    return (r >= 60 and g >= 110 and b >= 100 and g - r >= 20 and g - b >= 4
            and 20 * (g - b) >= 3 * (g - r)
            and 2 * (g - b) <= g - r)


def anvil_cat_ink(color):
    # The native GTK overlay over Anvil's blue rail has lower green-minus-blue
    # contrast after compositing. Use this only in the bottom rail crop.
    r, g, b = color
    return r >= 60 and g >= 110 and b >= 100 and g - r >= 20 and 1 <= g - b and 2 * (g - b) <= g - r


def cat_components(area):
    """Locate separated default-Cat ink groups, including within one window.

    This deliberately only classifies the fixture's mint skin. Coarse spatial
    grouping joins nearby glyphs; weak isolated controls/specks and palette Dim
    effects are excluded. Join distance and minimum ink strength stay fixed.
    It is a sampled image diagnostic, not a universal body/absence classifier.
    """
    red, green, blue = area.convert('RGB').split()
    mask = Image.new('L', area.size, 255)
    for channel, threshold in [(red, 60), (green, 110), (blue, 100),
                               (ImageChops.subtract(green, red), 20),
                               (ImageChops.subtract(green, blue), 4)]:
        mask = ImageChops.multiply(mask, channel.point([255 if v >= threshold else 0 for v in range(256)]))
    # dg >= ceil(3*dr/20). Subtract required-1 and test >0, so equality is
    # included without clipped negative differences accidentally matching.
    required_minus_one = ImageChops.subtract(green, red).point(
        [max(0, (3*v+19)//20-1) for v in range(256)])
    body_hue = ImageChops.subtract(ImageChops.subtract(green, blue), required_minus_one)
    mask = ImageChops.multiply(mask, body_hue.point([0]+[255]*255))
    # The native Frost Live badge is green (74,222,128), with 37 matching
    # pixels under the old lower-bound-only test. Keep mint outline ink while
    # rejecting that real, body-free chrome; no size/join threshold changes.
    allowed = ImageChops.subtract(green, red).point([v // 2 + 1 for v in range(256)])
    mint = ImageChops.subtract(allowed, ImageChops.subtract(green, blue))
    mask = ImageChops.multiply(mask, mint.point([0]+[255]*255))
    width, height = area.size
    cols, rows = (width + 5) // 6, (height + 5) // 6
    coarse = mask.resize((cols, rows), getattr(Image, "Resampling", Image).BOX)
    occupied = {i: value for i, value in enumerate(coarse.tobytes()) if value}
    groups = []
    while occupied:
        first, value = occupied.popitem()
        pending, points, strength = [first], [first], value
        while pending:
            cell = pending.pop()
            x, y = cell % cols, cell // cols
            for ny in range(max(0, y - 3), min(rows, y + 4)):
                for nx in range(max(0, x - 3), min(cols, x + 4)):
                    neighbor = ny * cols + nx
                    value = occupied.pop(neighbor, 0)
                    if value:
                        strength += value
                        points.append(neighbor)
                        pending.append(neighbor)
        count = strength * width * height / (cols * rows * 255)
        if count >= 60:
            xs, ys = [p % cols for p in points], [p // cols for p in points]
            groups.append(dict(ink_pixels_approx=round(count),
                               bounds=[round(min(xs) * width / cols), round(min(ys) * height / rows),
                                       round((max(xs) + 1) * width / cols), round((max(ys) + 1) * height / rows)]))
    return sorted(groups, key=lambda group: group['bounds'])


def edit_setting(text, section, key, value):
    import re
    pattern = r'(?ms)(^\[' + re.escape(section) + r'\]\s*\n)(.*?)(?=^\[|\Z)'
    match = re.search(pattern, text)
    if not match:
        raise ValueError('missing test configuration section ' + section)
    body = match.group(2)
    changed, count = re.subn(r'(?m)^' + re.escape(key) + r'\s*=.*$', key + ' = ' + value, body)
    if not count:
        raise ValueError('missing test configuration key ' + section + '.' + key)
    return text[:match.start(2)] + changed + text[match.end(2):]


def sha(path):
    # Debug hosts can approach a GiB. Bound scratch space while preserving
    # exact executable and PNG hashes across a multi-host run.
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def private_shell_ttys(shell, runtime, terminal_programs=()):
    runtime_env = b"XDG_RUNTIME_DIR=" + os.fsencode(runtime)
    programs = tuple(b"TERM_PROGRAM=" + program.encode() for program in terminal_programs)
    for proc in Path("/proc").iterdir():
        if not proc.name.isdecimal():
            continue
        try:
            if Path(os.readlink(proc / "exe")) != shell:
                continue
            environment = (proc / "environ").read_bytes().split(b"\0")
            if runtime_env not in environment or programs and not any(program in environment for program in programs):
                continue
            descriptor = proc / "fd/0"
            tty = Path(os.readlink(descriptor))
            if tty.parent == Path("/dev/pts") and tty.name.isdecimal():
                yield descriptor
        except OSError:
            continue


def ember_editor_ready(shell, runtime):
    for tty in private_shell_ttys(shell, runtime, ("ember", "ember-kitty")):
        try:
            fd = os.open(tty, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
            try:
                flags = termios.tcgetattr(fd)[3]
                if not flags & (termios.ICANON | termios.ECHO):
                    return True
            finally:
                os.close(fd)
        except (OSError, termios.error):
            continue
    return False


class NativeSession:
    def __init__(self, args):
        self.args = args
        archive = os.environ.get("EVA_NATIVE_ARCHIVE_DIR")
        directory = Path(archive).expanduser().resolve(strict=True) if archive else None
        self.root = Path(tempfile.mkdtemp(prefix="eva-native-", dir=directory))
        # Use private immutable copies: a simultaneous caller build must not
        # change the executable or the checksum halfway through acceptance.
        (self.root / "bin").mkdir(mode=0o700)
        self.binaries, self.binary_hashes = {}, {}
        for name, source in [("jcompaniond", args.daemon), *args.host,
                             *([("jwm", args.wm)] if args.wm else []),
                             *([("jsh", args.shell)] if args.shell else [])]:
            path = self.root / "bin" / name
            shutil.copyfile(source, path)
            path.chmod(0o700)
            self.binaries[name] = path
            self.binary_hashes[name] = sha(path)
        self.processes, self.logs, self.windows, self.samples = [], [], {}, []
        self.host_processes = {}
        self.window_pids = {}
        self.fixed_windows = {}
        self.aether_driver = None
        self.aether_runtime = None
        self.task_canvas_completed = False
        self.shell_programs = {}
        self.started = time.monotonic()
        self.started_unix = time.time()
        self.env = {k: v for k, v in os.environ.items() if not (
            k.startswith(("EVA_COMPANION_", "JWM_", "OPENAI_", "EMBER_", "FORGE_", "ANVIL_", "FROST_")) or k in (
                "SSH_CONNECTION", "SSH_TTY", "WAYLAND_DISPLAY", "OPENAI_API_KEY"))}
        self.env.update(XDG_SESSION_ID=SESSION, GDK_BACKEND="x11", GTK_A11Y="none",
                        GTK_USE_PORTAL="0", GIO_USE_VFS="local", GSETTINGS_BACKEND="memory",
                        GSK_RENDERER=args.renderer, SHELL="/bin/sh",
                        XDG_RUNTIME_DIR=str(self.root), EVA_COMPANION_MODE="shared",
                        EVA_COMPANION_SOCKET=str(self.root / "eva.sock"))
        for key, name in [("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"),
                          ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state")]:
            path = self.root / name
            path.mkdir(mode=0o700)
            self.env[key] = str(path)
        # Interactive shells keep history/session files outside XDG as well.
        # Give these child applications a real private home for the test.
        test_home = self.root / 'user'
        test_home.mkdir(mode=0o700)
        self.env['HOME'] = str(test_home)
        if any(name == "aether" for name, _ in args.host):
            self.env = {k: v for k, v in self.env.items() if not k.startswith("AETHER_")}
            self.env.pop("TAURI_CONFIG", None)
            self.env["PATH"] = str(self.root / "bin") + os.pathsep + self.env["PATH"]
            if getattr(args, "direct_aether", False):
                self.env.pop("TAURI_WEBVIEW_AUTOMATION", None)
            else:
                self.env["TAURI_WEBVIEW_AUTOMATION"] = "true"
            if getattr(args, "aether_welcome", False):
                self.env["AETHER_STARTUP"] = "welcome"
        self.env["JTERM_WORKSPACE_STATE_DIR"] = str(self.root / "workspace-state")
        self.env.pop('JSH_REAL_HOME', None)
        for name, _ in args.host:
            path = self.root / "config" / name
            path.mkdir(mode=0o700)
            config = 'shell = "/bin/sh"\njsh_update_check = "never"\neva_companion_enabled = true\n'
            if name in ('ember', 'frost') and args.shell:
                config = 'shell = ' + json.dumps(str(self.binaries['jsh'])) + '\njsh_update_check = "never"\neva_companion_enabled = true\n'
            self.shell_programs[name] = str(self.binaries['jsh']) if name in ('ember', 'frost') and args.shell else '/bin/sh'
            if name in ("ember", "frost"):
                config += 'restore_session = false\nascii_organism_enabled = false\n'
            config_path = path / "config.toml"
            config_path.write_text(config)
            config_path.chmod(0o600)

    def launch(self, name, argv, **kwargs):
        log = open(self.root / f"{name}.log", "wb")
        self.logs.append(log)
        process = subprocess.Popen(argv, env=self.env, stdout=log, stderr=log,
                                   start_new_session=True, **kwargs)
        self.processes.append(process)
        return process

    def command(self, *argv, check=True, timeout=5):
        return subprocess.run(argv, env=self.env, capture_output=True, text=True,
                              timeout=timeout, check=check)

    def start_display(self):
        rd, wr = os.pipe()
        try:
            self.launch("xvfb", ["Xvfb", "-displayfd", str(wr), "-screen", "0",
                                 getattr(self.args, 'screen', '3000x1200') + 'x24',
                                 "-nolisten", "tcp"], pass_fds=[wr])
        finally:
            os.close(wr)
        with os.fdopen(rd) as stream:
            # A fresh CI runner may still be compiling its XKB keymap after
            # five seconds. Keep the private displayfd reader alive for the
            # same bounded startup budget as the native window; closing it
            # early makes Xvfb fail with "Cannot write display number".
            if not select.select([stream], [], [], 30)[0]:
                raise RuntimeError("Xvfb startup deadline")
            display = stream.readline().strip()
            if not display.isdigit():
                raise RuntimeError("Xvfb did not return a display number")
            self.env["DISPLAY"] = ":" + display
        config = self.root / "bus.conf"
        config.write_text('<busconfig><type>session</type><listen>unix:path=' +
                          escape(str(self.root / "fixture-bus")) + '</listen><auth>EXTERNAL</auth>'
                          '<policy context="default"><allow send_destination="*"/>'
                          '<allow receive_sender="*"/><allow own="*"/></policy></busconfig>')
        # No activation/service directories: desktop portals and account services
        # from the real user session cannot be started by this test bus.
        log = open(self.root / "dbus.log", "wb")
        self.logs.append(log)
        bus = subprocess.Popen(["dbus-daemon", "--nofork", "--config-file=" + str(config),
                                "--print-address=1"], stdout=subprocess.PIPE, stderr=log,
                               start_new_session=True)
        self.processes.append(bus)
        if not select.select([bus.stdout], [], [], 5)[0]:
            raise RuntimeError("private DBus startup deadline")
        self.env["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().decode().strip()
        bus.stdout.close()
        if self.args.wm:
            self.env.update(JWM_COMPOSITOR="1", JWM_COMPOSITOR_API="glx",
                            JWM_X11_FRAME_SYNC="1" if self.args.frame_sync else "0",
                            LIBGL_ALWAYS_SOFTWARE="1", RUST_LOG="info,jwm::backend::x11::compositor::frame_sync=debug,eva_native_publication=debug")
            if getattr(self.args, 'restart', False) or getattr(self.args, 'restart_only', False):
                self.env['RUST_LOG'] += ',eva_native_host=debug'
            if getattr(self.args, 'performance_run', False):
                self.env['LP_NUM_THREADS'] = '2'
            (self.root / 'config' / 'jwm').mkdir(mode=0o700)
            self.command(str(self.binaries['jwm']), '--backend', 'x11rb', '--gen-config')
            configs = list((self.root / 'config' / 'jwm').glob('config_*.toml'))
            if not configs:
                raise RuntimeError('JWM did not generate its private configuration')
            for config in configs:
                text = config.read_text()
                text = edit_setting(text, 'status_bar', 'show_bar', 'false')
                if getattr(self.args, 'performance_run', False):
                    # JWM starts a separate bar even when its monitor layout
                    # hides it. Keep its independent software renderer out
                    # of paired terminal measurements on this private seat.
                    text = edit_setting(text, 'status_bar', 'name', '"/bin/false"')
                shell_enabled = 'true' if getattr(self.args, 'desktop_shell', False) else 'false'
                if '[desktop_shell]' in text:
                    text = edit_setting(text, 'desktop_shell', 'enabled', shell_enabled)
                else:
                    # Generated defaults may omit this optional section while
                    # enabling the shell through defaults/legacy migration.
                    text += '\n[desktop_shell]\nenabled = ' + shell_enabled + '\n'
                text = edit_setting(text, 'behavior', 'compositor', 'true')
                config.write_text(text)
            wm = self.launch('jwm', [str(self.binaries['jwm']), '--backend', 'x11rb'])
            deadline = time.monotonic() + 30
            while not (self.root / 'jwm-ipc.sock').exists():
                if wm.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError('JWM startup failed; inspect jwm.log')
                time.sleep(.05)
        else:
            self.launch("metacity", ["metacity", "--sm-disable", "--compositor=" + self.args.compositor])
        time.sleep(0.3)

    def launch_host(self, index, instance=None, *, place_window=None):
        frontend, _ = self.args.host[index]
        name = instance or frontend
        argv = [str(self.binaries[frontend])]
        if frontend in ("forge", "anvil"):
            argv += ["--no-restore", "--mode", "block"]
        aether = frontend == "aether"
        if aether and not getattr(self.args, "direct_aether", False):
            process, pid = self.open_aether()
        else:
            process = self.launch(name, argv)
            pid = process.pid
        self.host_processes[name] = process
        self.window_pids[name] = pid
        deadline = time.monotonic() + 30
        window = None
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"{name} exited {process.returncode}; inspect {name}.log")
            found = self.command("xdotool", "search", "--onlyvisible", "--pid",
                                 str(pid), check=False)
            if found.returncode == 0:
                for candidate in found.stdout.splitlines():
                    size = self.command("xdotool", "getwindowgeometry", "--shell", candidate)
                    values = dict(line.split("=", 1) for line in size.stdout.splitlines() if "=" in line)
                    if int(values.get("WIDTH", 0)) > 200 and int(values.get("HEIGHT", 0)) > 200:
                        window = candidate
                        break
            if window:
                break
            time.sleep(0.05)
        if window is None:
            raise RuntimeError(f"{name} did not map a window")
        self.windows[name] = window
        if place_window:
            place_window(index, name, window)
        elif getattr(self.args, "family", False):
            self.place_fixed(name, window, 20 + (index % 3) * 1300,
                             25 + (index // 3) * 880, 1250, 820)
        else:
            self.command("xdotool", "windowsize", window, "1400", "1000")
            self.command("xdotool", "windowmove", window, str(index * 1450), "0")
            self.focus(name)
        if frontend == 'ember' and self.args.task_canvas:
            # A real harmless local command builds an actual completed task
            # canvas. Its private marker verifies execution; no coordinator
            # task facts or retirement events are injected.
            marker = self.root / ('task-canvas-' + name + '-complete')
            command = "printf 'EVA_NATIVE_CANVAS_OK\\n' | tee -a " + shlex.quote(str(marker))
            self.submit_ember_shell(name, command)
            deadline = time.monotonic() + 10
            while not marker.exists():
                if process.poll() is not None or time.monotonic() >= deadline:
                    self.capture('task-canvas-not-executed')
                    raise RuntimeError('real Ember task command was not executed')
                time.sleep(.05)
            time.sleep(2)
            self.task_canvas_completed = marker.read_text() == 'EVA_NATIVE_CANVAS_OK\n'
            if not self.task_canvas_completed:
                raise RuntimeError('unexpected real Ember task result')

    def submit_ember_shell(self, name, command):
        process = self.host_processes[name]
        deadline = time.monotonic() + 20
        while not ember_editor_ready(self.binaries["jsh"], self.root):
            if process.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError('Ember fixture jsh did not enter interactive input mode')
            time.sleep(.1)
        window = self.windows[name]
        self.focus(name)
        time.sleep(.6)
        geometry = self.command('xdotool', 'getwindowgeometry', '--shell', window)
        info = dict(line.split('=', 1) for line in geometry.stdout.splitlines() if '=' in line)
        width, height = int(info['WIDTH']), int(info['HEIGHT'])
        self.command('xdotool', 'mousemove', '--window', window, str(width // 2), str(height - 80),
                     'sleep', '.18', 'mousedown', '1', 'sleep', '.09', 'mouseup', '1')
        time.sleep(.3)
        self.command('xdotool', 'type', '--clearmodifiers', '--delay', '25', '--', command, timeout=10)
        time.sleep(.4)
        # The real Block composer checks shell ownership at its submit button.
        self.command('xdotool', 'mousemove', '--window', window, str(width - 49), str(height - 28),
                     'sleep', '.18', 'mousedown', '1', 'sleep', '.09', 'mouseup', '1')

    def open_aether(self):
        fixtures = runpy.run_path(str(self.args.aether_fixtures))
        with socket.socket() as slot:
            slot.bind(("127.0.0.1", 0))
            port = slot.getsockname()[1]
        process = self.launch("aether-webdriver", ["WebKitWebDriver", "--host=127.0.0.1", f"--port={port}"])
        driver = fixtures["Driver"](port)

        def ready():
            try:
                return driver.request("GET", "/status", timeout=1).get("ready")
            except OSError:
                return False

        fixtures["wait_for"](ready, "the private WebKitWebDriver did not listen")
        self.aether_driver = driver
        # New Aether opens jsh directly in a fresh profile. The welcome
        # control is then hidden. Do not open a second session or click a
        # disabled element while the automatic pane is being attached.
        welcome = getattr(self.args, "aether_welcome", False)
        if welcome:
            driver.open(self.binaries["aether"])
            driver.click("#open-integrated")
        else:
            driver.open(self.binaries["aether"], automatic=True)
        def local_channel():
            terminal = driver.execute(fixtures["READ"])
            return terminal["writable"] and terminal["transport"] == "channel"

        fixtures["wait_for"](local_channel, "Aether's real integrated shell channel did not activate")
        self.aether_runtime = driver.execute("""
            return {
                page: location.href,
                module_entries: Array.from(document.querySelectorAll('script[type=module][src]'), entry => entry.src),
            };
        """)
        self.aether_runtime["local_shell_transport"] = "channel"
        self.aether_runtime["startup"] = "welcome" if welcome else "automatic"
        window = self.command("xdotool", "getactivewindow").stdout.strip()
        pid = int(self.command("xdotool", "getwindowpid", window).stdout)
        if Path(f"/proc/{pid}/exe").resolve() != self.binaries["aether"].resolve():
            raise RuntimeError("a different process owns Aether's focused X11 window")
        return process, pid

    def jwm_command(self, command):
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(5)
            peer.connect(str(self.root / "jwm-ipc.sock"))
            peer.sendall((json.dumps({"command": command, "args": {}}) + "\n").encode())
            with peer.makefile("rb") as reply:
                if not json.loads(reply.readline(65536))["success"]:
                    raise RuntimeError(f"JWM declined {command}")

    def focus(self, name):
        # A previous click can leave the pointer on another terminal after
        # JWM moves the new window. Match pointer and keyboard focus on the
        # actual destination, away from ongoing commands and input controls.
        if name in self.fixed_windows:
            width = self.fixed_windows[name][2]
            self.command("xdotool", "mousemove", "--window", self.windows[name], str(width // 2), "20")
        self.command("xdotool", "windowactivate", "--sync", self.windows[name])
        self.command("xdotool", "windowfocus", "--sync", self.windows[name])
        if name in self.fixed_windows:
            active = self.command("xdotool", "getactivewindow").stdout.strip()
            if int(active, 0) != int(self.windows[name], 0):
                raise AssertionError(f"private desktop did not focus {name}")

    def journal(self):
        try:
            state = json.loads((self.root / "profile" / "residence.json").read_text())
            return {k: state[k] for k in ("phase", "possible_body", "revoke_intent", "target", "retired_tokens")}
        except FileNotFoundError:
            return None

    def window_geometry(self, window):
        geometry = self.command("xdotool", "getwindowgeometry", "--shell", window)
        info = dict(line.split("=", 1) for line in geometry.stdout.splitlines() if "=" in line)
        return tuple(int(info[key]) for key in ("X", "Y", "WIDTH", "HEIGHT"))

    def capture(self, label):
        # The compositor can retain the previous scene while a new window
        # is mapped. Reject mixed geometry instead of attributing the old
        # owner's pixels to a newly tiled target.
        fixed = self.fixed_windows
        for name, expected in fixed.items():
            if self.window_geometry(self.windows[name]) != expected:
                raise AssertionError(f"{name} moved before the joint screenshot")
        path = self.root / f"{len(self.samples):03}-{label}.png"
        self.command("import", "-window", "root", str(path))
        with Image.open(path) as source:
            pixels = source.convert("RGB")
            counts, components, geometries = {}, {}, {}
            for name, window in self.windows.items():
                x, y, w, h = self.window_geometry(window)
                if name in fixed and fixed[name] != (x, y, w, h):
                    raise AssertionError(f"{name} moved during the joint screenshot")
                geometries[name] = dict(x=x, y=y, width=w, height=h)
                area = pixels.crop((x, y, x + w, y + h))
                classifier = cat_ink
                if name == "aether":
                    # Aether paints its body in the bottom GTK strip. Its
                    # WebView's mint shell tab is visually distinct from that
                    # slot and must not be classified as a second body.
                    area = area.crop((0, max(0, h - 80), min(w, 250), h))
                elif name == "anvil" and (getattr(self.args, "family", False)
                                          or getattr(self.args, "anvil_rail_palette", False)):
                    area = area.crop((0, max(0, h - 135), min(w, 500), h))
                    classifier = anvil_cat_ink
                elif name == "anvil" and getattr(self.args, "anvil_block_palette", False):
                    # Default JWM starts the certified jsh block canvas. Its
                    # low-contrast glyph sits above the right input gutter.
                    area = area.crop((max(0, w - 400), max(0, h - 420), w, max(1, h - 110)))
                    classifier = anvil_cat_ink
                counts[name] = sum(n for n, color in area.getcolors(w * h) if classifier(color))
                if getattr(self.args, 'components', False):
                    components[name] = cat_components(area)
        bodies = [name for name, count in counts.items() if count >= 20]
        sample = dict(label=label, elapsed_ms=round((time.monotonic() - self.started) * 1000, 2),
                      screenshot=path.name, sha256=sha(path), palette_pixels=counts,
                      visible_body_windows=bodies, window_geometries=geometries,
                      body_components=components, journal=self.journal())
        self.samples.append(sample)
        if len(bodies) > 1:
            raise AssertionError("sample contains body pixels in multiple native windows")
        if any(len(groups) > 1 for groups in components.values()):
            raise AssertionError('sample contains separated body ink groups inside one native window')
        return sample

    def verify_tiling(self, sample):
        width, height = (int(value) for value in self.args.screen.split("x"))
        areas = list(sample["window_geometries"].items())
        for i, (name, box) in enumerate(areas):
            x, y, w, h = (box[key] for key in ("x", "y", "width", "height"))
            if x < 0 or y < 0 or x + w > width or y + h > height:
                raise AssertionError(f"{name}'s window is clipped in the joint screenshot")
            for other, region in areas[:i]:
                if (x < region["x"] + region["width"] and region["x"] < x + w
                        and y < region["y"] + region["height"] and region["y"] < y + h):
                    raise AssertionError(f"{name} overlaps {other} in the joint screenshot")

    def wait_transfer(self, name, previous=None):
        deadline = time.monotonic() + 18
        while time.monotonic() < deadline:
            sample = self.capture("waiting-" + name)
            self.verify_tiling(sample)
            state = sample["journal"]
            token = state and state["possible_body"]
            if (token and state["phase"] == "active" and token["host_id"].startswith(name + "-")
                    and sample["visible_body_windows"] == [name]):
                if previous is not None:
                    self.verify_transfer(state, previous)
                return token
            time.sleep(.15)
        raise AssertionError(f"{name} did not acquire and visibly present the native body")

    @staticmethod
    def verify_transfer(state, previous, *, restarted=False):
        current = state["possible_body"]
        if previous not in state["retired_tokens"]:
            raise AssertionError("the previous owner has no matching retirement")
        if current["companion_id"] != previous["companion_id"]:
            raise AssertionError("the companion identity changed on transfer")
        if current["epoch"] <= previous["epoch"]:
            raise AssertionError("the residence epoch did not advance")
        if (current["boot_id"] != previous["boot_id"]) != restarted:
            raise AssertionError("the boot identity did not match the restart history")

    def run_family(self):
        self.start_display()
        advertised = self.command("xprop", "-root", "_NET_SUPPORTED").stdout
        if "_NET_WM_FRAME_TIMINGS" not in advertised:
            raise RuntimeError("JWM did not offer the X11 native frame-timing protocol")
        names = [name for name, _ in self.args.host]
        self.launch_host(0)
        if self.capture("daemon-absent")["visible_body_windows"]:
            raise AssertionError("body appeared before coordinator authority")
        self.daemon = self.launch("daemon", [str(self.binaries["jcompaniond"]), str(self.root / "profile")])
        first = self.wait_transfer(names[0])
        frozen_pid = self.window_pids[names[0]]
        os.kill(frozen_pid, signal.SIGSTOP)
        try:
            self.launch_host(1)
            freeze_blocked = False
            until = time.monotonic() + 4
            while time.monotonic() < until:
                sample = self.capture("frozen-" + names[0])
                self.verify_tiling(sample)
                state = sample["journal"]
                if state["possible_body"] != first or names[1] in sample["visible_body_windows"]:
                    raise AssertionError("replacement body granted while the original owner is stopped")
                freeze_blocked |= state["phase"] == "awaiting_removal_proof"
                time.sleep(.15)
            if not freeze_blocked:
                raise AssertionError("the coordinator never awaited removal proof from the stopped owner")
        finally:
            os.kill(frozen_pid, signal.SIGCONT)
        self.focus(names[1])
        token = self.wait_transfer(names[1], first)
        tokens = [first, token]
        for index, name in enumerate(names[2:], 2):
            self.launch_host(index)
            token = self.wait_transfer(name, token)
            tokens.append(token)
        self.focus(names[0])
        final = self.wait_transfer(names[0], token)
        if final["host_id"] != first["host_id"]:
            raise AssertionError("the return used a different original host identity")
        return dict(passed=True, visiting_order=[*names, names[0]], tokens=[*tokens, final],
                    freeze_blocked=True, presentation_protocol="_NET_WM_FRAME_TIMINGS")

    def wait_for(self, name, seconds=6):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            sample = self.capture("waiting-" + name)
            state = sample["journal"]
            token = state and state["possible_body"]
            if (token and token["host_id"].startswith(name + "-") and
                    state["phase"] == "active" and sample["visible_body_windows"] == [name]):
                return True
            time.sleep(0.15)
        return False

    def place_pair(self, index, name, window):
        self.place_fixed(name, window, 20 + index * 1450, 40, 1400, 1000)

    def place_fixed(self, name, window, x, y, width, height):
        # Keep the first owner fixed before suspending it. It cannot repaint
        # in response to the second window changing JWM's tile arrangement.
        self.focus(name)
        self.jwm_command("toggle_floating")
        self.command("xdotool", "windowsize", window, str(width), str(height))
        self.command("xdotool", "windowmove", window, str(x), str(y))
        deadline = time.monotonic() + 5
        while True:
            observed = self.window_geometry(window)
            if all(abs(a - b) <= 12 for a, b in zip(observed, (x, y, width, height))):
                self.fixed_windows[name] = observed
                self.focus(name)
                return
            if time.monotonic() >= deadline:
                raise AssertionError(f"{name} failed to settle in its reserved area: {observed}")
            time.sleep(.04)

    def run(self):
        self.start_display()
        placement = self.place_pair if self.args.wm else None
        self.launch_host(0, place_window=placement)
        time.sleep(0.3)
        if self.capture("daemon-absent")["visible_body_windows"]:
            raise AssertionError("body appeared before coordinator authority")
        self.daemon = self.launch("daemon", [str(self.binaries["jcompaniond"]), str(self.root / "profile")])
        first = self.args.host[0][0]
        ready = self.wait_for(first)
        frozen = None
        if ready and self.args.freeze_owner:
            process = self.host_processes[first]
            frozen = self.journal()['possible_body']
            os.kill(process.pid, signal.SIGSTOP)
            deadline = time.monotonic() + 2
            while True:
                status = Path(f'/proc/{process.pid}/status').read_text()
                state = next(line for line in status.splitlines() if line.startswith('State:'))
                if '\tT' in state:
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError('owner SIGSTOP was not observed')
                time.sleep(.01)
        # Capture the second real frontend even if the first's native presentation
        # acknowledgement is unavailable; that failure must not be hidden.
        self.launch_host(1, place_window=placement)
        second = self.args.host[1][0]
        freeze_blocked = False
        if frozen:
            held_from = time.monotonic()
            try:
                while time.monotonic() - held_from < 4:
                    sample = self.capture('frozen-' + first)
                    state = sample['journal']
                    if state['possible_body'] != frozen or second in sample['visible_body_windows']:
                        raise AssertionError('replacement body granted while owner is stopped')
                    freeze_blocked |= state['phase'] == 'awaiting_removal_proof'
                    time.sleep(.15)
            finally:
                os.kill(self.host_processes[first].pid, signal.SIGCONT)
            if not freeze_blocked:
                raise AssertionError('target never requested retirement of the stopped owner')
            self.focus(second)
        transferred = self.wait_for(second)
        if transferred and frozen:
            self.verify_transfer(self.samples[-1]["journal"], frozen)
        returned = False
        if transferred:
            previous = self.samples[-1]["journal"]["possible_body"]
            self.focus(first)
            returned = self.wait_for(first)
            if returned:
                self.verify_transfer(self.samples[-1]["journal"], previous)
        recovered = False
        if returned and self.args.restart_daemon:
            old_token = self.journal()['possible_body']
            self.daemon.kill()
            self.daemon.wait(3)
            self.focus(second)
            self.daemon = self.launch('daemon-restarted', [str(self.binaries['jcompaniond']), str(self.root / 'profile')])
            recovered = self.wait_for(second, 10)
            if recovered:
                self.verify_transfer(self.samples[-1]["journal"], old_token, restarted=True)
        return dict(initial_presented=ready, transferred=transferred, returned=returned,
                    freeze_blocked=freeze_blocked, recovered=recovered,
                    passed=ready and transferred and returned and
                    (not self.args.freeze_owner or freeze_blocked) and
                    (not self.args.restart_daemon or recovered))

    def close(self):
        if self.aether_driver is not None:
            try:
                self.aether_driver.close()
            except (OSError, RuntimeError):
                pass
        for process in reversed(self.processes):
            if process.poll() is None:
                try:
                    os.killpg(process.pid, signal.SIGCONT)
                    os.killpg(process.pid, signal.SIGTERM)
                    process.wait(3)
                except (ProcessLookupError, subprocess.TimeoutExpired):
                    process.kill()
                    process.wait(3)
        self.close_workspace_hosts()
        for log in self.logs:
            log.close()

    def close_workspace_hosts(self):
        # A frontend deliberately launches its workspace service in a detached
        # process group. Stop only copies of our native fixture executables,
        # running as the Workspace host for this private desktop and state.
        fixture_bin = self.root / "bin"
        runtime = f"XDG_RUNTIME_DIR={self.root}".encode()
        workspace = f"JTERM_WORKSPACE_STATE_DIR={self.root}/".encode()
        for entry in Path("/proc").iterdir():
            if not entry.name.isdecimal():
                continue
            try:
                if (entry / "exe").readlink().parent != fixture_bin:
                    continue
                fd = os.pidfd_open(int(entry.name))
                try:
                    if (entry / "exe").readlink().parent != fixture_bin:
                        continue
                    if b"--jterm-session-host" not in (entry / "cmdline").read_bytes().split(b"\0"):
                        continue
                    env = (entry / "environ").read_bytes().split(b"\0")
                    if runtime in env and any(value.startswith(workspace) for value in env):
                        signal.pidfd_send_signal(fd, signal.SIGTERM)
                finally:
                    os.close(fd)
            except OSError:
                # Process exited, or another account owns the /proc entry.
                continue


def host(value):
    try:
        name, path = value.split("=", 1)
        if name not in FAMILY:
            raise ValueError("unsupported frontend")
        return name, Path(path).resolve(strict=True)
    except (ValueError, OSError) as error:
        raise argparse.ArgumentTypeError("expected frontend=/absolute/binary: " + str(error))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--host", type=host, action="append", required=True)
    parser.add_argument("--renderer", choices=("cairo", "gl"), default="cairo")
    parser.add_argument("--compositor", choices=("none", "xrender", "xpresent"), default="xrender")
    parser.add_argument("--wm", type=Path, help="Use this JWM binary instead of Metacity")
    parser.add_argument("--frame-sync", action="store_true", help="Enable opt-in JWM native frame feedback")
    parser.add_argument("--freeze-owner", action="store_true", help="Verify stopped owner's pixels do not permit a replacement")
    parser.add_argument("--restart-daemon", action="store_true", help="Verify native retirement recovery after SIGKILL")
    parser.add_argument("--shell", type=Path, help="Snapshot this real jsh for Ember/Frost; Ember task-canvas requires it")
    parser.add_argument("--task-canvas", action="store_true", help="Run and verify a local printf task in the isolated Ember window")
    parser.add_argument("--family", action="store_true", help="run a five-host native round trip with a stopped owner")
    parser.add_argument("--appearance-trip", action="store_true",
                        help="after --family, change the skin in Aether and check a second five-host tour")
    parser.add_argument("--aether-welcome", action="store_true",
                        help="open jsh from Aether's welcome page instead of its automatic prompt")
    parser.add_argument("--aether-fixtures", type=Path, default=Path(__file__).resolve().parents[2] / "aether/scripts/test-two-local-webkit.py")
    args = parser.parse_args()
    names = {name for name, _ in args.host}
    if args.appearance_trip and not args.family:
        parser.error("--appearance-trip requires --family")
    if args.family:
        if names != FAMILY or len(args.host) != len(FAMILY) or not (args.wm and args.frame_sync and args.shell):
            parser.error("--family requires all five hosts, JWM with --frame-sync, and a real jsh --shell")
        if args.restart_daemon:
            parser.error("use the two-host mode for --restart-daemon")
        args.aether_fixtures = args.aether_fixtures.resolve(strict=True)
        args.screen = "4000x1850"
    elif len(args.host) != 2 or len(names) != 2 or "aether" in names:
        parser.error("provide two distinct native frontends for a round-trip handoff")
    if f"XDG_SESSION_ID={SESSION}".encode() not in Path("/proc/self/environ").read_bytes().split(b"\0"):
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    args.daemon = args.daemon.resolve(strict=True)
    if args.wm:
        args.wm = args.wm.resolve(strict=True)
    if args.shell:
        args.shell = args.shell.resolve(strict=True)
    if args.task_canvas and (not args.shell or not any(name == 'ember' for name, _ in args.host)):
        parser.error('--task-canvas requires --shell and an Ember host')
    if args.frame_sync and not args.wm:
        parser.error('--frame-sync requires --wm')
    session = NativeSession(args)
    result = {"passed": False}
    family_samples = None
    try:
        result = session.run_family() if args.family else session.run()
        if args.appearance_trip:
            import native_eva_appearance
            family_samples = session.samples.copy()
            native_eva_appearance.run(session, {**result, "samples": family_samples})
            result["appearance_report"] = "appearance.json"
    except Exception as error:
        result["passed"] = False
        result["error"] = str(error)
    finally:
        session.close()
        result.update(schema=2, scope=__doc__, renderer=args.renderer,
                      compositor='glx' if args.wm else args.compositor,
                      window_manager='jwm' if args.wm else 'metacity', frame_sync=args.frame_sync,
                      task_canvas_fixture=args.task_canvas,
                      task_canvas_completed=session.task_canvas_completed,
                      binary_sha256=session.binary_hashes, samples=family_samples if family_samples is not None else session.samples)
        if args.family:
            result.update(schema="eva-candidate-probe/v1", scope="native_desktop",
                          aether_runtime=session.aether_runtime,
                          cases={"native.five_hosts_unique_body_and_frozen_owner": "passed" if result["passed"] else "failed"})
        (session.root / "report.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"passed": result["passed"], "report": str(session.root / "report.json"),
                      "error": result.get("error")}))
    raise SystemExit(0 if result["passed"] else 1)
