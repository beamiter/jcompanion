#!/usr/bin/env python3
"""Correlate drawn Eva widgets with exact producer and JWM X11 receipts."""
import argparse
import json
from pathlib import Path
import re

TRACE = 'EVA_NATIVE_LATENCY '
PRODUCED = re.compile(r'producer frame published window=(\d+) counter=(\d+) pass=(\d+)')
ACCEPTED = re.compile(r'compositor scene receipt accepted counter=(\d+) pass=(\d+)')
SCENE = re.compile(r'frame feedback submitted Frame \{ window: (\d+), generation: \d+, '
                   r'counter_id: \d+, counter: (\d+) \} drawn=(\d+) swapped=(\d+)')


def correlate(host_log, jwm_log, window):
    production = {}
    accepted = set()
    pending = []
    for line in host_log:
        if 'eva_native_publication' in line:
            if match := PRODUCED.search(line):
                visible_window, counter, serial = map(int, match.groups())
                if visible_window == window and serial > 0 and counter > 0 and counter % 2 == 0:
                    production.setdefault(serial, set()).add(counter)
            elif match := ACCEPTED.search(line):
                accepted.add(tuple(map(int, match.groups())))
        if 'eva_native_latency' in line and TRACE in line:
            event = json.loads(line.partition(TRACE)[2])
            if event.get('kind') in {'widget_frame', 'motion'}:
                pending.append(event)

    scenes = {}
    for line in jwm_log:
        if match := SCENE.search(line):
            visible_window, counter, drawn, swapped = map(int, match.groups())
            if visible_window == window and drawn > 0 and swapped > drawn:
                scenes.setdefault(counter, set()).add((drawn, swapped))

    observed = []
    used = set()
    for event in pending:
        serial = event.get('pass')
        counters = production.get(serial, set())
        if len(counters) != 1:
            continue
        counter, = counters
        timings = scenes.get(counter, set())
        if (counter, serial) not in accepted or len(timings) != 1:
            continue
        (_, swapped), = timings
        key = (serial, event['kind'], event.get('metric'))
        if key in used:
            continue
        presented_ns = swapped * 1000
        proof = dict(serial=serial, window=window, counter=counter,
                     surface_id=f'x11:{window:#x}', protocol='_NET_WM_FRAME_TIMINGS')
        if event['kind'] == 'widget_frame':
            marked = event.get('marked_ns')
            if type(marked) is not int or not 0 < marked <= presented_ns:
                continue
            observed.append(dict(kind='presentation', metric=event['metric'], value=event['value'],
                                 marked_ns=marked, presented_ns=presented_ns, **proof))
        else:
            observed.append(dict(kind='motion', previous=event['previous'], mode=event['mode'],
                                 submissions=event['submissions'], at_ns=presented_ns, **proof))
        used.add(key)
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host-log', type=Path, required=True)
    parser.add_argument('--jwm-log', type=Path, required=True)
    parser.add_argument('--window', type=lambda value: int(value, 0), required=True)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    with args.host_log.open(errors='replace') as host, args.jwm_log.open(errors='replace') as jwm:
        observations = correlate(host, jwm, args.window)
    report = dict(scope='joined X11 producer publication and owner-verified JWM scene feedback',
                  window=args.window, observations=observations)
    args.report.write_text(json.dumps(report, indent=2) + '\n')
    return 0 if observations else 1


if __name__ == '__main__':
    raise SystemExit(main())
