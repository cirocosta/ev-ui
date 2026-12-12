# X11 keyboard verification for `fff903410e94bdd531cf2931acc41ba195a64377`

Both queued layout switches produced one terminal command per press. Each run stopped the app with `SIGSTOP`, confirmed it had stopped, and used XTest to press and release Right Alt+q twice. XKB switched groups between the two chords. The harness resumed the app with `SIGCONT` and checked the terminal bytes after the grid events passed through the command codec.

| Group order | Before, `9042ed2` | After, `fff9034` | Expected |
| --- | --- | --- | --- |
| US to German | `71 40` | `1b 71 40` | Alt+q, then @ |
| German to US | `1b 71 40 1b 71` | `40 1b 71` | @, then Alt+q |

The earlier US-to-German run completed two commands and returned zero, but the byte check failed. The German-to-US run produced a third command and failed the command-count assertion. See [the before and after results](regression.txt) and [the updated SDL and app events](raw-keyboard.txt). A separate [SDL2 diagnostic](native-events.txt) recorded X11 state bits for each group before SDL delivered the translated keydown.

## Other checks

- All [14 Right Alt cases](right-alt.txt) passed, including the two stopped runs, single-layout controls, modifier-only remapping and Shift combinations. The ordinary and queued a then Ctrl+C sequences both produced `61 03`. Three [48-press runs](alternate-groups.txt) produced the expected ordered results and releases on US, German and alternating layouts.
- The [keyboard probe](layouts.txt) observed four Super+C commands without stray text. Queued slash opened search and the remaining presses entered exactly `a b`.
- After a 55 ms pause in the input callback, [five event timestamps](timing.txt) were 58.837 to 58.866 ms old. These are queue ages. The probe did not measure display latency.
- The [startup probe](startup.txt) verified that an existing SDL filter survived refusal. The other three runs began and ended without a filter. Both forced OpenGL failures restored the previous native-event setting, including when it started enabled. Normal shutdown also restored it. The standalone toggle rejected all five invalid startup configurations.
- The [toggle hashes](toggle.txt) matched across minimize and restore. During restore, xdotool reported `XGetWindowProperty[_NET_ACTIVE_WINDOW] failed (code=1)`. The active-window, ownership and viewability checks passed before the next capture. Alt+F4 exited with status zero.
- [Test results](checks.txt) include 1,764 Linux passes and 18 ignored tests. The X11 runs passed 15 of those separately, including the sizing test in its own process. Three timing probes remain ignored. The macOS check passed 1,957 tests with four ignored. It excludes the visible AppKit test. Linux x86_64 cross-target Clippy passed with warnings denied.

The private aarch64 Linux guest used SDL2, Xvfb and Mesa software rendering. All input was synthetic. All 406 guest source files matched the signed Git archive byte for byte. The standalone probes used local path dependencies. [Environment details](environment.txt) include the archive and executable hashes. The logs omit local paths and process identifiers.
