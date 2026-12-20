"""Drive the release to-do example and inspect the X server's pixels."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time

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

    def expect(name, ready, size=(420, 300)):
        deadline = time.monotonic() + 5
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
    deadline = time.monotonic() + 5
    while run("xclip", "-selection", "clipboard", "-o") != "Check Linux clipboard":
        if time.monotonic() >= deadline:
            raise RuntimeError("clipboard round trip failed")
        time.sleep(0.05)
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
    with subprocess.Popen(
        [target / "release/examples/todo_list"],
        env=dict(os.environ, SDL_VIDEODRIVER="x11", LIBGL_ALWAYS_SOFTWARE="1"),
    ) as app:
        try:
            check(app, output)
        finally:
            app.terminate()
