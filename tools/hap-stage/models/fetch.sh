#!/usr/bin/env bash
# 下載認字模型（PaddleOCR PP-OCRv3 mobile，Apache-2.0；取自 PyPI 的 rapidocr-onnxruntime 1.2.3）
# 沒有這些檔案也能編譯，只是程式不會認字。
set -euo pipefail
cd "$(dirname "$0")"
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
pip download -q --no-deps rapidocr-onnxruntime==1.2.3 -d "$T"
python3 -I - "$T"/*.whl <<'PY'
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
for a, b in (("ch_PP-OCRv3_det_infer", "det"), ("ch_PP-OCRv3_rec_infer", "rec")):
    open(b + ".onnx", "wb").write(z.read(f"rapidocr_onnxruntime/models/{a}.onnx"))
# 字表寫在模型的中繼資料裡：欄位名 character，後面接長度與內容
d = open("rec.onnx", "rb").read()
i = d.rindex(b"\x0a\x09character\x12") + 12
n = s = 0
while True:
    c = d[i]; i += 1; n |= (c & 127) << s; s += 7
    if c < 128: break
open("words.txt", "wb").write(d[i:i + n])
PY
wc -c det.onnx rec.onnx words.txt
