"""What the page's thread does from the prediction until a real page shows, on Windows.

    steps.py PROGRAM WORK-FOLDER [REPEATS]"""
import json, os, shutil, statistics, subprocess, sys, threading, time
from pathlib import Path
import ctypes
from ctypes import wintypes
from PIL import ImageChops, ImageGrab

program, work, repeats = sys.argv[1], Path(sys.argv[2]), int(sys.argv[3])
user32 = ctypes.windll.user32
user32.SetProcessDPIAware()
user32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND] + [ctypes.c_int] * 4 + [wintypes.UINT]
START, AT = "https://en.wikipedia.org/wiki/Sanderling", (605, 370)


def window_of(pid):
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(window, _):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(wintypes.HWND(window), ctypes.byref(owner))
        text = ctypes.create_unicode_buffer(300)
        user32.GetWindowTextW(wintypes.HWND(window), text, 300)
        if owner.value == pid and user32.IsWindowVisible(wintypes.HWND(window)) and "Wikipedia" in text.value:
            found.append(window)
        return True

    user32.EnumWindows(each, 0)
    return found[0] if found else None


def move(x, y):
    width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
    user32.mouse_event(0x8001, (round(x) * 65536 + width // 2) // width, (round(y) * 65536 + height // 2) // height, 0, 0)


def once(is_on, rest, is_told):
    folder = work / f"run-{time.time_ns()}"
    (folder / "Sanderling").mkdir(parents=True)
    (folder / "Sanderling" / "settings.json").write_text('{"updates": false, "whats_new": false}')
    log = folder / "log.txt"
    names = {"SANDERLING_TEST_NEXT_PAGE": "1"} if is_on else {}
    process = subprocess.Popen([program, START], stderr=log.open("w"), stdout=subprocess.DEVNULL,
        env={**os.environ, "LOCALAPPDATA": str(folder), "SANDERLING_USAGE": "0", "SANDERLING_SLOW_STEPS": str(folder / "steps.txt"), **names})
    try:
        until = time.time() + 40
        while not (window := window_of(process.pid)):
            assert time.time() < until, "no window"
            time.sleep(0.1)
        user32.SetWindowPos(window, None, 0, 0, 1280, 900, 0x0004)
        user32.SetForegroundWindow(wintypes.HWND(window))
        move(1180, 780)
        time.sleep(6)
        begun = time.time()
        while (done := (time.time() - begun) / 0.5) < 1:
            done = done ** 3 * (10 - 15 * done + 6 * done ** 2)
            move(AT[0] + 575 * (1 - done), AT[1] + 410 * (1 - done))
            time.sleep(0.008)
        move(*AT)
        time.sleep(rest)
        place = (270, 195, 700, 235)  # The heading.
        before = ImageGrab.grab(place)
        pressed = time.time()
        user32.mouse_event(2, 0, 0, 0, 0)
        time.sleep(0.09)
        user32.mouse_event(4, 0, 0, 0, 0)
        shown = None
        while time.time() < pressed + 6 and not shown:
            if ImageChops.difference(before, ImageGrab.grab(place)).getbbox():
                shown = round((time.time() - pressed) * 1000)
            time.sleep(0.01)
        ImageGrab.grab((0, 0, 1280, 900)).save(work / f"{'ready' if is_on else 'today'}-{rest}.png")
        time.sleep(1)
        lines = log.read_text(errors="replace").splitlines()
        steps = folder / "steps.txt"
        lines += steps.read_text().splitlines() if steps.exists() else []
        print("==", "prepared" if is_on else "today", "rest", rest, "shows after", shown, "ms", flush=True)
        for line in lines:
            if "next page" in line:
                print("   ", line[:160])
        if is_told:
            known = []
            for line in lines:
                if line.startswith('{"ended'):
                    step = json.loads(line)
                    end = (step["ended"] - pressed) * 1000
                    known.append((end, f'{end - step["ms"]:7.0f} ..{end:6.0f} {step["ms"]:6.0f} ms  {step["thread"]} {step["step"]}'))
            for end, text in sorted(known):
                if -1500 < end < (shown or 3000) + 600:
                    print("   ", text)
        sys.stdout.flush()
        return shown
    finally:
        process.kill()
        process.wait()
        time.sleep(0.5)


work.mkdir(parents=True, exist_ok=True)
once(False, 0.13, False)
all = {}
for turn in range(repeats):
    for is_on, rest in ((True, 0.13), (False, 0.13), (True, 2.0)):
        try:
            all.setdefault((is_on, rest), []).append(once(is_on, rest, turn == 0))
        except Exception as error:
            print("FAILED", repr(error), flush=True)
for (is_on, rest), numbers in all.items():
    known = [n for n in numbers if n]
    print("prepared" if is_on else "today", "rest", rest, "median", statistics.median(known) if known else None, numbers)
