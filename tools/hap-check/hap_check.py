#!/usr/bin/env python3
"""多螢幕 HAP 影片檢查：缺格、黑畫面、規格不一致，並輸出合成預覽與 HTML 報告。

用法：python hap_check.py <影片資料夾，或多個影片檔> [-o 輸出資料夾] [--cols 4]
需求：ffmpeg / ffprobe 5.1 以上（在 PATH 內），pip install numpy Pillow
"""
import argparse
import base64
import html
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from fractions import Fraction
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont

VIDEO_EXT = {".mov", ".avi", ".mp4", ".mkv", ".mxf"}
AW, AH = 160, 90  # 分析用縮圖尺寸
ERROR, WARN = "錯誤", "需確認"
HAP_TAGS = {"Hap1": "HAP", "Hap5": "HAP Alpha", "HapY": "HAP Q", "HapM": "HAP Q Alpha",
            "HapA": "HAP Alpha-Only", "Hap7": "HAP R", "HapH": "HAP HDR"}
MAX_PER_KIND = 20  # 同一支影片同類問題超過此數量就合併成一筆


@dataclass
class Issue:
    level: str
    kind: str
    start: int  # 影格編號，從 0 起算
    end: int    # 含
    note: str


@dataclass
class Clip:
    path: Path
    codec: str = "?"
    width: int = 0
    height: int = 0
    fps: Fraction = Fraction(0)
    alpha: bool = False
    is_hap: bool = False
    total: int = 0                               # 時間軸總格數（含缺格）
    index: list = field(default_factory=list)    # 每個成功解碼影格的編號
    black: np.ndarray = None                     # 以下皆以解碼順序排列
    luma: np.ndarray = None
    d1: np.ndarray = None                        # 與前一格的差異
    d2: np.ndarray = None                        # 與前兩格的差異
    hashes: dict = field(default_factory=dict)   # 影格編號 -> 封包雜湊
    missing: set = field(default_factory=set)
    issues: list = field(default_factory=list)
    _black: set = field(default_factory=set)     # 全黑的影格編號

    @property
    def ok(self):
        return bool(self.index)

    def add(self, level, kind, start, end, note):
        self.issues.append(Issue(level, kind, int(start), int(end), note))


def runs(numbers):
    """[1,2,3,7] -> [(1,3),(7,7)]"""
    out = []
    for n in sorted(numbers):
        if out and n == out[-1][1] + 1:
            out[-1][1] = n
        else:
            out.append([n, n])
    return [tuple(r) for r in out]


def timecode(frame, fps):
    if not fps:
        return "-"
    base = max(1, round(fps))
    sec = int(Fraction(frame) / fps)
    ff = frame - int(np.ceil(float(sec * fps) - 1e-6))
    return f"{sec // 3600:02d}:{sec // 60 % 60:02d}:{sec % 60:02d}:{min(ff, base - 1):02d}"


# ---------- 讀取與分析 ----------

def probe(clip):
    r = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_streams",
                        "-of", "json", str(clip.path)], capture_output=True, text=True,
                       encoding="utf-8", errors="replace")
    streams = json.loads(r.stdout or "{}").get("streams") or []
    if not streams:
        reason = (r.stderr.strip().splitlines() or ["找不到視訊軌"])[-1].replace(f"{clip.path}: ", "")
        clip.add(ERROR, "無法開啟", 0, 0, f"檔案可能損壞或輸出未完成：{reason}")
        return False
    s = streams[0]
    clip.is_hap = s.get("codec_name") == "hap" or s.get("codec_tag_string") in HAP_TAGS
    clip.codec = HAP_TAGS.get(s.get("codec_tag_string"), s.get("codec_name", "?"))
    clip.width, clip.height = s.get("width", 0), s.get("height", 0)
    for key in ("r_frame_rate", "avg_frame_rate"):
        num, den = (s.get(key) or "0/0").split("/")
        if int(num) and int(den):
            clip.fps = Fraction(int(num), int(den))
            break
    fmt = s.get("pix_fmt") or ""
    clip.alpha = clip.codec in ("HAP Alpha", "HAP Q Alpha") or bool(
        re.match(r"(rgba|bgra|argb|abgr|yuva|gbrap)", fmt))
    if not clip.fps:
        clip.add(ERROR, "無法開啟", 0, 0, "讀不到影格率")
        return False
    return True


def premult(clip):
    # 透明區域在黑底上看就是黑的，所以先乘上 alpha
    return ",premultiply=inplace=1" if clip.alpha else ""


def read_table(path, fps):
    """讀 framecrc / framemd5，回傳 [(影格編號, 雜湊)]"""
    tb, rows = Fraction(1, 1), []
    if not path.exists():
        return rows
    for line in path.read_text().splitlines():
        if line.startswith("#tb"):
            tb = Fraction(line.split(":")[1].strip())
        elif line and not line.startswith("#"):
            c = [x.strip() for x in line.split(",")]
            rows.append((round(int(c[2]) * tb * fps), c[5]))
    return rows


def read_exact(pipe, size):
    buf = pipe.read(size)
    return buf if len(buf) == size else None


def analyse(clip, black_level, black_ratio):
    if not probe(clip):
        return clip
    with tempfile.TemporaryDirectory() as td:
        pts, pkt, err = Path(td, "pts"), Path(td, "pkt"), Path(td, "err")
        graph = (f"[0:v:0]scale={AW}:{AH}:flags=area{premult(clip)},format=rgb24,"
                 "split[a][b]")
        cmd = ["ffmpeg", "-v", "error", "-nostdin", "-y", "-i", str(clip.path),
               "-filter_complex", graph,
               "-map", "[a]", "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1",
               "-map", "[b]", "-fps_mode", "passthrough", "-f", "framecrc", str(pts),
               "-map", "0:v:0", "-c", "copy", "-f", "framemd5", str(pkt)]
        black, luma, d1, d2 = [], [], [], []
        p1 = p2 = None
        with open(err, "wb") as ef:
            proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=ef)
            while (buf := read_exact(proc.stdout, AW * AH * 3)) is not None:
                f = np.frombuffer(buf, np.uint8).reshape(AH, AW, 3).astype(np.int16)
                peak = f.max(axis=2)  # 用 RGB 最大值，避免純藍被當成黑
                black.append((peak <= black_level).mean() >= black_ratio)
                luma.append(peak.mean())
                d1.append(np.abs(f - p1).mean() if p1 is not None else 0)
                d2.append(np.abs(f - p2).mean() if p2 is not None else 0)
                p2, p1 = p1, f
            proc.wait()
        messages = err.read_text(encoding="utf-8", errors="replace").strip().splitlines()
        decoded, packets = read_table(pts, clip.fps), read_table(pkt, clip.fps)

    n = min(len(black), len(decoded))
    if not n:
        clip.add(ERROR, "無法解碼", 0, 0, messages[0] if messages else "沒有任何影格可以解碼")
        return clip
    clip.black, clip.luma = np.array(black[:n]), np.array(luma[:n])
    clip.d1, clip.d2 = np.array(d1[:n]), np.array(d2[:n])
    clip.index = [i for i, _ in decoded[:n]]
    clip.hashes = dict(packets)
    pkt_idx = [i for i, _ in packets]
    clip.total = max(pkt_idx + clip.index) + 1

    absent = set(range(clip.total)) - set(pkt_idx)
    if len(absent) > clip.total * 0.2 or len(set(clip.index)) < n:
        clip.add(ERROR, "時間碼不規則", 0, clip.total - 1,
                 "影格間隔不固定（可能是可變影格率 VFR），以下改用影格順序檢查")
        clip.index, clip.total, absent = list(range(n)), n, set()
        clip.hashes = {}
        if len(packets) > n:
            clip.add(ERROR, "影格損壞", 0, n - 1, f"有 {len(packets) - n} 格無法解碼")
    else:
        broken = set(pkt_idx) - set(clip.index)
        for a, b in runs(broken):
            clip.add(ERROR, "影格損壞", a, b, "影格資料存在但無法解碼")
        clip.missing = absent | broken
    for a, b in runs(absent):
        clip.add(ERROR, "缺格", a, b, "時間軸上這幾格沒有影像資料")
    return clip


# ---------- 判斷問題 ----------

def check_duplicates(clip):
    """影格與前一格完全相同：算圖掉格時常以重複前一格補上。"""
    idx, half = clip.index, max(1, round(clip.fps / 2))
    if clip.is_hap and clip.hashes:
        dup = [k > 0 and idx[k] - 1 == idx[k - 1] and
               clip.hashes.get(idx[k]) == clip.hashes.get(idx[k - 1]) for k in range(len(idx))]
    else:  # 有損跨格壓縮無法逐位元比對，改用縮圖差異
        dup = [k > 0 and clip.d1[k] < 0.02 for k in range(len(idx))]
    groups = [(a, b) for a, b in runs(k for k, v in enumerate(dup) if v)
              if not clip.black[a:b + 1].all()]
    # 規律重複代表素材影格率較低（如 30fps 放進 60fps），合併成一筆
    short = [g for g in groups if g[1] - g[0] + 1 <= half]
    if len(short) >= 8:
        gaps = [b[0] - a[0] for a, b in zip(short, short[1:])]
        gap = Counter(gaps).most_common(1)[0][0]
        size = Counter(b - a + 1 for a, b in short).most_common(1)[0][0]
        if gap <= 10 and sum(abs(g - gap) <= 1 for g in gaps) >= 0.8 * len(gaps):
            regular = [g for g in short if abs(g[1] - g[0] + 1 - size) <= 1]
            clip.add(WARN, "規律重複格", idx[regular[0][0]], idx[regular[-1][1]],
                     f"約每 {gap} 格就有 {size} 格重複，疑似低影格率素材轉成 {float(clip.fps):g}fps")
            groups = [g for g in groups if g not in regular]
    for a, b in groups:
        count = b - a + 1
        moving = not any(dup[max(1, a - 3):a]) and not any(dup[b + 1:b + 4])
        if count > half:
            clip.add(WARN, "畫面靜止", idx[a], idx[b], f"連續 {count} 格沒有變化，請確認是否為設計")
        else:
            clip.add(ERROR if moving else WARN, "重複格", idx[a], idx[b],
                     f"{count} 格與前一格完全相同，疑似算圖掉格")


def check_motion(clip):
    """跳格與單格閃爍（推測性質，一律列為需確認）。"""
    d1, d2, idx, black = clip.d1, clip.d2, clip.index, clip.black
    flagged = set()
    for k in range(1, len(idx) - 1):
        lo = min(d1[k], d1[k + 1])
        if lo > 4 and d2[k + 1] < 0.3 * lo and not black[k - 1:k + 2].any():
            clip.add(WARN, "單格異常", idx[k], idx[k], "只有這一格與前後畫面明顯不同（破圖或閃光）")
            flagged |= {k, k + 1}
    for k in range(5, len(idx) - 4):
        near = np.r_[d1[k - 4:k], d1[k + 1:k + 5]]
        mid = np.median(near)
        steady = mid > 0.3 and near.min() > 0.8 * mid and near.max() < 1.2 * mid
        contiguous = idx[k + 4] - idx[k - 5] == 9
        if steady and contiguous and k not in flagged and 1.6 * mid < d1[k] < 4 * mid:
            clip.add(WARN, "疑似跳格", idx[k], idx[k], "動作幅度突然變大，前面可能少了影格")


def check_black(clip, clips):
    idx = clip.index
    blackset = {idx[k] for k in np.flatnonzero(clip.black)}
    pos = {i: k for k, i in enumerate(idx)}
    others = [c for c in clips if c is not clip and c.ok]

    def is_black(c, frame):
        t = int(Fraction(frame) / clip.fps * c.fps)
        return t >= c.total or t in c._black
    for a, b in runs(blackset):
        n = b - a + 1
        if a <= idx[0] and b >= idx[-1]:
            clip.add(ERROR, "黑畫面", a, b, "整支影片都是黑的")
        elif a <= idx[0] or b >= idx[-1]:
            clip.add(WARN, "開頭黑畫面" if a <= idx[0] else "結尾黑畫面", a, b,
                     f"{n} 格，請確認是否為淡入淡出")
        elif others and all(is_black(c, f) for c in others for f in (a, b)):
            clip.add(WARN, "全場同時黑", a, b, f"{n} 格，所有螢幕同時全黑，可能是設計")
        else:
            before, after = clip.luma[pos[a] - 1], clip.luma[pos[b] + 1]
            if max(before, after) < 40:
                clip.add(WARN, "黑畫面（漸暗）", a, b, f"{n} 格，前後畫面本來就很暗，請確認")
            else:
                clip.add(ERROR, "黑畫面", a, b, f"{n} 格突然全黑，其他螢幕仍有畫面" if others
                         else f"{n} 格突然全黑")


def check_specs(clips):
    good = [c for c in clips if c.ok]
    if len(good) < 2:
        return
    for label, get, show in (
            ("影格率不一致", lambda c: c.fps, lambda v: f"{float(v):.3f}".rstrip("0").rstrip(".") + "fps"),
            ("編碼不一致", lambda c: c.codec, str)):
        common = Counter(map(get, good)).most_common(1)[0][0]
        for c in good:
            if get(c) != common:
                c.add(ERROR if "影格率" in label else WARN, label, 0, c.total - 1,
                      f"此檔 {show(get(c))}，多數為 {show(common)}")
    length = Counter(c.total / c.fps for c in good).most_common(1)[0][0]
    for c in good:
        diff = round((c.total / c.fps - length) * c.fps)
        if diff:
            c.add(ERROR, "長度不一致", c.total - 1, c.total - 1,
                  f"共 {c.total} 格，比多數檔案{'多' if diff > 0 else '少'} {abs(diff)} 格")


def merge_many(clip):
    out = []
    for kind in dict.fromkeys(i.kind for i in clip.issues):
        same = [i for i in clip.issues if i.kind == kind]
        if len(same) > MAX_PER_KIND:
            level = ERROR if any(i.level == ERROR for i in same) else WARN
            where = "、".join(str(i.start) for i in same[:MAX_PER_KIND])
            same = [Issue(level, kind, same[0].start, same[-1].end,
                          f"共 {len(same)} 處，已合併。前 {MAX_PER_KIND} 處影格：{where}…")]
        out += same
    clip.issues = sorted(out, key=lambda i: (i.level != ERROR, i.start))


# ---------- 合成預覽 ----------

def load_font(size):
    for p in ("C:/Windows/Fonts/msjh.ttc", "C:/Windows/Fonts/msyh.ttc",
              "/System/Library/Fonts/PingFang.ttc", "/System/Library/Fonts/STHeiti Medium.ttc",
              "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"):
        try:
            return ImageFont.truetype(p, size)
        except OSError:
            continue
    try:
        return ImageFont.truetype("Arial Unicode.ttf", size)
    except OSError:
        return ImageFont.load_default(size)


class TileReader:
    """依影格編號供應縮圖；缺格時回傳 None。"""

    def __init__(self, clip, w, h):
        self.clip, self.w, self.h, self.k, self.frame = clip, w, h, -1, None
        vf = (f"scale={w}:{h}:force_original_aspect_ratio=decrease:flags=area{premult(clip)},"
              f"format=rgb24,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=0x202020")
        self.proc = subprocess.Popen(
            ["ffmpeg", "-v", "quiet", "-nostdin", "-i", str(clip.path), "-map", "0:v:0",
             "-vf", vf, "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"],
            stdout=subprocess.PIPE)

    def get(self, want):
        idx = self.clip.index
        while self.k + 1 < len(idx) and idx[self.k + 1] <= want:
            buf = read_exact(self.proc.stdout, self.w * self.h * 3)
            if buf is None:
                break
            self.k += 1
            self.frame = np.frombuffer(buf, np.uint8).reshape(self.h, self.w, 3)
        return self.frame if self.k >= 0 and idx[self.k] == want else None

    def close(self):
        self.proc.stdout.close()
        self.proc.kill()
        self.proc.wait()


def make_preview(clips, fps, cols, tile_w, out_path):
    """輸出合成預覽，並回傳 {(clip 序號, 問題序號): [前一格, 問題格, 後一格]} 的縮圖。"""
    bar = 26
    tile_h = tile_w * 9 // 16 // 2 * 2
    rows = -(-len(clips) // cols)
    W, H = cols * tile_w, rows * (tile_h + bar)
    font, big = load_font(15), load_font(28)
    readers = [TileReader(c, tile_w, tile_h) if c.ok else None for c in clips]
    marks = [{} for _ in clips]
    wanted, shots = [{} for _ in clips], {}
    for ci, c in enumerate(clips):
        for ii, issue in enumerate(c.issues):
            if issue.kind not in ("規律重複格", "影格率不一致", "編碼不一致", "時間碼不規則"):
                for f in range(issue.start, issue.end + 1):
                    if issue.level == ERROR or f not in marks[ci]:
                        marks[ci][f] = issue
            shots[ci, ii] = [None] * 3
            for slot, f in enumerate((issue.start - 1, issue.start, issue.end + 1)):
                wanted[ci].setdefault(f, []).append((ii, slot))

    def placeholder(text, color):
        im = Image.new("RGB", (tile_w, tile_h), color)
        ImageDraw.Draw(im).text((tile_w / 2, tile_h / 2), text, font=big, fill="white", anchor="mm")
        return np.asarray(im)
    gap, ended, bad = (placeholder("缺格", (170, 0, 130)), placeholder("已結束", (60, 60, 60)),
                       placeholder("無法讀取", (150, 0, 0)))
    labels = {}

    def label(text, color):  # 快取靜態文字
        if (text, color) not in labels:
            im = Image.new("RGB", (tile_w, bar), color)
            ImageDraw.Draw(im).text((6, bar / 2), text, font=font, fill="white", anchor="lm")
            labels[text, color] = np.asarray(im)
        return labels[text, color]

    total = max((int(np.ceil(c.total / c.fps * fps)) for c in clips if c.ok), default=0)
    enc = subprocess.Popen(
        ["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{W}x{H}",
         "-r", str(fps), "-i", "pipe:0", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20",
         "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(out_path)], stdin=subprocess.PIPE)
    try:
        for n in range(total):
            canvas = np.zeros((H, W, 3), np.uint8)
            for ci, (c, rd) in enumerate(zip(clips, readers)):
                x, y = ci % cols * tile_w, ci // cols * (tile_h + bar)
                f = int(Fraction(n) / fps * c.fps) if rd else 0
                if rd is None:
                    tile = bad
                elif f >= c.total:
                    tile = ended
                else:
                    tile = rd.get(f)
                    tile = gap if tile is None else tile
                    for ii, slot in wanted[ci].pop(f, ()):
                        shots[ci, ii][slot] = tile
                issue = marks[ci].get(f) if rd else None
                canvas[y + bar:y + bar + tile_h, x:x + tile_w] = tile
                color = (40, 40, 40)
                if issue:
                    color = (200, 0, 0) if issue.level == ERROR else (190, 120, 0)
                    box = canvas[y + bar:y + bar + tile_h, x:x + tile_w]
                    box[:5] = box[-5:] = color
                    box[:, :5] = box[:, -5:] = color
                text = f"{ci + 1}. {c.path.stem[:28]}" + (f"  [{issue.kind}]" if issue else "")
                canvas[y:y + bar, x:x + tile_w] = label(text, color)
            im = Image.fromarray(canvas)
            ImageDraw.Draw(im).text((W - 8, H - 8), f"{timecode(n, fps)}  #{n}", font=font,
                                    fill="white", stroke_width=2, stroke_fill="black", anchor="rs")
            enc.stdin.write(im.tobytes())
            if n % 100 == 0 or n == total - 1:
                print(f"\r合成預覽 {n + 1}/{total}", end="", flush=True)
        print()
    finally:
        enc.stdin.close()
        code = enc.wait()
        for r in readers:
            if r:
                r.close()
    if code:
        raise RuntimeError("預覽影片輸出失敗")
    return shots


# ---------- 報告 ----------

def data_uri(arr):
    buf = io.BytesIO()
    Image.fromarray(arr).resize((192, 108)).save(buf, "JPEG", quality=75)
    return "data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode()


def write_report(clips, shots, path, has_preview):
    e = html.escape
    spec, rows = [], []
    for ci, c in enumerate(clips):
        bad = sum(i.level == ERROR for i in c.issues)
        warn = len(c.issues) - bad
        state = ("bad", f"{bad} 個錯誤") if bad else ("warn", f"{warn} 項需確認") if warn else ("ok", "未發現問題")
        fps = f"{float(c.fps):.3f}".rstrip("0").rstrip(".") if c.fps else "-"
        spec.append(f"<tr><td>{ci + 1}</td><td>{e(c.path.name)}</td><td>{e(c.codec)}</td>"
                    f"<td>{c.width}×{c.height}</td><td>{fps}</td><td>{c.total}</td>"
                    f"<td class={state[0]}>{state[1]}</td></tr>")
        for ii, i in enumerate(c.issues):
            pics = "".join(f"<figure><img src='{data_uri(a)}' alt=''><figcaption>{t}</figcaption></figure>"
                           for a, t in zip(shots.get((ci, ii), []), ("前一格", "問題格", "後一格"))
                           if a is not None)
            span = str(i.start) if i.start == i.end else f"{i.start}–{i.end}"
            rows.append(f"<tr><td class={'bad' if i.level == ERROR else 'warn'}>{i.level}</td>"
                        f"<td>{ci + 1}. {e(c.path.name)}</td><td>{e(i.kind)}</td>"
                        f"<td>{timecode(i.start, c.fps)}<br>#{span}</td><td>{e(i.note)}</td>"
                        f"<td class=pics>{pics}</td></tr>")
    video = "<h2>合成預覽</h2><video src='preview.mp4' controls muted></video>" if has_preview else ""
    path.write_text(f"""<!DOCTYPE html><html lang="zh-Hant"><meta charset="utf-8"><title>HAP 檢查報告</title>
<style>body{{font:15px/1.6 system-ui,"Microsoft JhengHei","PingFang TC",sans-serif;max-width:1400px;margin:32px auto;padding:0 20px;color:#222}}
table{{border-collapse:collapse;width:100%}}th,td{{border-bottom:1px solid #ddd;padding:8px;text-align:left;vertical-align:top}}
.bad{{color:#b00020;font-weight:700}}.warn{{color:#945600;font-weight:700}}.ok{{color:#1b7a35;font-weight:700}}
video{{width:100%;background:#000}}.pics{{white-space:nowrap}}figure{{display:inline-block;margin:0 6px 0 0}}img{{width:150px;display:block}}figcaption{{font-size:12px;color:#666}}</style>
<h1>HAP 檢查報告</h1><table><tr><th>#<th>檔案<th>編碼<th>解析度<th>fps<th>總格數<th>結果</tr>{''.join(spec)}</table>
{video}<h2>問題清單</h2>
{'<table><tr><th>等級<th>檔案<th>問題<th>時間 / 影格<th>說明<th>畫面</tr>' + ''.join(rows) + '</table>' if rows else '<p>未發現問題。</p>'}
<p>影格編號從 0 起算；時間格式為 時:分:秒:格。「需確認」是推測，可能是刻意的設計。</p></html>""", encoding="utf-8")


def collect(inputs):
    files = []
    for p in map(Path, inputs):
        if p.is_dir():
            files += [f for f in p.iterdir() if f.suffix.lower() in VIDEO_EXT and not f.name.startswith("._")]
        elif p.is_file():
            files.append(p)
        else:
            sys.exit(f"找不到：{p}")
    key = lambda f: [(0, int(s), "") if s.isdigit() else (1, 0, s) for s in re.split(r"([0-9]+)", f.name.lower())]
    return sorted(files, key=key)  # screen2 排在 screen10 前面


def main():
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(description="多螢幕 HAP 影片檢查工具")
    ap.add_argument("inputs", nargs="+", help="影片資料夾，或多個影片檔")
    ap.add_argument("-o", "--out", help="輸出資料夾（預設：影片旁的 hap_check_result）")
    ap.add_argument("--expect", type=int, help="應有的影片數量（預設不檢查）")
    ap.add_argument("--cols", type=int, default=4, help="預覽每列幾個螢幕（預設 4）")
    ap.add_argument("--tile", type=int, default=480, help="每個螢幕的預覽寬度（預設 480）")
    ap.add_argument("--black-level", type=int, default=20, help="亮度多少以下算黑，0-255（預設 20）")
    ap.add_argument("--black-ratio", type=float, default=0.995, help="黑色像素佔比門檻（預設 0.995）")
    ap.add_argument("--jobs", type=int, default=4, help="同時分析幾支（預設 4）")
    ap.add_argument("--no-preview", action="store_true", help="只檢查，不輸出預覽與縮圖")
    a = ap.parse_args()
    if a.cols < 1 or a.jobs < 1 or a.tile < 64:
        ap.error("--cols、--jobs 至少 1，--tile 至少 64")
    a.tile -= a.tile % 2
    for tool in ("ffmpeg", "ffprobe"):
        if not shutil.which(tool):
            sys.exit(f"找不到 {tool}，請先安裝 ffmpeg 並加入 PATH")
    files = collect(a.inputs)
    if not files:
        sys.exit("沒有找到影片檔")
    out = Path(a.out) if a.out else files[0].resolve().parent / "hap_check_result"
    out.mkdir(parents=True, exist_ok=True)

    clips = [Clip(f) for f in files]
    with ThreadPoolExecutor(a.jobs) as pool:
        for n, c in enumerate(pool.map(lambda c: analyse(c, a.black_level, a.black_ratio), clips), 1):
            print(f"分析完成 {n}/{len(clips)}  {c.path.name}")
    good = [c for c in clips if c.ok]
    for c in good:
        c._black = {c.index[k] for k in np.flatnonzero(c.black)}
    fps = Counter(c.fps for c in good).most_common(1)[0][0] if good else Fraction(30)
    for c in good:
        check_black(c, clips)
        check_duplicates(c)
        check_motion(c)
    check_specs(clips)
    for c in clips:
        merge_many(c)
    preview = bool(good) and not a.no_preview
    shots = make_preview(clips, fps, min(a.cols, len(clips)), a.tile, out / "preview.mp4") if preview else {}
    write_report(clips, shots, out / "report.html", preview)

    print()
    wrong_count = a.expect is not None and len(clips) != a.expect
    if wrong_count:
        print(f"[{ERROR}] 找到 {len(clips)} 支影片，應有 {a.expect} 支")
    for c in clips:
        print(f"{c.path.name}: {'未發現問題' if not c.issues else ''}")
        for i in c.issues:
            print(f"  [{i.level}] {i.kind}  {timecode(i.start, c.fps)}  影格 {i.start}-{i.end}  {i.note}")
    print(f"\n報告：{out / 'report.html'}")
    return int(wrong_count or any(i.level == ERROR for c in clips for i in c.issues))


if __name__ == "__main__":
    sys.exit(main())
