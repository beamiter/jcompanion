#!/usr/bin/env python3
"""Time actual Aether work-card pixels on a private JWM/X11 display."""
import argparse
from dataclasses import asdict
import json
from pathlib import Path
import runpy
import subprocess

from x11_region_witness import NativeWitness, Region


CASE = 'performance.aether.click_local_feedback_p95_at_most_100ms'


def measure_click(args, driver, fixtures, resize):
    wait_for = fixtures['wait_for']
    driver.click('#open-integrated')
    wait_for(lambda: driver.execute(fixtures['READ'])['writable'], 'the real jsh pane did not activate')
    resize(360)
    resize(880)
    wait_for(lambda: driver.execute('return Math.abs(innerWidth - 880) < 18 && devicePixelRatio === 1'),
             'the native window did not settle at the selected logical size and scale')
    profile = args.output / 'profile' / 'residence.json'

    def live_body():
        state = json.loads(profile.read_text())
        return state['possible_body'] if state['phase'] == 'active' else None

    body = wait_for(live_body, 'the native Aether body was not presented before the timing journey')
    assert body['host_id'].startswith('aether-'), body
    window = int(subprocess.check_output(['xdotool', 'getactivewindow']).strip())
    pid = int(subprocess.check_output(['xdotool', 'getwindowpid', str(window)]).strip())
    process = Path('/proc') / str(pid)

    def process_start_ticks():
        assert (process / 'exe').samefile(args.binary), 'Active native window has wrong executable'
        return int((process / 'stat').read_text().rsplit(') ', 1)[1].split()[19])

    start_ticks = process_start_ticks()
    protocols = subprocess.check_output(['xprop', '-root', '_NET_SUPPORTED'], text=True)
    assert all(name in protocols for name in ('_NET_WM_FRAME_DRAWN', '_NET_WM_FRAME_TIMINGS'))

    def css_rect(selector):
        return driver.execute('''
            const control = document.querySelector(arguments[0]);
            const box = control.getBoundingClientRect();
            if (!control.getClientRects().length || box.right > innerWidth || box.bottom > innerHeight) return null;
            return [Math.ceil(box.x), Math.ceil(box.y), Math.floor(box.width) - 2, Math.floor(box.height) - 2];
        ''', [selector])

    def is_open():
        return driver.execute('''
            return document.querySelector('#eva-open').getAttribute('aria-expanded') === 'true' &&
                   !document.querySelector('#eva-card').hidden &&
                   document.querySelector('#eva-close').textContent === 'Close';
        ''')

    def dismiss():
        driver.type('#eva-message', '\ue00c')
        wait_for(lambda: not is_open(), 'Escape did not close the current work card')

    with NativeWitness() as witness:
        x, y, width, height = wait_for(lambda: css_rect('#eva-open'), 'Ask Eva is not available')
        click_at = witness.root_point(window, x + width // 2, y + height // 2)
        driver.click('#eva-open')
        wait_for(is_open, 'the preflight click did not open the exact work card')
        x, y, width, height = css_rect('#eva-close')
        region = Region(*witness.root_point(window, x, y), width, height)
        target = witness.stable_pixels(region)
        dismiss()
        witness.aim(*click_at, window)
        baseline = witness.stable_pixels(region)
        references = {name: {'screenshot': f'click-{name}.png',
                             'sha256': region.save(rgb, args.output / f'click-{name}.png')}
                      for name, rgb in [('baseline', baseline), ('target', target)]}
        samples = []
        for index in range(args.samples):
            witness.aim(*click_at, window)
            assert witness.stable_pixels(region) == baseline, 'The native closed reference changed between clicks'
            observation, pixels = witness.observe_change(region, baseline, target, witness.click)
            assert witness.focused(window), 'The click feedback came from a different focused window'
            assert is_open(), 'Observed pixels do not correspond to the expected card control'
            sample_id = f'click-{index + 1:02d}'
            screenshot = f'{sample_id}.png'
            observation.update(event_id=sample_id, screenshot=screenshot,
                               sha256=region.save(pixels, args.output / screenshot))
            samples.append(observation)
            with (args.output / 'pixel-samples.jsonl').open('a') as stream:
                stream.write(json.dumps(observation) + '\n')
            dismiss()

    assert process_start_ticks() == start_ticks, 'The verified native app process changed during sampling'
    p95 = sorted(row['elapsed_upper_bound_ns'] for row in samples)[(95 * len(samples) + 99) // 100 - 1]
    result = 'passed' if p95 <= 100_000_000 else 'failed'
    if args.diagnostic:
        result = 'observed'
    return {'result': result, 'x11_window': window, 'x11_window_pid': pid, 'x11_root': witness.root,
            'x11_window_process_start_ticks': start_ticks,
            'region': asdict(region), 'target_control': '#eva-close', 'target_visible_text': 'Close',
            'input_control': '#eva-open', 'pointer_coordinate': list(click_at),
            'references': references, 'native_samples': samples, 'p95_upper_bound_ns': p95,
            'environment': {'device_pixel_ratio': 1, 'visible_target': 'private X11 composite root'},
            'native_body_receipt': body,
            'background_native_protocols': ['_NET_WM_FRAME_DRAWN', '_NET_WM_FRAME_TIMINGS']}


def run(args):
    native = runpy.run_path(str(args.harness))['run']

    def work_card(driver, fixtures, resize, _keyboard, *, proactivity, layout_keyboard):
        assert not proactivity and layout_keyboard is None
        return measure_click(args, driver, fixtures, resize)

    native.__globals__['exercise_work_card'] = work_card
    native(args)
    raw = json.loads((args.output / 'result.json').read_text())
    hashes = {name: raw[key] for name, key in [('aether', 'binary_sha256'),
              ('jcompaniond', 'daemon_sha256'), ('jwm', 'jwm_sha256'), ('jsh', 'jsh_sha256')]}
    report = {**raw, 'schema': 'eva-candidate-probe/v1', 'scope': 'native_pixel_timing',
              'observation_semantics': 'visible_pixel_upper_bound', 'pointer_source': 'XTEST',
              'clock': 'CLOCK_MONOTONIC', 'event_kind': 'click', 'workload': {'kind': 'idle'},
              'binary_sha256': hashes, 'diagnostic': args.diagnostic,
              'cases': {} if args.diagnostic else {CASE: raw['result']}}
    with (args.output / 'cases.json').open('x') as stream:
        stream.write(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('harness', 'binary', 'daemon', 'jwm', 'jsh', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--samples', type=int, default=20)
    parser.add_argument('--diagnostic', action='store_true', help='observe the method without claiming a threshold')
    parser.set_defaults(work_card=True, work_card_layout=False, gtk_ime=False, proactivity=False,
                        work_card_handoff=False, work_card_handoff_verify=False, work_card_project=False,
                        work_card_code=False, work_card_pending_badge=False, gdk_scale=1,
                        without_frame_feedback=False, without_eva=False, peer_forge=None,
                        key_to_pixel=None, idle_sample=None)
    options = parser.parse_args()
    if not 2 <= options.samples <= 100:
        parser.error('--samples must be between 2 and 100')
    run(options)
