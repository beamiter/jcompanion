#!/usr/bin/env python3
"""Gracefully log out and start a fresh private X11 desktop with the same Eva profile."""
import argparse
import ast
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import time
from types import SimpleNamespace

from native_windows import NativeSession, SESSION, sha


CASE = "native.desktop_restart_connection_and_body"
CORE = Path(__file__).resolve().parents[2] / "jterm_core"


def awaiting(description, predicate, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(.1)
    raise RuntimeError(f"Timed out waiting for {description}")


def private_provider(profile):
    profile.mkdir(mode=0o700)
    credential = profile / "relogin-test-credential"
    credential.touch(mode=0o600)
    credential.write_text("private-local-check-fixture")
    config = profile / "provider.json"
    config.touch(mode=0o600)
    config.write_text(json.dumps({
        "enabled": True, "provider": "openai_responses", "model": "gpt-6-luna",
        "endpoint": "https://api.openai.com/v1/responses", "daily_budget_usd": .25,
        "structured_outputs": True, "max_output_tokens": 512,
        "timeout_ms": 5000, "max_requests_per_session": 2,
        "credential": {"source": "file", "path": str(credential)},
    }))


class Desktop(NativeSession):
    def __init__(self, args, suffix, persistent_root=None):
        super().__init__(SimpleNamespace(host=[("forge", args.forge)], daemon=args.daemon,
            wm=args.wm, shell=None, renderer="cairo", compositor="glx", screen="1700x1100",
            frame_sync=True, task_canvas=False, performance_run=True, restart_only=True))
        self.named_processes = {}
        self.env.pop("EVA_COMPANION_SOCKET", None)
        self.env.pop("EVA_COMPANION_MODE", None)
        self.env["JWM_COMPANION_DAEMON"] = str(self.binaries["jcompaniond"])
        self.env["XDG_SESSION_ID"] = f"{SESSION}-{suffix}-{self.root.name.removeprefix('eva-native-')}"
        home = persistent_root or self.root
        self.env["HOME"] = str(home / "user")
        self.env["XDG_STATE_HOME"] = str(home / "state")
        self.profile = home / "state/jcompanion-eva"
        config = self.root / "config/forge/config.toml"
        config.write_text("\n".join(line for line in config.read_text().splitlines()
                                    if not line.startswith("eva_companion_enabled")) + "\n")

    def launch(self, name, argv, **kwargs):
        process = super().launch(name, argv, **kwargs)
        self.named_processes[name] = process
        return process

    def ipc(self, command):
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(3)
            peer.connect(str(self.root / "jwm-ipc.sock"))
            key = "query" if command.startswith("get_") else "command"
            peer.sendall(json.dumps({key: command, "args": {}}).encode() + b"\n")
            with peer.makefile("rb") as reader:
                reply = json.loads(reader.readline())
        if not reply.get("success"):
            raise RuntimeError(f"Private JWM rejected {command}")
        return reply.get("data")

    def journal(self):
        try:
            return json.loads((self.profile / "residence.json").read_text())
        except FileNotFoundError:
            return None

    def coordinator_pids(self):
        return [int(path.name) for path in Path("/proc").iterdir() if path.name.isdecimal()
                and self.owns_coordinator(path)]

    def owns_coordinator(self, process):
        try:
            return ((process / "exe").readlink() == self.binaries["jcompaniond"]
                    and f"XDG_RUNTIME_DIR={self.root}".encode() in (process / "environ").read_bytes().split(b"\0"))
        except OSError:
            return False

    def observer(self):
        data = self.ipc("get_companion_desktop_state")
        return data if data.get("desktop_observer_connected") is True else None

    def connection(self):
        data = awaiting("an authenticated desktop observer", self.observer)
        pids = self.coordinator_pids()
        if len(pids) != 1:
            raise RuntimeError("JWM did not start exactly one private coordinator")
        return {"xdg_session": self.env["XDG_SESSION_ID"], "display": self.env["DISPLAY"],
                "display_pid": self.named_processes["xvfb"].pid, "jwm_pid": self.named_processes["jwm"].pid,
                "dbus_address": self.env["DBUS_SESSION_BUS_ADDRESS"], "coordinator_pid": pids[0],
                "wm_instance_id": data["wm_instance_id"], "observer_connected": True}

    def prepare_accessibility(self):
        self.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])

        def address():
            result = self.command("gdbus", "call", "--session", "--dest", "org.a11y.Bus",
                                  "--object-path", "/org/a11y/bus", "--method", "org.a11y.Bus.GetAddress",
                                  check=False)
            return ast.literal_eval(result.stdout)[0] if result.returncode == 0 else None

        self.env["AT_SPI_BUS_ADDRESS"] = awaiting("a fresh accessibility bus", address)
        self.env["GTK_A11Y"] = "atspi"

    def provider_screen(self, apply):
        command = self.command(sys.executable, "-B", str(Path(__file__).resolve()), "--provider-step",
                               str(self.host_processes["forge"].pid), "apply" if apply else "inspect",
                               check=False, timeout=45)
        if command.returncode:
            raise RuntimeError(command.stderr.strip() or "Native provider view failed")
        result = json.loads(command.stdout)
        self.capture("provider-paused" if apply else "provider-persisted")
        self.command("xdotool", "key", "Escape")
        return result

    def retire_host(self, token):
        self.focus("forge")
        window = self.windows["forge"]
        protocols = self.command("xprop", "-id", window, "WM_PROTOCOLS").stdout
        if "WM_DELETE_WINDOW" not in protocols:
            raise RuntimeError("Forge is not accepting a graceful X11 close")
        self.ipc("killclient")
        confirmation = self.command(sys.executable, "-B", str(Path(__file__).resolve()), "--close-step",
                                    str(self.host_processes["forge"].pid), str(self.profile / "residence.json"),
                                    check=False, timeout=15)
        if confirmation.returncode:
            raise RuntimeError(confirmation.stderr.strip() or "Native close confirmation failed")

        def removal_proved():
            state = self.journal()
            return state if state and state["possible_body"] is None and token in state["retired_tokens"] else None

        state = awaiting("durable native host retirement", removal_proved)
        if self.host_processes["forge"].wait(timeout=10) != 0:
            raise RuntimeError("Forge did not exit gracefully")
        if "Sent graceful close request" not in (self.root / "jwm.log").read_text():
            raise RuntimeError("JWM did not confirm a graceful window close")
        receipt = None
        for line in (self.root / "forge.log").read_text().splitlines():
            match = re.search(r"GTK presentation receipt frame=(\d+) presentation_time=(\d+) retirement=true serial=(\d+)", line)
            if (match and token["host_id"] in line and token["boot_id"] in line
                    and f'epoch: {token["epoch"]},' in line):
                frame, presented_us, serial = map(int, match.groups())
                if presented_us > 0 and serial > 0:
                    receipt = {"frame": frame, "presented_us": presented_us, "serial": serial}
        if receipt is None:
            raise RuntimeError("No native presented clearance for the old body token")
        self.windows.pop("forge")
        if self.capture("old-session-retired")["visible_body_windows"]:
            raise RuntimeError("A native body remained after retirement")
        return {"token": token, "journal_epoch": state["epoch"], "phase": state["phase"],
                "native_window_closed": True, "durably_retired": True,
                "native_receipt": receipt, "close_confirmation": confirmation.stdout.strip()}

    def stop_old_desktop(self, coordinator_pid):
        with os.fdopen(os.pidfd_open(coordinator_pid), "rb") as handle:
            if not self.owns_coordinator(Path("/proc", str(coordinator_pid))):
                raise RuntimeError("Refused to stop a process outside the old private desktop")
            self.ipc("quit")
            if self.named_processes["jwm"].wait(timeout=8) != 0:
                raise RuntimeError("The old JWM did not exit gracefully")
            poller = select.poll()
            poller.register(handle.fileno(), select.POLLIN)
            if not poller.poll(0):
                signal.pidfd_send_signal(handle.fileno(), signal.SIGTERM)
            if not poller.poll(5000):
                raise RuntimeError("The old private coordinator survived logout")


def provider_step(pid, apply):
    sys.path.insert(0, str(CORE / "crates/jterm_gtk_view/tests"))
    from native import Atspi, application_nodes, first_named, start_accessibility, wait_for

    start_accessibility()

    def act(name):
        node = wait_for(name, lambda: first_named(pid, name))
        if not Atspi.Action.do_action(node.get_action_iface(), 0):
            raise RuntimeError(f"The graphical provider control declined {name}")

    def state(prefix):
        return next((text for node in application_nodes(pid) if
                     (text := node.get_name()) and text.startswith(prefix)
                     and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)

    for name in ("Eva", "Memory and appearance", "Model, fees and connection"):
        act(name)
    if apply:
        wait_for("on-demand mode before the profile change", lambda: state("Cloud on demand ·"))
        act("Pause cloud")
    shown = wait_for("local provider configuration", lambda: state("Local companion ·"))
    act("Check credential locally")
    wait_for("the graphical local credential check", lambda: first_named(pid, "Credential available locally"))
    print(json.dumps({"displayed_summary": shown, "cloud_mode": "local", "local_credential_checked": True}))


def close_step(pid, residence):
    sys.path.insert(0, str(CORE / "crates/jterm_gtk_view/tests"))
    from native import Atspi, first_named, start_accessibility, wait_for

    start_accessibility()

    def settle():
        if json.loads(residence.read_text())["possible_body"] is None:
            return "no close confirmation required"
        if first_named(pid, "Close window with running processes?"):
            node = first_named(pid, "Close Window", Atspi.StateType.SENSITIVE)
            if node and Atspi.Action.do_action(node.get_action_iface(), 0):
                return "native close confirmation accepted"
        return None

    print(wait_for("graceful close or its native confirmation", settle))


def retain_screenshots(report_path, old, fresh):
    samples = []
    for desktop, label in ((old, "old-body-present"), (old, "provider-paused"), (old, "old-session-retired"),
                           (fresh, "new-body-present"), (fresh, "provider-persisted")):
        if desktop is None:
            continue
        sample = next((row for row in desktop.samples if row["label"] == label), None)
        if sample is None:
            continue
        output = report_path.with_name(f"{report_path.stem}-{label}.png")
        shutil.copyfile(desktop.root / sample["screenshot"], output)
        if sha(output) != sample["sha256"]:
            raise RuntimeError(f"The captured screenshot changed: {label}")
        samples.append({**sample, "screenshot": output.name})
    return samples


def probe(args):
    report = {"schema": "eva-candidate-probe/v1", "scope": "native_desktop",
              "restart_scope": "graphical_session", "cases": {}, "result": "unaccepted",
              "diagnostic": args.diagnostic, "probe_sha256": sha(Path(__file__))}
    old = Desktop(args, "before")
    fresh = None
    try:
        report["archive"] = str(old.root)
        report["binary_sha256"] = old.binary_hashes
        private_provider(old.profile)
        old.start_display()
        report["before"] = old.connection()
        old.prepare_accessibility()
        old.launch_host(0)
        if not old.wait_for("forge", 15):
            raise RuntimeError("The first native desktop did not show Eva")
        report["provider_before"] = old.provider_screen(apply=True)
        preferences = old.profile / "provider-preferences.json"
        config_sha = sha(preferences)
        if json.loads(preferences.read_text())["cloud_mode"] != "local":
            raise RuntimeError("The graphical setting was not persisted by the coordinator")
        if not old.wait_for("forge", 15):
            raise RuntimeError("Eva did not return from the provider view")
        token = old.journal()["possible_body"]
        old.capture("old-body-present")
        report["retirement"] = old.retire_host(token)
        old.stop_old_desktop(report["before"]["coordinator_pid"])
        old.close()
        if old.named_processes["xvfb"].poll() is None:
            raise RuntimeError("The old display was not stopped")
        report["old_desktop_stopped"] = True

        fresh = Desktop(args, "after", old.root)
        report["relogin_archive"] = str(fresh.root)
        if fresh.binary_hashes != old.binary_hashes:
            raise RuntimeError("The executables changed between graphical sessions")
        fresh.start_display()
        report["after"] = fresh.connection()
        for field in ("xdg_session", "display_pid", "jwm_pid", "dbus_address", "wm_instance_id", "coordinator_pid"):
            if report["after"][field] == report["before"][field]:
                raise RuntimeError(f"The new graphical session reused its old {field}")
        fresh.prepare_accessibility()
        fresh.launch_host(0)
        if not fresh.wait_for("forge", 15):
            raise RuntimeError("Eva did not reach a native surface in the new session")
        after = fresh.journal()
        new = after["possible_body"]
        if (new["companion_id"] != token["companion_id"] or new["boot_id"] == token["boot_id"]
                or new["epoch"] <= token["epoch"] or token not in after["retired_tokens"]
                or after["session_id"] != report["after"]["xdg_session"]):
            raise RuntimeError("Eva did not resume the old identity with a new native epoch")
        report["new_body"] = new
        fresh.capture("new-body-present")
        report["provider_after"] = fresh.provider_screen(apply=False)
        if sha(preferences) != config_sha:
            raise RuntimeError("The provider preference changed at relogin")
        report["provider_preferences_sha256"] = config_sha
        if args.diagnostic:
            report.update(result="diagnostic", observed_result="passed")
        else:
            report["cases"][CASE] = report["result"] = "passed"
        return 0
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError) as error:
        report.update(error=str(error), result="failed")
        return 1
    finally:
        for desktop in (fresh, old):
            if desktop is not None:
                for pid in desktop.coordinator_pids():
                    try:
                        with os.fdopen(os.pidfd_open(pid), "rb") as handle:
                            if desktop.owns_coordinator(Path("/proc", str(pid))):
                                signal.pidfd_send_signal(handle.fileno(), signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                desktop.close()
        report["samples"] = retain_screenshots(args.report, old, fresh)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--provider-step":
        provider_step(int(sys.argv[2]), sys.argv[3] == "apply")
        return 0
    if len(sys.argv) == 4 and sys.argv[1] == "--close-step":
        close_step(int(sys.argv[2]), Path(sys.argv[3]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("forge", "daemon", "wm", "report"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--diagnostic", action="store_true", help="preserve observations without a release case")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error("run in the private native fixture session")
    return probe(args)


if __name__ == "__main__":
    raise SystemExit(main())
