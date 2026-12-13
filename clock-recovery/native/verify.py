"""Validate only existing private output from the c417c6d8 probe. No UI APIs."""
from __future__ import annotations

import argparse
import json
import struct
import zlib
from pathlib import Path

SHA = "c417c6d80fb8420b5ef183c1dfaca3a08c25fcc5"
PHASES = ("Primary", "Viewport", "Marked", "Cleared")
KINDS = ("Immediate", "Clock", "Immediate", "Clock")
BACKGROUND = "137961"
SMALL, PRIME, INITIAL = [280, 180], [360, 220], [380, 240]
MS = 1_000_000
PNG = b"\x89PNG\r\n\x1a\n"


class Rejected(ValueError):
    pass


def require(condition, reason):
    if not condition:
        raise Rejected(reason)


def positive(value):
    return type(value) is int and 0 < value < 2**64


def unique(keys):
    obj = dict(keys)
    require(len(obj) == len(keys), "duplicate JSON key")
    return obj


def regular(path, limit):
    require(
        not path.is_symlink() and path.is_file() and 0 < path.stat().st_size <= limit,
        f"missing or oversized {path.name}",
    )
    return path.read_bytes()


def decode(path, frame):
    data = regular(path, 4 << 20)
    require(data.startswith(PNG), "wrong PNG signature")
    width, height = frame["pixels"]
    text = {}
    compressed = bytearray()
    pos = len(PNG)
    chunks = []
    while pos < len(data):
        require(pos + 12 <= len(data), "truncated PNG header")
        n, kind = struct.unpack_from(">I4s", data, pos)
        end = pos + 12 + n
        require(end <= len(data), "truncated PNG chunk")
        chunk = data[pos + 8 : end - 4]
        crc = struct.unpack_from(">I", data, end - 4)[0]
        require(crc == zlib.crc32(kind + chunk), "wrong PNG checksum")
        if kind == b"IHDR":
            require(
                not chunks and chunk == struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0),
                "wrong viewport dimensions or PNG format",
            )
        elif kind == b"tEXt":
            key, sep, value = chunk.partition(b"\0")
            require(sep and key not in text, "malformed PNG metadata")
            text[key] = value
        elif kind == b"IDAT":
            compressed.extend(chunk)
        elif kind == b"IEND":
            require(not chunk and end == len(data), "data after PNG end")
        else:
            raise Rejected("unexpected PNG chunk")
        chunks.append(kind)
        pos = end
    require(
        chunks and chunks[0] == b"IHDR" and chunks[-1] == b"IEND" and compressed,
        "incomplete PNG",
    )
    expected = {"commit": SHA, **{k: frame[k] for k in ("phase", "serial", "presented_ns")}}
    require(
        text == {key.encode(): str(val).encode() for key, val in expected.items()},
        "PNG metadata does not match presented frame",
    )
    stride = 4 * width + 1
    size = stride * height
    inflater = zlib.decompressobj()
    raw = inflater.decompress(compressed, size + 1)
    require(
        len(raw) == size and inflater.eof and not inflater.unused_data and not inflater.unconsumed_tail,
        "invalid PNG data length",
    )
    require(not any(raw[::stride]), "unexpected PNG filter")
    return [raw[i + 1 : i + stride] for i in range(0, size, stride)]


def check_image(rows, frame):
    width, height = frame["pixels"]
    scale = frame["scale"]

    def color(x, y, expected, region):
        actual = rows[y][4 * x : 4 * x + 4]
        target = bytes.fromhex(expected + "ff")
        require(
            max(abs(a - b) for a, b in zip(actual, target, strict=True)) <= 2,
            f"{frame['phase']} stale {region} at ({x},{y})",
        )

    for inset in (1, 8 * scale, 14 * scale):
        right, bottom = width - 1 - inset, height - 1 - inset
        color(inset, inset, "d6553e", "top left")
        color(right, inset, "14a181", "top right")
        color(inset, bottom, "ecbd32", "bottom left")
        color(right, bottom, "5b5bcb", "bottom right")
        color(width // 2, inset, "112233", "top gap")
        color(width // 2, bottom, "112233", "bottom gap")
        color(inset, height // 2, BACKGROUND, "background")
        color(right, height // 2, BACKGROUND, "background")
    color(width // 2, height // 2, BACKGROUND, "background")
    color(width - 20 * scale, 32 * scale, "ffffff", "field")
    # keep all decoration and the entire background outside the field static
    roi = [row[16 * scale : 640 * scale : 4] for row in rows[18 * scale : 54 * scale]]
    ink = sum(sum(p < 150 for p in row) for row in roi)
    require(75 * scale**2 < ink < 1800 * scale**2, "empty or obscured text")
    return roi


def check_underline(fields, scale):
    _, plain, marked, clear = fields
    changed = sum(
        abs(a - b) > 12 for a, b in zip(b"".join(plain), b"".join(clear), strict=True)
    )
    require(changed <= 6 * scale**2, "field did not return to the plain viewport")
    longest = 0
    changed_rows = []
    for y in range(len(marked)):
        run = 0
        for a, b in zip(marked[y], clear[y], strict=True):
            if abs(a - b) > 12:
                changed_rows.append(y)
            run = run + 1 if a < 175 and b > 230 else 0
            longest = max(run, longest)
    require(longest >= 20 * scale, "no disappearing composition underline")
    require(
        changed_rows[0] >= 10 * scale and changed_rows[-1] - changed_rows[0] < 3 * scale,
        "unexpected changes beyond the underline",
    )
    return longest


def outside_field(rows, scale):
    return b"".join(
        row[:16 * scale] + row[640 * scale:] if 18 * scale <= y < 54 * scale else row
        for y, row in enumerate(rows)
    )


def geometry(obj, scale, size, capacity):
    require(
        obj["scale"] == scale and type(obj["scale"]) is int and obj["size"] == size,
        f"{obj['phase']} wrong viewport or scale",
    )
    require(obj["pool"] == [n * scale for n in capacity], f"{obj['phase']} wrong pool")
    require(obj["guard"] is True and obj["visible"] is True, "focus or visibility lost")


def check_report(report):
    require(report["commit"] == SHA, "wrong commit")
    require(report["window"] == "inactive accessory", "unexpected window policy")
    readback = report["readback"]
    require(type(readback) is bool, "missing readback mode")
    frames = report["frames"]
    require([f["phase"] for f in frames] == list(PHASES), "unexpected or missing frame")
    obs = report["observations"]
    require(
        [o["phase"] for o in obs] == ["warm", "before_trim", "settled", "end"],
        "missing idle observation",
    )
    events = report["events"]
    require(
        [e["event"] for e in events] == ["prime", "resized", "shrink", "resized", "mark", "compose"],
        "unexpected input or missing native event",
    )
    prime, big, shrink, small, mark, compose = events
    require(big["size"] == PRIME and small["size"] == SMALL, "wrong native resize")
    require(all(positive(e["at_ns"]) for e in events), "missing native event time")
    warm, before, settled, end = obs
    scale = warm["scale"]
    require(type(scale) is int and scale in (1, 2), "unsupported scale")
    last = warm["serial"]
    shown = warm["presented_ns"]
    require(positive(last) and positive(shown), "invalid warm receipt")
    for i, f in enumerate(frames):
        phase = f["phase"]
        size = PRIME if i == 0 else SMALL
        geometry(f, scale, size, PRIME if i < 2 else SMALL)
        require(
            f["pixels"] == [n * scale for n in size]
            and all(type(n) is int for n in f["pixels"]),
            f"{phase} wrong pixel dimensions",
        )
        require(f["kind"] == KINDS[i], f"{phase} wrong frame kind")
        require(
            positive(f["serial"]) and f["previous"] == last and f["serial"] == last + 1,
            f"{phase} nonconsecutive serials",
        )
        require(f["coalesced"] is False, f"{phase} duplicate demand")
        require(f["framebuffer_only"] is not readback and type(f["framebuffer_only"]) is bool,
                "readback mode mismatch")
        require(
            f["field_text"] == "COMPOSE" and f["field_focus"] is True
            and f["field_mark"] == ([0, 7] if i == 2 else None),
            f"{phase} wrong field state",
        )
        require(
            f["native_before"] is (i == 2) and f["native_after"] is False
            and f["end_before"] is (i == 3) and f["end_after"] is False,
            f"{phase} wrong native composition transition",
        )
        times = [f[k + "_ns"] for k in ("dispatch", "acquire", "grant", "submitted", "returned")]
        require(all(map(positive, times)) and times == sorted(times), f"{phase} invalid submit order")
        require(
            positive(f["interval_ns"]) and MS <= f["interval_ns"] <= 100 * MS
            and positive(f["target_ns"]) and f["target_ns"] > f["dispatch_ns"],
            f"{phase} invalid refresh",
        )
        require(
            f["dropped"] is False and positive(f["presented_ns"])
            and f["presented_ns"] > max(shown, f["returned_ns"]),
            f"{phase} missing or stale presentation",
        )
        last, shown = f["serial"], f["presented_ns"]
        name = f"{phase}-s{last}-p{shown}.png"
        require(
            f.get("image") == name if readback else "image" not in f,
            f"{phase} wrong image link",
        )
    require(
        report["last_submitted"] == last == report["last_presented"]
        and report["last_presented_ns"] == shown,
        "final receipt mismatch",
    )
    primary, viewport, marked, cleared = frames
    for i, o in enumerate(obs):
        geometry(o, scale, INITIAL if i == 0 else SMALL, (INITIAL, PRIME, SMALL, SMALL)[i])
        require(
            o["paused"] is True and o["native_mark"] is False and o["pending"] is False,
            "not quiet or mark still pending",
        )
        require(positive(o["at_ns"]) and o["at_ns"] > o["presented_ns"], "early idle check")
        if i:
            f = cleared if i == 3 else viewport
            require(
                (o["serial"], o["presented_ns"]) == (f["serial"], f["presented_ns"]),
                "idle receipt changed",
            )
    require(
        warm["at_ns"] < prime["at_ns"] <= big["at_ns"] <= primary["dispatch_ns"]
        and primary["returned_ns"] <= shrink["at_ns"] <= shrink["end_ns"]
        <= small["at_ns"] < primary["target_ns"]
        and small["at_ns"] <= viewport["dispatch_ns"],
        "resize outside the first claimed refresh",
    )
    require(
        before["at_ns"] < shrink["at_ns"] + 150 * MS <= settled["at_ns"]
        < mark["at_ns"] <= compose["at_ns"] <= marked["dispatch_ns"],
        "resize did not settle before composition",
    )
    unmark = report["unmark"]
    require(
        unmark["serial"] == marked["serial"]
        and unmark["submitted_ns"] == marked["submitted_ns"]
        and unmark["native_cleared"] is True
        and marked["submitted_ns"] <= unmark["begin_ns"] <= unmark["end_ns"]
        <= marked["returned_ns"] < marked["target_ns"]
        and marked["returned_ns"] <= cleared["dispatch_ns"],
        "unmark missed the just-submitted draw",
    )
    for start, follow in ((primary, viewport), (marked, cleared)):
        require(
            follow["target_ns"] >= start["target_ns"] + start["interval_ns"] // 2,
            "follow-up reused the claimed refresh",
        )
    require(end["at_ns"] - cleared["returned_ns"] >= 100 * MS, "short final hold")


def verify(directory):
    report = json.loads(regular(directory / "report.json", 128 << 10), object_pairs_hook=unique)
    check_report(report)
    frames = report["frames"]
    expected = {f["image"] for f in frames if "image" in f}
    require({p.name for p in directory.iterdir()} == expected | {"report.json"},
            "unexpected or missing output files")
    run = None
    if report["readback"]:
        scale = frames[0]["scale"]
        images = [decode(directory / f["image"], f) for f in frames]
        fields = [check_image(rows, f) for rows, f in zip(images, frames, strict=True)]
        require(
            len({outside_field(rows, scale) for rows in images[1:]}) == 1,
            "non-field pixels changed after resize",
        )
        run = check_underline(fields, scale)
    return {
        "commit": SHA, "readback": report["readback"], "scale": frames[0]["scale"],
        "serials": [f["serial"] for f in frames], "last_submitted": report["last_submitted"],
        "last_presented": report["last_presented"], "last_presented_ns": report["last_presented_ns"],
        "underline_run_px": run,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, nargs="+")
    args = parser.parse_args()
    try:
        require(len(args.output) in (1, 2), "expected one capture or one pair")
        reports = [verify(path) for path in args.output]
        if len(reports) == 2:
            require({r["readback"] for r in reports} == {True, False}, "need both variants")
            require(reports[0]["scale"] == reports[1]["scale"], "scale changed between variants")
    except (OSError, KeyError, TypeError, ValueError, IndexError, struct.error, zlib.error) as exc:
        raise SystemExit(f"rejected: {exc}") from exc
    print(json.dumps(reports, indent=2))


if __name__ == "__main__":
    main()
