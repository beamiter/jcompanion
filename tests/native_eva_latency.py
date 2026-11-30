#!/usr/bin/env python3
"""Collect exact native work-card presentation measurements in private GTK/JWM X11."""
import argparse
from contextlib import ExitStack
from ctypes import CDLL, c_char_p, c_int, c_uint, c_ulong, c_void_p
from dataclasses import asdict
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import shutil
import subprocess
import sys
import time
from types import SimpleNamespace

from x11_region_witness import NativeWitness, Region


SCENARIOS = {
    "click": ("click_local_feedback_p95_at_most_100ms", "click", "idle"),
    "fact-idle": ("fact_visible_idle_p95_at_most_150ms", "local_fact", "idle"),
    "fact-compile": ("fact_visible_compile_output_p95_at_most_150ms", "local_fact", "compile_output"),
    "cancel": ("cancel_local_feedback_p95_at_most_100ms", "cancel", "idle"),
    "static": ("static_animation_submissions_zero", None, None),
    "hidden": ("hidden_animation_submissions_zero", None, None),
}
PROTOCOL = "_NET_WM_FRAME_TIMINGS"
TRACE_PREFIX = "EVA_NATIVE_LATENCY "
WORKSPACE_COMMIT_PREFIX = "JTERM_WORKSPACE_NATIVE_COMMIT "
WORKSPACE_FACT_CLOCK = "workspace_commit_return"
CORE = Path(__file__).resolve().parents[2] / "jterm_core"
JWM_FRAME = r"Frame \{ window: (\d+), generation: (\d+), counter_id: (\d+), counter: (\d+) \}"
JWM_FRAME_ID = re.compile(JWM_FRAME)
JWM_STAGE = re.compile(r"frame feedback stage=(published|sampled) monotonic_us=(\d+) revision=(\d+) frames=")
JWM_SUBMITTED = re.compile(r"frame feedback submitted " + JWM_FRAME + r" drawn=(\d+) swapped=(\d+)")


def trace_rows(log):
    rows = []
    for line in log.read_text(errors="replace").splitlines(keepends=True):
        prefix, marker, payload = line.partition(TRACE_PREFIX)
        if marker and "eva_native_latency" in prefix and line.endswith("\n"):
            rows.append(json.loads(payload))
    return rows


def match_frame(rows, metric, value, began, event, used):
    for row in rows:
        if row.get("kind") != "presentation" or row.get("metric") != metric or row.get("value") != value:
            continue
        marked, presented = row.get("marked_ns"), row.get("presented_ns")
        identity = (row.get("surface_id"), row.get("serial"))
        if (type(marked) is int and type(presented) is int and began <= marked <= presented
                and isinstance(identity[0], str) and identity[0] and type(identity[1]) is int
                and identity[1] > 0 and identity not in used):
            return {"event_id": event, "event_ns": began, "marked_ns": marked, "frame": {
                "event_id": event, "presented_ns": presented, "surface_id": identity[0],
                "serial": identity[1], "protocol": PROTOCOL}}
    return None


def compositor_timing(log, window, samples):
    stages, submissions = {}, {}
    for line in log:
        if "[jwm::backend::x11::compositor::frame_sync]" not in line:
            continue
        if match := JWM_STAGE.search(line):
            stage, micros, revision = match.groups()
            for frame in JWM_FRAME_ID.finditer(line, match.end()):
                key = tuple(map(int, frame.groups()))
                if key[0] == window:
                    revision_times = stages.setdefault(key, {}).setdefault(int(revision), {})
                    revision_times.setdefault(stage, set()).add(int(micros))
        if match := JWM_SUBMITTED.search(line):
            xid, generation, counter_id, counter, drawn, swapped = map(int, match.groups())
            if xid == window:
                submissions.setdefault(swapped * 1000, set()).add(((xid, generation, counter_id, counter), drawn))

    observations = []
    for sample in samples:
        swaps = submissions.get(sample["frame"]["presented_ns"], set())
        if len(swaps) != 1:
            continue
        (key, drawn), = swaps
        candidates = []
        for revision, times in stages.get(key, {}).items():
            if len(times.get("published", ())) != 1 or len(times.get("sampled", ())) != 1:
                continue
            published, = times["published"]
            sampled, = times["sampled"]
            if (sample["marked_ns"] <= published * 1000 <= sampled * 1000
                    <= drawn * 1000 <= sample["frame"]["presented_ns"]):
                candidates.append((sampled, published, revision))
        if not candidates:
            continue
        sampled, published, revision = max(candidates)
        observations.append({"event_id": sample["event_id"], "window": window, "revision": revision,
                             "generation": key[1], "counter_id": key[2], "counter": key[3],
                             "published_ns": published * 1000, "sampled_ns": sampled * 1000,
                             "drawn_ns": drawn * 1000, "swapped_ns": sample["frame"]["presented_ns"]})
    return observations


def collect_compositor_timing(session, window, samples):
    pid, = (child.pid for child in session.processes if child.args[0] == str(session.binaries["jwm"]))
    traces = list(Path(f"/var/tmp/jwm-logs-{os.getuid()}").glob(f"jwm_*_p{pid}_r*.log"))
    if len(traces) != 1:
        return {"pid": pid, "observations": [], "expected_samples": len(samples)}
    trace = session.root / "jwm-frame-timing.log"
    with traces[0].open(errors="replace") as source, trace.open("w") as archive:
        for line in source:
            if "frame feedback stage=" in line or "frame feedback submitted " in line:
                archive.write(line)
    with trace.open() as stream:
        observations = compositor_timing(stream, window, samples)
    return {"pid": pid, "log": trace.name, "observations": observations, "expected_samples": len(samples)}


def native_click_pixels(witness, window, pointer, target, archive):
    width, height = min(target.width - 4, 112), min(target.height - 4, 64)
    x = target.x + (target.width - width) // 2
    y = target.y + (target.height - height) // 2
    region = Region(*witness.root_point(window, x, y), width, height)
    neutral = witness.root_point(window, 40, 90)
    targets, references = {}, {}
    for name, position in (("target", neutral), ("target_hover", pointer)):
        witness.aim(*position, window)
        # Calibrate the native theme's settled pointer states outside the timed samples.
        time.sleep(.35)
        rgb = witness.stable_pixels(region)
        filename = f"click-{name}.png"
        targets[name] = rgb
        references[name] = {"screenshot": filename, "sha256": region.save(rgb, archive / filename)}
    return region, targets, {"window": window, "pointer": list(pointer), "region": asdict(region),
                              "target": "Close Eva", "references": references, "observations": []}


def window_process_birth(session, app, window, pid):
    process = Path("/proc") / str(pid)
    owner = session.command("xdotool", "getwindowpid", str(window)).stdout.strip()
    if int(owner) != pid or not (process / "exe").samefile(session.binaries[app]):
        raise RuntimeError("the native click window did not belong to the exact measured frontend")
    return int((process / "stat").read_text().rsplit(") ", 1)[1].split()[19])


def save_click_pixel_report(args, session, pixels, xid, root, pid, start, body):
    times = sorted(row["elapsed_upper_bound_ns"] for row in pixels["observations"])
    p95 = times[(95 * len(times) + 99) // 100 - 1]
    pixels["p95_upper_bound_ns"] = p95
    outcome = "passed" if p95 <= 100_000_000 else "failed"
    case = f"performance.{args.app}.{SCENARIOS['click'][0]}"
    payload = {"schema": "eva-candidate-probe/v1", "scope": "native_pixel_timing",
               "observation_semantics": "visible_pixel_upper_bound", "pointer_source": "XTEST",
               "clock": "CLOCK_MONOTONIC", "backend": "x11", "compositor": "jwm",
               "event_kind": "click", "workload": {"kind": "idle"},
               "input_control": "Eva", "target_control": "Close Eva", "target_visible_text": "Close Eva",
               "environment": {"visible_target": "private X11 composite root", "device_pixel_ratio": 1},
               "background_native_protocols": [PROTOCOL], "native_body_receipt": body,
               "x11_window": xid, "x11_window_pid": pid, "x11_root": root,
               "x11_window_process_start_ticks": start, "region": pixels["region"],
               "pointer_coordinate": pixels["pointer"], "baseline_mode": "per_sample",
               "references": pixels["references"],
               "native_samples": pixels["observations"], "p95_upper_bound_ns": p95,
               "binary_sha256": session.binary_hashes, "diagnostic": args.diagnostic,
               "cases": {} if args.diagnostic else {case: outcome}, "result": outcome}
    report = session.root / "click-pixel-report.json"
    report.write_text(json.dumps(payload, indent=2) + "\n")
    pixels["report"] = str(report)


def saved_fact(ack, expected_task, acknowledged):
    """The typed reply is read from SQLite after the Workspace host commits."""
    native = ack.get("Native", {})
    snapshot = native.get("snapshot", {})
    task = snapshot.get("task", {})
    if (task.get("id") != expected_task or task.get("status") != "created"
            or snapshot.get("saved_draft") is not True or snapshot.get("live") is not False
            or native.get("control", False) is not None):
        raise RuntimeError("The Workspace host did not confirm the exact private saved draft")
    return {"kind": "workspace_saved_native_draft", "acknowledged_ns": acknowledged,
            "task_id": task["id"], "workspace_id": snapshot["id"],
            "incarnation": snapshot["incarnation"], "sequence": snapshot["sequence"],
            "status": task["status"], "saved_draft": True, "live": False, "control": None}


def workspace_commit(log, fact, started):
    matches = []
    for line in log.read_text(errors="replace").splitlines(keepends=True):
        if line.startswith(WORKSPACE_COMMIT_PREFIX) and line.endswith("\n"):
            entry = json.loads(line.removeprefix(WORKSPACE_COMMIT_PREFIX))
            if all(entry.get(key) == fact[key] for key in ("task_id", "incarnation", "sequence")):
                matches.append(entry)
    if not matches:
        return None
    if len(matches) != 1:
        raise RuntimeError("The Workspace commit trace did not identify a unique transaction")
    entry = matches[0]
    before, after = entry.get("before_ns"), entry.get("after_ns")
    if (entry.get("clock") != "CLOCK_MONOTONIC" or type(before) is not int or type(after) is not int
            or not started <= before <= after <= fact["acknowledged_ns"]):
        raise RuntimeError("The Workspace commit trace did not fit the actual request and acknowledgement")
    return entry


def match_animation(rows, mode, minimum_ns, not_before=0):
    motions = [row for row in rows if row.get("kind") == "motion"]
    for start, end in zip(motions, motions[1:]):
        if (start.get("mode") != mode or end.get("previous") != mode or end.get("mode") == mode
                or start["at_ns"] < not_before):
            continue
        if end["at_ns"] - start["at_ns"] >= minimum_ns:
            return {"mode": mode, "counter": "eva_animation_submissions", "started_ns": start["at_ns"],
                    "ended_ns": end["at_ns"], "submissions_before": start["submissions"],
                    "submissions_after": end["submissions"]}
    return None


class NativeClick:
    def __init__(self):
        x11, xtest = CDLL("libX11.so.6"), CDLL("libXtst.so.6")
        x11.XOpenDisplay.argtypes, x11.XOpenDisplay.restype = [c_char_p], c_void_p
        x11.XCloseDisplay.argtypes = [c_void_p]
        x11.XSync.argtypes = [c_void_p, c_int]
        xtest.XTestFakeButtonEvent.argtypes = [c_void_p, c_uint, c_int, c_ulong]
        self.display = x11.XOpenDisplay(None)
        if not self.display:
            raise RuntimeError("could not open the private X11 display")
        self.close, self.sync, self.button = x11.XCloseDisplay, x11.XSync, xtest.XTestFakeButtonEvent

    def click(self):
        self.sync(self.display, 0)
        began = time.monotonic_ns()
        if not self.button(self.display, 1, 1, 0) or not self.button(self.display, 1, 0, 0):
            raise RuntimeError("XTEST refused the native button event")
        self.sync(self.display, 0)
        return began

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close(self.display)


def compile_output(directory):
    """Run real local compiler diagnostics through the invoking terminal PTY."""
    source = directory / "diagnostic.c"
    source.write_text("#warning private Eva compiler-output stress\n" * 128)
    compiler = shutil.which("cc")
    if not compiler or not os.isatty(1):
        raise RuntimeError("compiler stress requires cc and a real PTY")
    started, lines = None, 0
    deadline = time.monotonic() + 60
    while not (directory / "stop").exists() and time.monotonic() < deadline:
        run = subprocess.run([compiler, "-fsyntax-only", "-fdiagnostics-color=never", str(source)],
                             capture_output=True, check=True, timeout=4)
        count = len(run.stderr.splitlines())
        if count == 0:
            raise RuntimeError("the compiler did not emit any diagnostics")
        if started is None:
            started = time.monotonic_ns()
        sys.stdout.buffer.write(run.stderr)
        sys.stdout.buffer.flush()
        lines += count
        temporary = directory / "load.next"
        temporary.write_text(json.dumps({"kind": "compile_output", "started_ns": started,
                                         "ended_ns": time.monotonic_ns(), "output_lines": lines}))
        temporary.replace(directory / "load.json")
        time.sleep(.025)


def configure_cancel(session, samples):
    from native_eva_work_card import configure_provider
    request_log = configure_provider(session)
    profile = session.root / "profile"
    provider = profile / "provider.json"
    config = json.loads(provider.read_text())
    config.update(max_requests_per_session=samples, proactivity="quiet")
    provider.write_text(json.dumps(config))
    path = profile / "provider-fixture-responses.json"
    fixture = json.loads(path.read_text())[0]
    fixture["delay_ms"] = 3000
    path.write_text(json.dumps([fixture] * samples))
    return request_log


def run(args):
    sys.path.insert(0, str(CORE / "crates/jterm_gtk_view/tests"))
    from native import Atspi, first_named, start_accessibility, wait_for
    from native_eva_attention import prepare_draft, workspace_call
    from native_windows import NativeSession, sha

    scenario, metric, load = SCENARIOS[args.case]
    case = f"performance.{args.app}.{scenario}"
    timing = metric is not None
    session = NativeSession(SimpleNamespace(host=[(args.app, args.binary)], daemon=args.daemon,
        wm=args.wm, shell=None, renderer=args.gsk_renderer, compositor="glx", screen="1600x1100",
        frame_sync=True, task_canvas=False, performance_run=True, anvil_rail_palette=True))
    verdict = {"schema": "eva-candidate-probe/v1", "scope": "native_timing" if timing else "native_animation",
               "clock": "CLOCK_MONOTONIC", "cases": {}, "binary_sha256": session.binary_hashes,
               "archive": str(session.root), "result": "unaccepted", "diagnostic": args.diagnostic,
               "gsk_renderer_request": args.gsk_renderer}
    if args.gsk_renderer == "auto":
        session.env.pop("GSK_RENDERER")
    trace = session.root / (args.app + ".log")
    workspace_trace = session.root / "workspace.log"
    stress = None
    try:
        if timing:
            verdict.update(event_kind=metric, workload={"kind": load}, native_samples=[])
        if args.fact_clock:
            verdict["fact_clock"] = args.fact_clock
        if metric == "click":
            verdict.update(feedback_scope="checked Eva entry on the native window", card_presentations=[])
        workspace = session.root / "workspace-state"
        if metric == "local_fact":
            server = session.root / "bin/jterm-sessiond"
            shutil.copy2(args.workspace_binary, server)
            verdict["binary_sha256"]["jterm-sessiond"] = sha(server)
            with (session.root / "config" / args.app / "config.toml").open("a") as stream:
                stream.write("agent_tasks_enabled = true\n")
        request_log = configure_cancel(session, args.samples) if args.case == "cancel" else None
        if not timing:
            settings = session.root / "config/gtk-4.0/settings.ini"
            settings.parent.mkdir()
            settings.write_text("[Settings]\ngtk-enable-animations=false\n")
        session.env.pop("AT_SPI_BUS_ADDRESS", None)
        session.env.update(EVA_COMPANION_NATIVE_TRACE="1", GTK_A11Y="atspi", GDK_SCALE="1", GDK_DPI_SCALE="1")
        if args.compositor_stages:
            session.env["JWM_X11_FRAME_TIMING_TRACE"] = "1"
        session.start_display()
        wait_for("JWM native presentation protocol advertisement", lambda: PROTOCOL in session.command(
            "xprop", "-root", "_NET_SUPPORTED").stdout)
        session.launch("atspi", ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"])
        os.environ.update(DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"], DISPLAY=session.env["DISPLAY"])
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
        if metric == "local_fact":
            session.env["JTERM_WORKSPACE_NATIVE_TIMING"] = "1"
            try:
                session.launch("workspace", [str(server), "--jterm-session-host"])
            finally:
                session.env.pop("JTERM_WORKSPACE_NATIVE_TIMING")
            wait_for("private workspace socket", (workspace / "run/host.sock").exists)
        session.daemon = session.launch("daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")])
        wait_for("private daemon socket", (session.root / "eva.sock").exists)
        session.launch_host(0)
        pid = session.host_processes[args.app].pid
        wait_for("opt-in GTK latency observer", lambda: any(row.get("kind") == "ready" for row in trace_rows(trace)))
        if metric != "local_fact":
            window = session.windows[args.app]
            session.jwm_command("toggle_floating")
            session.command("xdotool", "windowsize", window, "880", "950")
            wait_for("narrow full-work-card layout", lambda: "WIDTH=880" in session.command(
                "xdotool", "getwindowgeometry", "--shell", window).stdout.splitlines())

        def visible(name, state=Atspi.StateType.SHOWING):
            return wait_for(name, lambda: first_named(pid, name, state))

        def keys(*keys):
            session.command("xdotool", "key", "--clearmodifiers", *keys)

        def enter(text):
            session.command("xdotool", "type", "--clearmodifiers", "--delay", "7", "--", text)
            keys("Return")

        with ExitStack() as cleanup:
            pointer = cleanup.enter_context(NativeClick())

            def bounds(name):
                node = visible(name)
                rect = Atspi.Component.get_extents(node.get_component_iface(), Atspi.CoordType.WINDOW)
                if rect.width <= 0 or rect.height <= 0:
                    raise RuntimeError("the native input target has no visible bounds")
                return rect

            def click(name):
                rect = bounds(name)
                session.command("xdotool", "mousemove", "--window", session.windows[args.app],
                                str(rect.x + rect.width // 2), str(rect.y + rect.height // 2))
                return pointer.click()

            visible("Eva")
            pixels = None
            if args.click_pixels:
                witness = cleanup.enter_context(NativeWitness())
                xid = int(session.windows[args.app], 0)
                process_birth = window_process_birth(session, args.app, xid, pid)

                def native_body():
                    state = session.journal()
                    token = state and state["possible_body"]
                    if (token and token["host_id"].startswith(args.app + "-") and state["phase"] == "active"):
                        return token
                    return None

                body = wait_for("native shared body presented before click measurement", native_body)
                rect = bounds("Eva")
                aim = witness.root_point(xid, rect.x + rect.width // 2, rect.y + rect.height // 2)
                witness.aim(*aim, xid)
                witness.click()
                region, targets, pixels = native_click_pixels(witness, xid, aim, bounds("Close Eva"), session.root)
                verdict["visible_pixels"] = pixels
                keys("Escape")
                wait_for("closed work card before pixel measurements", lambda: first_named(pid, "Message Eva") is None)
                witness.aim(*aim, xid)
                baseline = witness.stable_pixels(region)
                pixels["references"]["baseline"] = {
                    "screenshot": "click-baseline.png",
                    "sha256": region.save(baseline, session.root / "click-baseline.png"),
                }
            if load == "compile_output":
                stress = session.root / "compiler-load"
                stress.mkdir()
                command = shlex.join([sys.executable, "-B", str(Path(__file__).resolve()), "--compile-output", str(stress)])
                session.command("xdotool", "mousemove", "--window", session.windows[args.app], "450", "650", "click", "1")
                enter(command)
                wait_for("visible PTY compiler diagnostic output", (stress / "load.json").exists)
            if not timing:
                if not session.wait_for(args.app, 15):
                    raise RuntimeError("the initial static body did not reach the native desktop")
                def current_static():
                    modes = [row for row in trace_rows(trace) if row.get("kind") == "motion"]
                    return modes[-1] if modes and modes[-1].get("mode") == "static" else None

                boundary = wait_for("presented static Eva state", current_static)["at_ns"]
                if args.case == "static":
                    time.sleep(args.dwell_seconds)
                began = click("Eva")
                visible("Message Eva")
                wait_for("the compositor presented the open work card", lambda: match_frame(
                    trace_rows(trace), "card_opened", 1, began, "animation-dock-visibility", set()))
                if args.case == "hidden":
                    boundary = began
                    wait_for("hidden Eva state", lambda: any(row.get("mode") == "hidden" and row.get("previous") == "static"
                                                              and row["at_ns"] >= boundary for row in trace_rows(trace)))
                    time.sleep(args.dwell_seconds)
                    keys("Escape")
                    if not session.wait_for(args.app, 15):
                        raise RuntimeError("the body did not return to the native desktop after the hidden interval")
                verdict["animation_sample"] = wait_for("complete animation counter interval", lambda: match_animation(
                    trace_rows(trace), args.case, int(args.dwell_seconds * 1e9), boundary))
            used, used_cards = set(), set()
            for index in range(args.samples if timing else 0):
                value = 1
                if metric == "click":
                    if pixels is None:
                        began = click("Eva")
                    else:
                        witness.aim(*aim, xid)
                        witness.stable_pixels(region)
                        observation, rgb, closed = witness.observe_from_current(region, targets, witness.click)
                        if not witness.focused(xid):
                            raise RuntimeError("visible click feedback came from a different focused window")
                        screenshot = f"click-{index + 1:02d}.png"
                        closed_screenshot = f"click-{index + 1:02d}-closed.png"
                        observation.update(event_id=f"click-{index + 1}", screenshot=screenshot,
                                           sha256=region.save(rgb, session.root / screenshot),
                                           closed_screenshot=closed_screenshot,
                                           closed_sha256=region.save(closed, session.root / closed_screenshot))
                        pixels["observations"].append(observation)
                        began = observation["event_ns"]
                    visible("Message Eva")
                elif metric == "cancel":
                    if index == 0:
                        button = visible("Eva")
                        if not Atspi.Action.do_action(button.get_action_iface(), 0):
                            raise RuntimeError("The native Eva button did not open the cancellation fixture")
                    click("Message Eva")
                    enter(f"Private local cancellation fixture {index + 1}")
                    wait_for("fixture transport observed this turn", lambda: request_log.is_file()
                             and len(request_log.read_text().splitlines()) == index + 1)
                    visible("Stop reply", Atspi.StateType.SENSITIVE)
                    began = click("Stop reply")
                    visible("Reply stopped")
                else:
                    value = index + 1
                    _, command = prepare_draft(session, args.app, f"-latency-{value}")
                    task_id = command["SaveNativeDraft"]["draft"]["task"]["id"]
                    began = time.monotonic_ns()
                    acknowledgement = workspace_call(workspace, command)
                    fact = saved_fact(acknowledgement, task_id, time.monotonic_ns())
                    commit = workspace_commit(workspace_trace, fact, began)
                    if commit:
                        fact["host_commit"] = commit
                    elif args.fact_clock:
                        raise RuntimeError("The selected fact clock requires the exact Workspace commit trace")
                    visible(f"Eva {value}")
                sample = wait_for("correlated GTK frame received from JWM", lambda: match_frame(
                    trace_rows(trace), metric, value, began, f"{args.case}-{index + 1}", used))
                if metric == "local_fact":
                    sample["workspace_fact"] = fact
                    # Older Workspace hosts only bound the commit by the
                    # request and typed reply. Keep the entire interval too.
                    sample["durable_to_presented_lower_bound_ns"] = max(
                        0, sample["frame"]["presented_ns"] -
                        (commit["after_ns"] if commit else fact["acknowledged_ns"]))
                    sample["durable_to_presented_upper_bound_ns"] = (
                        sample["frame"]["presented_ns"] - (commit["before_ns"] if commit else sample["event_ns"]))
                    if args.fact_clock:
                        sample["fact_available_to_presented_ns"] = (
                            sample["frame"]["presented_ns"] - commit["after_ns"])
                used.add((sample["frame"]["surface_id"], sample["frame"]["serial"]))
                verdict["native_samples"].append(sample)
                if metric == "click":
                    card = wait_for("the compositor presented the full editor", lambda: match_frame(
                        trace_rows(trace), "card_opened", value, began, f"click-{index + 1}-editor", used_cards))
                    used_cards.add((card["frame"]["surface_id"], card["frame"]["serial"]))
                    if (card["frame"]["surface_id"] != sample["frame"]["surface_id"]
                            or card["frame"]["presented_ns"] < sample["frame"]["presented_ns"]):
                        raise RuntimeError("the editor did not follow the native click feedback on its window")
                    verdict["card_presentations"].append(card)
                    keys("Escape")
                    wait_for("closed work card", lambda: first_named(pid, "Message Eva") is None)
            if stress:
                end = verdict["native_samples"][-1]["frame"]["presented_ns"]
                verdict["workload"] = wait_for("compiler output continued through the last presentation",
                    lambda: (state if (state := json.loads((stress / "load.json").read_text()))["ended_ns"] >= end else None))
            if metric == "local_fact" and any(
                "host_commit" in sample["workspace_fact"] for sample in verdict["native_samples"]
            ):
                verdict["workspace_commit_trace_sha256"] = sha(workspace_trace)
            if args.compositor_stages:
                verdict["compositor_timing"] = collect_compositor_timing(
                    session, int(session.windows[args.app], 0), verdict["native_samples"])
            if pixels is not None:
                if window_process_birth(session, args.app, xid, pid) != process_birth:
                    raise RuntimeError("the exact native frontend changed during the click measurements")
                save_click_pixel_report(args, session, pixels, xid, witness.root, pid, process_birth, body)
        gate = runpy.run_path(str(CORE / "scripts/terminal-family-eva-candidate.py"))
        result = gate["native_latency_result"](scenario, verdict) if timing else gate["animation_result"](scenario, verdict)
        if result is None:
            raise RuntimeError("the collected observations failed validation")
        if args.diagnostic:
            verdict.update(result="diagnostic", observed_result=result, measured_case=case)
        elif result == "unaccepted":
            verdict.update(measured_case=case, error="The durable fact interval crossed the acceptance threshold")
        else:
            verdict["cases"][case] = verdict["result"] = result
        return 0 if result == "passed" else 1
    except (OSError, RuntimeError, KeyError, ValueError) as error:
        verdict["error"] = str(error)
        return 2
    finally:
        try:
            if stress:
                (stress / "stop").touch()
            session.close()
        finally:
            args.report.write_text(json.dumps(verdict, indent=2) + "\n")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--compile-output":
        compile_output(Path(sys.argv[2]))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=SCENARIOS, required=True)
    parser.add_argument("--gsk-renderer", choices=("cairo", "auto"), default="cairo",
                        help="GTK renderer request for the private display")
    parser.add_argument("--app", choices=("forge", "anvil"), required=True)
    for name in ("binary", "daemon", "wm", "report"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--workspace-binary", type=Path)
    parser.add_argument("--fact-clock", choices=(WORKSPACE_FACT_CLOCK,),
                        help="measure from the exact successful Workspace commit return")
    parser.add_argument("--samples", type=int, choices=range(2, 41), default=8)
    parser.add_argument("--dwell-seconds", type=float, default=8)
    parser.add_argument("--diagnostic", action="store_true", help="preserve observations without a release case result")
    parser.add_argument("--compositor-stages", action="store_true",
                        help="record optional JWM frame publication, sampling, drawing and swapping times")
    parser.add_argument("--click-pixels", action="store_true",
                        help="also time Close Eva pixels on the private composite root")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != "eva-native-test":
        parser.error("set XDG_SESSION_ID=eva-native-test")
    if args.case.startswith("fact") and args.workspace_binary is None:
        parser.error("task fact measurements require --workspace-binary")
    if args.fact_clock and not args.case.startswith("fact"):
        parser.error("--fact-clock requires a task fact case")
    if args.click_pixels and args.case != "click":
        parser.error("--click-pixels requires the click case")
    if not 1 <= args.dwell_seconds <= 60:
        parser.error("--dwell-seconds must be 1 through 60")
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
