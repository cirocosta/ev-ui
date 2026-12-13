"""Add a visible-age track to an ev-ui frame_pacing trace with complete feedback."""
import argparse
import gzip
import json
from pathlib import Path

def ticks(us):
    return round(us * 1000)

def annotate(raw):
    data = json.loads(raw)
    events = data["traceEvents"]
    frames = []
    shown = []
    for e in events:
        assert e["pid"] == 1 and e["tid"] in (1, 2)
        if e["name"].endswith(" dispatch"):
            a = e["args"]
            assert a["serial"] and a["presented_ns"] and not a["dropped"] and not a["skipped"]
            t = ticks(e["ts"])
            assert a["presented_ns"] >= t and a["interval_ns"] > 0
            frames.append((a["serial"], t, a["presented_ns"], a["interval_ns"]))
        elif e["name"] == "presented":
            shown.append(ticks(e["ts"]))
    assert len(frames) >= 2
    assert [f[2] for f in frames] == shown
    assert all(b > a for a, b in zip(shown, shown[1:]))
    assert all(a[0] < b[0] and a[1] < b[1] for a, b in zip(frames, frames[1:]))
    events.insert(3, dict(pid=1, tid=3, ph="M", name="thread_name", args=dict(name="Age at display (<2.1 refreshes)")))
    streak = 0
    longest = 0
    late = 0
    for (serial, t, at, tick), end in zip(frames, shown[1:]):
        age = at - t
        over = 10 * age >= 21 * tick
        streak = streak + 1 if over else 0
        longest = max(longest, streak)
        late += int(over)
        label = "Over budget" if over else "Within budget"
        events.append(dict(pid=1, tid=3, ph="X", name=label, ts=at/1000,
                           dur=(end-at)/1000, args=dict(serial=serial, age_ns=age, interval_ns=tick)))
    print(f"{late}/{len(frames)-1} intervals start over budget. Longest streak {longest}.")
    return json.dumps(data, separators=(",",":")).encode() + b"\n"

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    assert __debug__ and args.output.name.endswith(".json.gz")
    raw = args.input.read_bytes()
    if args.input.suffix == ".gz":
        raw = gzip.decompress(raw)
    result = annotate(raw)
    with args.output.open("xb") as out:
        out.write(gzip.compress(result, compresslevel=3, mtime=0))

if __name__ == "__main__":
    main()
