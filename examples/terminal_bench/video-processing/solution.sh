#!/bin/bash
set -euo pipefail
cd /app
mkdir -p /tests
cp /inputs/test_video.mp4 /tests/
cat > jump_analyzer.py <<'PY'
from collections import deque
from pathlib import Path
import sys

import cv2
import numpy as np
import toml


def analyze(path):
    cap = cv2.VideoCapture(path)
    history = deque(maxlen=30)
    crossing, contact = [], []
    try:
        while True:
            ok, frame = cap.read()
            if not ok:
                break
            # Fixed camera: compare with the track one second earlier to
            # suppress slow lighting changes without losing the moving feet.
            gray = cv2.cvtColor(cv2.resize(frame, (960, 540)), cv2.COLOR_BGR2GRAY)
            history.append(gray)
            motion = (cv2.absdiff(gray, history[0]) > 45).astype(np.uint8)
            mask = cv2.morphologyEx(motion, cv2.MORPH_OPEN, np.ones((5, 5), np.uint8))
            crossing.append(mask[70:260, 360:620].sum())
            contact.append(mask[350:375].sum() > 30)
    finally:
        cap.release()
    if not crossing or not max(crossing):
        raise ValueError("No motion above the hurdle")
    peak = int(np.argmax(crossing))
    before = np.flatnonzero(contact[:peak])
    after = np.flatnonzero(contact[peak + 1:])
    if not before.size or not after.size:
        raise ValueError("Missing takeoff or landing contact")
    return int(before[-1]), peak + 1 + int(after[0])


if __name__ == "__main__":
    output = Path("/app/output.toml")
    output.unlink(missing_ok=True)
    takeoff, landing = analyze(sys.argv[1])
    output.write_text(toml.dumps({"jump_takeoff_frame_number": takeoff,
                                  "jump_land_frame_number": landing}))
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
