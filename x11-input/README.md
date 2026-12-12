# X11 verification for `9042ed29db09ac4469a8331f46ba73a5aaf5b4d5`

The release toggle and four standalone probes ran in a private aarch64 Linux guest with SDL2, Xvfb and Mesa llvmpipe. All input and text were synthetic. The 405 files in the guest source tree matched the signed Git archive byte for byte. The probes used local path dependencies and the workspace lockfile's serde version. The terminal probe passed grid events through the command codec and checked the encoded terminal bytes.

- Click, Space and Return toggled the focused control. Resizing to 480x240 kept its state. The image hashes matched across minimize and restore. Tab then Space toggled it again and Alt+F4 closed it with status 0. During restore xdotool logged a transient `XGetWindowProperty[_NET_ACTIVE_WINDOW] failed (code=1)`. The active-window, ownership and viewability checks passed before the next capture.
- Four Super+C shortcuts arrived without stray text. The queued slash opened search and the next keys produced exactly `a b`. Both ordinary and queued input produced `61 03` for a then Ctrl+C.
- All 12 Right Alt and AltGr cases produced the expected terminal bytes. Three additional series of 48 Right Alt+q presses verified US shortcuts, German @ commits, and exact alternation after each group switch.
- After a deliberate 55 ms pause in the input callback, release, text, motion, click and wheel events retained queue timestamps 64.890 to 64.921 ms old. These are queue ages. No display latency measurement was taken.
- One worker processed three 2,051-line drafts. The queue peaked at two and drained to zero. The selection `review` remained visible after resize and the probe asserted its value on exit.
- The guest's libX11 initializer calls XInitThreads. The release toggle rejected missing and non-X11 driver settings, an absent display and a simulated OpenGL 3.3 limit. The initial-thread guard also passed its unit test. Other libX11 builds may differ.
- The Linux suite passed 1,761 tests. The separate X11 run passed 15 of the 18 ignored tests. The remaining three are timing probes. The recorded macOS check passed 1,957 tests with four ignored. It excludes the visible AppKit window test.

The PNGs are unmodified window captures with metadata removed. The text files contain selected logs. Local paths and process identifiers have been removed.
