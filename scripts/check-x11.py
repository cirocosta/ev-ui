"""Drive the release to-do example and inspect the X server's pixels."""

import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

from PIL import ImageGrab


def run(*args):
    return subprocess.check_output(args, text=True, timeout=10).strip()


def check(app, output):
    window = run(
        "xdotool",
        "search",
        "--sync",
        "--onlyvisible",
        "--pid",
        str(app.pid),
        "--name",
        "^To-do$",
    )
    run("xdotool", "windowfocus", window, "windowmove", window, "0", "0")

    def expect(name, ready, size=(420, 300), timeout=5):
        deadline = time.monotonic() + timeout
        while True:
            if app.poll() is not None:
                raise RuntimeError(f"to-do exited with {app.returncode}")
            image = ImageGrab.grab((0, 0, *size), xdisplay=os.environ["DISPLAY"])
            if ready(image):
                image.save(output / f"{name}.png")
                print(f"{name} pixels ok")
                return
            if time.monotonic() >= deadline:
                image.save(output / "failure.png")
                raise RuntimeError(f"missing {name} pixels")
            time.sleep(0.05)

    def expect_copy(expected, size):
        deadline = time.monotonic() + 5
        while (actual := run("xclip", "-selection", "clipboard", "-o")) != expected:
            if time.monotonic() >= deadline:
                # a stale selection need not mean the edit itself changed.
                path = output / "failure.png"
                ImageGrab.grab((0, 0, *size), xdisplay=os.environ["DISPLAY"]).save(path)
                raise RuntimeError(
                    f"expected clipboard {expected!r}, got {actual!r}. See {path}"
                )
            time.sleep(0.05)

    # look for light glyphs inside each row, away from borders and focus rings.
    def ink(image, y):
        return (
            sum(image.crop((58, y, 180, y + 20)).getchannel("R").histogram()[121:]) > 50
        )

    expect("heading", lambda image: ink(image, 62) and not ink(image, 107))
    run("xdotool", "mousemove", "100", "73", "click", "1", "type", "Check ")
    subprocess.run(
        ["xclip", "-selection", "clipboard"],
        input=b"Linux clipboard",
        check=True,
        timeout=5,
        stderr=subprocess.DEVNULL,
    )
    run("xdotool", "key", "ctrl+v", "ctrl+a", "ctrl+c")
    expect_copy("Check Linux clipboard", (420, 300))
    run("xdotool", "key", "Return")
    run("xdotool", "type", "Verify rendered pixels")
    run("xdotool", "key", "Return")
    expect("tasks", lambda image: ink(image, 107) and ink(image, 145))
    run(
        "xdotool",
        "mousemove",
        "50",
        "116",
        "click",
        "1",
        "windowsize",
        window,
        "520",
        "350",
    )

    def checked(image):
        # the check mark is blue. require a row extending into the new area.
        mark = image.crop((35, 112, 45, 123))
        return (
            any(b > r + 70 for _, (r, _, b) in mark.getcolors())
            and image.getpixel((470, 155)) == image.getpixel((300, 155))
            and image.getpixel((470, 155)) != image.getpixel((470, 200))
            and ink(image, 145)
        )

    expect("checked", checked, (520, 350))

    # freeze an external selection owner. typing and drawing must continue.
    with subprocess.Popen(
        ["xclip", "-quiet", "-selection", "clipboard"],
        stdin=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as owner:
        try:
            owner.stdin.write(b"late paste")
            owner.stdin.close()
            deadline = time.monotonic() + 5
            while run("xclip", "-selection", "clipboard", "-o") != "late paste":
                if time.monotonic() >= deadline:
                    raise RuntimeError("test owner did not acquire the clipboard")
            owner.send_signal(signal.SIGSTOP)
            run("xdotool", "mousemove", "90", "72", "click", "1", "key", "ctrl+v")
            run("xdotool", "type", "Still responsive")
            run("xdotool", "key", "Return")
            expect(
                "responsive", lambda image: ink(image, 183), (520, 350), timeout=0.45
            )
            owner.send_signal(signal.SIGCONT)
            if run("xclip", "-selection", "clipboard", "-o") != "late paste":
                raise RuntimeError("paste replaced the external selection")
            run("xdotool", "type", "Fresh text")
            run("xdotool", "key", "ctrl+a", "ctrl+c")
            expect_copy("Fresh text", (520, 350))
        finally:
            owner.kill()


if __name__ == "__main__":
    # never type into the user's display or replace their clipboard.
    if sys.argv[1:] != ["--private-xvfb"]:
        os.execvp(
            "xvfb-run", ["xvfb-run", "-a", sys.executable, __file__, "--private-xvfb"]
        )
    target = Path(
        json.loads(run("cargo", "metadata", "--format-version=1", "--no-deps"))[
            "target_directory"
        ]
    )
    output = target / "x11"
    output.mkdir(exist_ok=True)
    env = dict(os.environ, LIBGL_ALWAYS_SOFTWARE="1")
    env.pop("SDL_VIDEODRIVER", None)
    with subprocess.Popen(
        [target / "release/examples/todo_list"],
        env=env,
    ) as app:
        try:
            check(app, output)
        finally:
            app.terminate()
