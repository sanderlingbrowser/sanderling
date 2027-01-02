"""Checks that a maximized window finds the size again that the user had given it, also after the
browser was closed meanwhile. Removes Sanderling's data of this user: only for build machines.

    python3 packaging/macos/try_size.py PROGRAM ROUNDS"""

import ctypes
import json
import os
import shutil
import subprocess
import sys
import time

DATA = os.path.expanduser("~/Library/Application Support/Sanderling")
WANTED = (800, 560)


def ask(process, what):
    script = f'tell application "System Events" to tell (first process whose unix id is {process.pid}) to {what}'
    answer = subprocess.run(["osascript", "-e", script], capture_output=True, text=True, timeout=20)
    if answer.returncode:
        raise RuntimeError(f"{what}: {answer.stderr.strip()}")
    return answer.stdout.strip()


def numbers(process, what):
    return tuple(int(part) for part in ask(process, f"get {what} of window 1").split(","))


class Point(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


def double_click(x, y):
    system = ctypes.CDLL("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
    system.CGEventCreateMouseEvent.restype = ctypes.c_void_p
    system.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, Point, ctypes.c_uint32]
    system.CGEventSetIntegerValueField.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int64]
    system.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
    # Moved, then pressed and let go twice. The number is how many clicks in a row it is.
    for kind, count in [(5, 0), (1, 1), (2, 1), (1, 2), (2, 2)]:
        event = system.CGEventCreateMouseEvent(None, kind, Point(x, y), 0)
        system.CGEventSetIntegerValueField(event, 1, count)
        system.CGEventPost(0, event)
        time.sleep(0.05)


def by_button(process):
    ask(process, 'perform action "AXZoomWindow" of (first button of window 1 whose subrole is "AXFullScreenButton")')


def by_double_click(process):
    ask(process, "set frontmost to true")
    (x, y), (width, _) = numbers(process, "position"), numbers(process, "size")
    double_click(x + width - 60, y + 14)


def start(program):
    process = subprocess.Popen([program, "about:blank"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(60):
        time.sleep(0.5)
        try:
            numbers(process, "size")
            break
        except RuntimeError as error:
            last = error
    else:
        raise RuntimeError(f"no window: {last}")
    time.sleep(3)
    return process


def quit(process):
    script = 'tell application id "com.sanderlingbrowser.Sanderling" to quit'
    subprocess.run(["osascript", "-e", script], capture_output=True, timeout=60)
    try:
        process.wait(30)
    except subprocess.TimeoutExpired:
        process.kill()
        raise RuntimeError("did not quit")


def saved():
    with open(os.path.join(DATA, "settings.json")) as file:
        settings = json.load(file)
    return settings.get("window_size"), settings.get("is_maximized")


def is_close(one, other):
    return all(abs(a - b) <= 2 for a, b in zip(one, other))


def check(program, maximize):
    shutil.rmtree(DATA, ignore_errors=True)
    os.makedirs(DATA)
    with open(os.path.join(DATA, "settings.json"), "w") as file:
        file.write("{}")
    process = start(program)
    try:
        ask(process, "set position of window 1 to {60, 60}")
        ask(process, f"set size of window 1 to {{{WANTED[0]}, {WANTED[1]}}}")
        time.sleep(1.5)
        before = numbers(process, "size")
        maximize(process)
        time.sleep(2.5)
        large = numbers(process, "size")
        quit(process)
        kept = saved()
        process = start(program)
        again = numbers(process, "size")
        maximize(process)
        time.sleep(2.5)
        after = numbers(process, "size")
        quit(process)
        end = saved()
    finally:
        if process.poll() is None:
            process.kill()
    is_large = large[0] > before[0] + 50
    fine = is_large and is_close(again, large) and is_close(after, before) and kept[1] is True
    print(
        f"{'ok   ' if fine else 'WRONG'} {maximize.__name__}: {before}, maximized {large}, kept {kept}, "
        f"started {again}, restored {after}, kept {end}",
        flush=True,
    )
    return fine


if os.environ.get("CI") != "true":
    sys.exit("this removes Sanderling's data, so it only runs on a build machine")
all_fine = True
for _ in range(int(sys.argv[2])):
    for way in (by_button, by_double_click):
        try:
            all_fine &= check(sys.argv[1], way)
        except (RuntimeError, subprocess.TimeoutExpired) as error:
            print(f"WRONG {way.__name__}: {error}", flush=True)
            all_fine = False
sys.exit(not all_fine)
