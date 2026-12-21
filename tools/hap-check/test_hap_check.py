"""用刻意做壞的 HAP 影片驗證檢查工具。執行：python test_hap_check.py [保留結果的資料夾]"""
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np

W, H, N = 640, 360, 150
TOOL = Path(__file__).with_name("hap_check.py")
yy, xx = np.mgrid[0:H, 0:W]


def frame(t, seed):
    s = xx * 0.03 + yy * 0.02 * (seed % 3 - 1) + seed - t * 0.12
    return np.stack([128 + 100 * np.sin(s + p) for p in (0, 2, 4)], -1).astype(np.uint8)


def write(path, frames, fps=30, fmt="hap", drop=None):
    alpha = frames[0].shape[2] == 4
    vf = ["-vf", f"select=not(eq(n\\,{drop}))", "-fps_mode", "passthrough"] if drop else []
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt",
                    "rgba" if alpha else "rgb24", "-s", f"{W}x{H}", "-r", str(fps), "-i", "-", *vf,
                    "-c:v", "hap", "-format", fmt, str(path)],
                   input=b"".join(f.tobytes() for f in frames), check=True)


def corrupt(path, n):
    r = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v", "-show_entries", "packet=pos",
                        "-of", "csv=p=0", str(path)], capture_output=True, text=True, check=True)
    pos = int(r.stdout.split()[n].strip(","))
    with open(path, "r+b") as f:
        f.seek(pos)
        f.write(b"\xff" * 64)


def run(d, *extra):
    r = subprocess.run([sys.executable, str(TOOL), str(d), *extra], capture_output=True,
                       text=True, encoding="utf-8")
    assert "Traceback" not in r.stderr, r.stderr
    print(r.stdout)
    found, cur = {}, None
    for line in r.stdout.splitlines():
        if ".mov:" in line:
            cur = found.setdefault(line.split(".mov")[0], set())
        elif line.startswith("  [") and cur is not None:
            p = line.split()
            cur.add((p[1], p[4]))
    return r.returncode, found


def main(root):
    bad = root / "bad"
    bad.mkdir(parents=True)
    f = {s: [frame(t, s) for t in range(N)] for s in range(1, 9)}
    f[2][60:63] = [np.zeros_like(f[2][0])] * 3
    f[3][80] = f[3][79]
    f[6] = f[6][:140]
    f[7] = [frame(t if t < 70 else t + 1, 7) for t in range(N)]
    f[8][100] = 255 - f[8][100]
    for s in f:
        write(bad / f"screen{s}.mov", f[s], drop=50 if s == 4 else None, fmt="hap_q" if s == 1 else "hap")
    corrupt(bad / "screen5.mov", 90)
    code, got = run(bad)
    assert code == 1
    assert got == {
        "screen1": {("編碼不一致", "0-149")}, "screen2": {("黑畫面", "60-62")},
        "screen3": {("重複格", "80-80")}, "screen4": {("缺格", "50-50")},
        "screen5": {("影格損壞", "90-90")}, "screen6": {("長度不一致", "139-139")},
        "screen7": {("疑似跳格", "70-70")}, "screen8": {("單格異常", "100-100")}}, got
    assert (bad / "hap_check_result" / "preview.mp4").stat().st_size > 10000

    # 正常影片（含全場同時黑）不應有任何「錯誤」
    good = root / "good"
    good.mkdir()
    for s in range(1, 9):
        fr = [frame(t, s) for t in range(90)]
        fr[40:50] = [np.zeros_like(fr[0])] * 10
        write(good / f"s{s}.mov", fr)
    code, got = run(good, "--no-preview")
    assert code == 0 and all(v == {("全場同時黑", "40-49")} for v in got.values()), got

    # 透明變黑、30 轉 60fps、數量不足、檔案損壞
    misc = root / "misc"
    misc.mkdir()
    fr = [np.dstack([frame(t, 1), np.full((H, W), 255, np.uint8)]) for t in range(120)]
    fr[30] = fr[30].copy()
    fr[30][..., 3] = 0
    write(misc / "alpha.mov", fr, fps=60, fmt="hap_alpha")
    write(misc / "low.mov", [frame(t // 2, 2) for t in range(120)], fps=60)
    write(misc / "ntsc.mov", [frame(t, 3) for t in range(120)], fps="60000/1001")
    (misc / "truncated.mov").write_bytes((bad / "screen1.mov").read_bytes()[:50000])
    code, got = run(misc)
    assert code == 1
    assert ("黑畫面", "30-30") in got["alpha"], got
    assert {k for k, _ in got["low"]} <= {"規律重複格", "編碼不一致"} and any(
        k == "規律重複格" for k, _ in got["low"]), got
    assert not {k for k, _ in got["ntsc"]} & {"缺格", "重複格", "時間碼不規則"}, got
    assert {k for k, _ in got["truncated"]} == {"無法開啟"}, got
    print("全部測試通過")


if __name__ == "__main__":
    if len(sys.argv) > 1:
        main(Path(sys.argv[1]))
    else:
        with tempfile.TemporaryDirectory() as td:
            main(Path(td))
