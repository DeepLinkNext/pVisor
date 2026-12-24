#!/bin/bash
set -euo pipefail
cd /app
export OMP_NUM_THREADS=1 MKL_NUM_THREADS=1 HF_HUB_OFFLINE=1

cat > convert_masks.py <<'PY'
import argparse
import csv
import hashlib
import io
from pathlib import Path

import cv2
import numpy as np
import torch
from mobile_sam import SamPredictor, sam_model_registry
from PIL import Image


def load_predictor(path):
    data = Path(path).read_bytes()
    if hashlib.sha256(data).hexdigest() != "6dbb90523a35330fedd7f1d3dfc66f995213d81b29a5ca8108dbcdd4e37d6c2f":
        raise ValueError("unexpected MobileSAM checkpoint")
    model = sam_model_registry["vit_t"]()
    model.load_state_dict(torch.load(io.BytesIO(data), map_location="cpu", weights_only=True))
    return SamPredictor(model.eval())


@torch.no_grad()
def refine(predictor, image, boxes):
    predictor.set_image(image)
    prompts = predictor.transform.apply_boxes_torch(boxes, image.shape[:2])
    # Keep only the winning logit per pixel across prompt batches.
    best = torch.zeros(image.shape[:2])
    owner = torch.full(image.shape[:2], -1, dtype=torch.long)
    offset = 0
    for batch in prompts.split(8):
        feedback = None
        for _ in range(3):
            logits, _, feedback = predictor.predict_torch(
                point_coords=None, point_labels=None, boxes=batch,
                mask_input=feedback, multimask_output=False, return_logits=True,
            )
        scores, indices = logits[:, 0].max(dim=0)
        wins = scores > best
        owner[wins] = indices[wins] + offset
        best[wins] = scores[wins]
        offset += len(batch)
    return owner.numpy()


def convert(args):
    with open(args.csv_path, newline="") as source:
        reader = csv.DictReader(source)
        rows = list(reader)
    if rows:
        boxes = torch.tensor([[float(row[key]) for key in ("xmin", "ymin", "xmax", "ymax")]
                              for row in rows], dtype=torch.float32)
        with Image.open(args.rgb_path) as image:
            rgb = np.array(image.convert("RGB"))
        owner = refine(load_predictor(args.weights_path), rgb, boxes)
        for index, row in enumerate(rows):
            contours, _ = cv2.findContours(
                (owner == index).astype(np.uint8), cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE
            )
            if not contours or max(map(cv2.contourArea, contours)) <= 0:
                raise ValueError(f"no usable contour for row {index}")
            contour = max(contours, key=cv2.contourArea)
            x, y, w, h = cv2.boundingRect(contour)
            xs, ys = contour[:, 0].T.tolist()
            row.update(xmin=x, ymin=y, xmax=x+w, ymax=y+h, coords_x=xs, coords_y=ys)
    with open(args.output_path, "w", newline="") as output:
        writer = csv.DictWriter(output, fieldnames=reader.fieldnames, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for name in ("weights_path", "output_path", "rgb_path", "csv_path"):
        parser.add_argument("--" + name, required=True)
    convert(parser.parse_args())
PY

cat > verify_conversion.py <<'PY'
import csv
import json
import sys

with open(sys.argv[1], newline="") as source, open(sys.argv[2], newline="") as result:
    before, after = csv.DictReader(source), csv.DictReader(result)
    assert before.fieldnames == after.fieldnames
    bounds = ("xmin", "ymin", "xmax", "ymax")
    unchanged = set(before.fieldnames) - {*bounds, "coords_x", "coords_y"}
    for old, new in zip(before, after, strict=True):
        assert all(old[key] == new[key] for key in unchanged)
        xs, ys = json.loads(new["coords_x"]), json.loads(new["coords_y"])
        assert len(xs) == len(ys) >= 3
        assert tuple(int(new[key]) for key in bounds) == (min(xs), min(ys), max(xs)+1, max(ys)+1)
PY

cp /inputs/{test_img.png,test_metadata.csv,correct_output.csv} .
python -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
python -I verify_conversion.py test_metadata.csv test_output.csv
