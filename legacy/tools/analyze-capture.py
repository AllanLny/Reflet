#!/usr/bin/env python3
"""Summarise a capture-asobi.sh directory: endpoints, resolution, fps, bitrate, HDR."""
import glob
import os
import re
import sys
from collections import Counter

capture = sys.argv[1] if len(sys.argv) > 1 else None
if not capture or not os.path.isdir(capture):
    print("usage: analyze-capture.py <capture-dir>")
    sys.exit(2)

unified = os.path.join(capture, "unified.log")
sockets = os.path.join(capture, "sockets.log")

print("capture:", capture)

if os.path.exists(sockets):
    text = open(sockets, errors="replace").read()
    endpoints = Counter(re.findall(r"->([0-9a-fA-F\.:\[\]]+):(\d+)", text))
    print("\nremote endpoints (dest, port) -> occurrences")
    for (host, port), count in endpoints.most_common(15):
        print("  %-42s %-6s %d" % (host[:42], port, count))
    ports = Counter(port for (_, port) in endpoints)
    print("\nports:", dict(ports.most_common(10)))

if os.path.exists(unified):
    raw = open(unified, errors="replace")
    dims = Counter(re.findall(r"\b(\d{3,4}x\d{3,4})\b", raw.read()))
    raw.seek(0)
    fpsy = Counter(re.findall(r"\b([0-9]{2,3}(?:\.\d+)?)\s*fps\b", raw.read(), re.I))
    raw.seek(0)
    hdr = len(re.findall(r"\bHDR\b", raw.read(), re.I))
    raw.seek(0)
    codec = Counter(re.findall(r"\b(hevc|hvc1|hev1|h264|avc1)\b", raw.read(), re.I))
    print("\nresolutions seen:", dict(dims.most_common(10)))
    print("fps mentions:", dict(fpsy.most_common(10)))
    print("codec mentions:", dict(codec))
    print("HDR mentions:", hdr)

for path in sorted(glob.glob(os.path.join(capture, "*.log"))):
    if os.path.basename(path) in ("unified.log", "sockets.log", "diagnostics-index.log"):
        continue
    print("\n== %s (%d bytes)" % (os.path.basename(path), os.path.getsize(path)))
    with open(path, errors="replace") as fh:
        for line in fh.readlines()[-40:]:
            print("  " + line.rstrip())
