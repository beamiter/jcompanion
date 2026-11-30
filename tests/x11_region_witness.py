"""Observe actual X11 pixels after native input on an isolated test display."""
import ctypes as c
from dataclasses import dataclass
import hashlib
import time

from PIL import Image


def bind(library, name, result, *arguments):
    function = getattr(library, name)
    function.restype, function.argtypes = result, arguments
    return function


@dataclass(frozen=True)
class Region:
    x: int
    y: int
    width: int
    height: int

    def __post_init__(self):
        if min(self.x, self.y) < 0 or not 1 <= self.width <= 128 or not 1 <= self.height <= 96:
            raise ValueError("A native witness needs a small in-view region")

    def save(self, rgb, path):
        Image.frombytes('RGB', (self.width, self.height), rgb).save(path)
        return hashlib.sha256(path.read_bytes()).hexdigest()


class NativeWitness:
    def __enter__(self):
        x11, xtest = c.CDLL('libX11.so.6'), c.CDLL('libXtst.so.6')
        display, window, integer = c.c_void_p, c.c_ulong, c.c_int
        open_display = bind(x11, 'XOpenDisplay', display, c.c_char_p)
        self.close = bind(x11, 'XCloseDisplay', integer, display)
        default_root = bind(x11, 'XDefaultRootWindow', window, display)
        self.sync = bind(x11, 'XSync', integer, display, integer)
        self.flush = bind(x11, 'XFlush', integer, display)
        self.focus = bind(x11, 'XGetInputFocus', integer, display, c.POINTER(window), c.POINTER(integer))
        self.query_tree = bind(x11, 'XQueryTree', integer, display, window, c.POINTER(window),
                               c.POINTER(window), c.POINTER(c.POINTER(window)), c.POINTER(c.c_uint))
        self.free = bind(x11, 'XFree', integer, c.c_void_p)
        self.translate = bind(x11, 'XTranslateCoordinates', integer, display, window, window,
                              integer, integer, c.POINTER(integer), c.POINTER(integer), c.POINTER(window))
        self.warp = bind(x11, 'XWarpPointer', integer, display, window, window,
                         integer, integer, c.c_uint, c.c_uint, integer, integer)
        self.button = bind(xtest, 'XTestFakeButtonEvent', integer, display, c.c_uint, integer, c.c_ulong)
        self.get_image = bind(x11, 'XGetImage', c.c_void_p, display, window, integer, integer,
                              c.c_uint, c.c_uint, window, integer)
        self.get_pixel = bind(x11, 'XGetPixel', c.c_ulong, c.c_void_p, integer, integer)
        self.destroy_image = bind(x11, 'XDestroyImage', integer, c.c_void_p)
        self.display = open_display(None)
        if not self.display:
            raise RuntimeError('X11 witness could not connect to its private display')
        self.root = default_root(self.display)
        return self

    def __exit__(self, *_):
        self.close(self.display)

    def focused(self, expected):
        focused, policy = c.c_ulong(), c.c_int()
        self.focus(self.display, c.byref(focused), c.byref(policy))
        current = focused.value
        for _ in range(16):
            if current == expected:
                return True
            if current in (0, 1, self.root):
                break
            root, parent, count = c.c_ulong(), c.c_ulong(), c.c_uint()
            children = c.POINTER(c.c_ulong)()
            found = self.query_tree(self.display, current, c.byref(root), c.byref(parent),
                                    c.byref(children), c.byref(count))
            if children:
                self.free(children)
            if not found:
                break
            current = parent.value
        return False

    def root_point(self, window, x, y):
        root_x, root_y, child = c.c_int(), c.c_int(), c.c_ulong()
        if not self.translate(self.display, window, self.root, x, y, c.byref(root_x),
                              c.byref(root_y), c.byref(child)):
            raise RuntimeError('Cannot translate the exact native window coordinates')
        return root_x.value, root_y.value

    def pixels(self, region):
        # The X11 fixtures use 24-bit TrueColor. XGetPixel handles server byte order.
        raw = self.get_image(self.display, self.root, region.x, region.y, region.width,
                             region.height, c.c_ulong(-1).value, 2)
        if not raw:
            raise RuntimeError('X11 could not sample the visible root pixels')
        try:
            rgb = bytearray()
            for y in range(region.height):
                for x in range(region.width):
                    color = self.get_pixel(raw, x, y)
                    rgb.extend(((color >> 16) & 255, (color >> 8) & 255, color & 255))
            return bytes(rgb)
        finally:
            self.destroy_image(raw)

    def stable_pixels(self, region, timeout=3):
        deadline = time.monotonic() + timeout
        previous = self.pixels(region)
        while time.monotonic() < deadline:
            time.sleep(.045)
            current = self.pixels(region)
            if current == previous:
                return current
            previous = current
        raise TimeoutError('The visible reference pixels did not stabilize')

    def aim(self, x, y, window):
        self.warp(self.display, 0, self.root, 0, 0, 0, 0, x, y)
        self.sync(self.display, 0)
        if not self.focused(window):
            raise RuntimeError('Private X11 focus moved away from the expected application')

    def click(self):
        if not self.button(self.display, 1, 1, 0) or not self.button(self.display, 1, 0, 0):
            raise RuntimeError('XTEST refused to queue the native click')
        self.flush(self.display)

    def observe_change(self, region, baseline, target, dispatch, timeout=2):
        """Dispatch an action, then time the first independently observed root pixels."""
        if self.pixels(region) != baseline:
            raise RuntimeError('The root pixels differ from the pre-input reference')
        return self._observe_change(region, baseline, {"target": target}, dispatch, timeout, 95)

    def observe_from_current(self, region, targets, dispatch, timeout=2):
        """Capture the current closed state for this action and retain it as evidence."""
        baseline = self.pixels(region)
        observation, pixels = self._observe_change(region, baseline, targets, dispatch, timeout, 100)
        return observation, pixels, baseline

    def _observe_change(self, region, baseline, targets, dispatch, timeout, required_match):
        if not targets or len(baseline) != region.width * region.height * 3:
            raise ValueError('The visible references do not fit the region')
        variants = []
        for name, target in targets.items():
            offsets = [i for i in range(0, len(baseline), 3) if baseline[i:i+3] != target[i:i+3]]
            if len(baseline) != len(target) or len(offsets) < 24:
                raise ValueError('The visible references do not distinguish the two states')
            variants.append((name, target, offsets))
        event = time.monotonic_ns()
        dispatch()
        deadline = event + round(timeout * 1e9)
        while time.monotonic_ns() < deadline:
            actual = self.pixels(region)
            observed = time.monotonic_ns()
            for name, target, offsets in variants:
                matched = sum(actual[i:i+3] == target[i:i+3] for i in offsets)
                if matched * 100 >= len(offsets) * required_match:
                    return ({'event_ns': event, 'pixel_observed_ns': observed,
                             'elapsed_upper_bound_ns': observed - event, 'changed_reference_pixels': len(offsets),
                             'matched_target_pixels': matched, 'target_ref': name}, actual)
            time.sleep(.001)
        raise TimeoutError('The actual target pixels never became visibly distinguishable')
