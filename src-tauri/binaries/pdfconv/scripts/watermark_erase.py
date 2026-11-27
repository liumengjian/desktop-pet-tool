#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""去水印 sidecar：原图 + 涂抹/框选笔画 → 反 alpha 解混优先，修补兜底 → PNG。

原理
----
水印是半透明叠加：      O = (1-a)·B + a·C
只要逐像素估出不透明度 a 与水印色 C，就能把水印对像素的贡献「数学减回去」：
                        B = (O - a·C) / (1 - a)
画面原有的纹理（证件底纹、纸张纹理、文字笔画）因此原样保留，而不是像修补那样被
模型「猜」掉。a 与 C 不需要事先标定，全部从这张图自身推：以远大于水印笔画宽度的
中值滤波估出无水印背景 Bg，再用最小二乘投影反解 a，最后在 a 上搜索全局强度 k 与
边缘陡峭度 p，使「还原后与背景的偏差」最小。

当水印接近不透明（a→1，分母吃不住）、或背景过于复杂导致解混不可靠时，自动退回
LaMa ONNX 修补，行为与旧版一致。

用法（由 Rust 侧拉起，路径均由参数传入）：
  python watermark_erase.py --src <原图> --strokes <笔画 json> --out <产物 png> --model <onnx>

依赖来源：
  PDFCONV_SITE_PACKAGES  cv2 / numpy（随包 Python 的外置依赖目录）
  WM_DEPS                 onnxruntime（单独叠加目录，不动 PDF 那套依赖）

stdout 只输出 JSON 行（进度与最终结果），由 Rust 逐行读取转成前端事件。
"""

import argparse
import json
import os
import sys
import time


# ---- 依赖目录叠加：必须在 import 之前完成 -----------------------------------
def _add_dll_dir(path):
    """把原生 DLL 目录登记进 Windows 搜索路径（Python 3.8+ 需要显式登记）。"""
    if not path or not os.path.isdir(path):
        return
    try:
        os.add_dll_directory(path)
    except (OSError, AttributeError):
        pass
    old = os.environ.get("PATH", "")
    os.environ["PATH"] = path + os.pathsep + old if old else path


def _prepend(env_key):
    raw = os.environ.get(env_key)
    if not raw:
        return
    for part in raw.split(os.pathsep):
        part = part.strip()
        if part and os.path.isdir(part):
            if part not in sys.path:
                sys.path.insert(0, part)
            _add_dll_dir(part)
            # onnxruntime 的原生 DLL 在 capi 子目录，单独再登记一次
            _add_dll_dir(os.path.join(part, "capi"))


# 内嵌 Python 目录（VC++ 运行库 DLL 所在）也登记到 DLL 搜索路径
_add_dll_dir(os.path.dirname(sys.executable))
_prepend("PDFCONV_SITE_PACKAGES")
_prepend("WM_DEPS")

import numpy as np  # noqa: E402
import cv2  # noqa: E402

# ---- 算法常数 ---------------------------------------------------------------
# alpha 上限：再高说明水印接近不透明，分母吃不住，交给修补兜底
ALPHA_CAP = 0.85
# 反解时允许的最小分母（防除零把噪声放大）
MIN_DENOM = 0.15
# alpha 母版由「按像素投影」逐点估出，边缘必然比实际更软；
# S 型陡峭化只压缩过渡带（0/1 两端不动），比 gamma 更对症
S_CURVE_P = 1.3
# 判定「解混成功」的残差下降比：还原后偏差要降到原来的这个比例以下
ACCEPT_RATIO = 0.62
# 偏亮（白/灰）水印：允许的不透明度上限。超过它说明水印基本不透明，解不回来。
LIGHT_PEAK_MAX = 0.78
# 偏暗水印：更严的残差与不透明度门槛。把真实暗内容误判成水印会直接抹掉画面，
# 这类误判的代价远大于「退回修补兜底」。
DARK_RATIO_MAX = 0.55
DARK_PEAK_MAX = 0.40
# 解混后仍偏差过大的零散像素：局部修补半径（保留纹理，只补零星残留）
RESID_PATCH = 26.0
# LaMa 修补输入尺寸（模型导出时固定 512×512，不能改）
LAMA_SIZE = 512
# 分块修补的最多块数：再多就退回整区单次推理（避免一张图跑几分钟）
MAX_TILES = 16
# 背景/不透明度交替求解的追加轮数（0 表示只解一次）
EM_ROUNDS = 2
# alpha 尖峰上限：以「参与判定的像素」的 95 分位为基准，再放宽这个倍数作为上限
ALPHA_CAP_MARGIN = 1.2


def emit(obj):
    """写一行 JSON，供 Rust 侧解析。ASCII 转义，避免控制台编码问题。"""
    sys.stdout.write(json.dumps(obj, ensure_ascii=True) + "\n")
    sys.stdout.flush()


def read_image(path):
    """cv2.imread 在 Windows 上读不了中文路径，统一走 fromfile + imdecode。"""
    try:
        buf = np.fromfile(path, dtype=np.uint8)
    except OSError:
        return None
    if buf.size == 0:
        return None
    return cv2.imdecode(buf, cv2.IMREAD_COLOR)


def write_image(path, img):
    """中文路径写出：imencode + tofile。"""
    ext = os.path.splitext(path)[1] or ".png"
    ok, buf = cv2.imencode(ext, img)
    if not ok:
        return False
    buf.tofile(path)
    return True


def _clamp(v, lo, hi):
    return max(lo, min(hi, v))


def build_mask(shape, strokes):
    """按笔画在与原图同尺寸的灰度 mask 上绘制待修复区域（白=待修复）。"""
    h, w = shape[:2]
    mask = np.zeros((h, w), np.uint8)
    for s in strokes:
        kind = s.get("kind")
        if kind == "brush":
            pts = s.get("points") or []
            radius = max(1, int(s.get("radius") or 6))
            xy = []
            for p in pts:
                if len(p) >= 2:
                    x = _clamp(int(p[0]), 0, w - 1)
                    y = _clamp(int(p[1]), 0, h - 1)
                    xy.append((x, y))
                    cv2.circle(mask, (x, y), radius, 255, -1)
            if len(xy) >= 2:
                arr = np.array(xy, dtype=np.int32)
                cv2.polylines(mask, [arr], False, 255, radius)
        elif kind == "rect":
            rc = s.get("rect") or []
            if len(rc) == 4:
                x1 = _clamp(int(rc[0]), 0, w - 1)
                y1 = _clamp(int(rc[1]), 0, h - 1)
                x2 = _clamp(int(rc[2]), 0, w - 1)
                y2 = _clamp(int(rc[3]), 0, h - 1)
                cv2.rectangle(mask, (x1, y1), (x2, y2), 255, -1)
    return mask


def _unsharp(img, amount=0.55, sigma=1.1):
    """轻度锐化：修复区按模型推测出来的纹理偏平滑，补回一点边缘对比。"""
    blur = cv2.GaussianBlur(img, (0, 0), sigma)
    return cv2.addWeighted(img, 1.0 + amount, blur, -amount, 0)


# ---- 反 alpha 解混 ---------------------------------------------------------

def _odd_around(n, lo=5, hi=101):
    n = int(round(n))
    if n % 2 == 0:
        n += 1
    return max(lo, min(hi, n))


def s_curve(a, p):
    """对称 S 型陡峭化：0 和 1 保持不动，中间的过渡带被收窄。"""
    if abs(p - 1.0) < 1e-6:
        return a
    ap = np.power(np.clip(a, 0.0, 1.0), p)
    return ap / (ap + np.power(np.clip(1.0 - a, 0.0, 1.0), p) + 1e-6)


def unblend(obs, a, color):
    """B = (O - a·C) / (1 - a)。a 是二维图，显式扩到三通道广播。"""
    a3 = a[..., None]
    denom = np.clip(1.0 - a3, MIN_DENOM, None)
    return np.clip((obs - color * a3) / denom, 0.0, 255.0)


def projection_alpha(obs, bg, color):
    """最小二乘投影求每像素不透明度：把 (O-Bg) 投影到 (C-Bg) 方向。"""
    num = ((obs - bg) * (color - bg)).sum(axis=2)
    den = ((color - bg) ** 2).sum(axis=2) + 1e-3
    a = np.clip(num / den, 0.0, 1.0)
    a[a < 0.03] = 0.0
    return a.astype(np.float32)


def _fill_alpha_over_content(a, obs_lum, bg_lum, polarity):
    """水印压在真实内容（深色笔画 / 暗部）上时，投影在那些像素上解不出 a（偏差方向
    与水印相反）。此时借用邻域里已解出的 a：水印是同一层，笔画宽度有限的邻域内 a
    应当连续，借过来就能把这些被压住的像素一起还原，而不是留着水印白雾。

    只认「明显偏离背景」的像素（真内容）；比背景略暗的噪声不动，否则会在笔画周围
    凭空抹黑一圈。
    """
    unreliable = (obs_lum - bg_lum) * polarity < -20.0
    if not np.any(unreliable):
        return a
    a_near = cv2.dilate(a, np.ones((3, 3), np.float32))
    return np.where(unreliable & (a_near > a) & (a_near > 0.08), a_near, a).astype(np.float32)


def _polarity_candidate(obs, bg, zone, polarity):
    """按「水印偏亮(+1) / 偏暗(-1)」两种假设，各自估水印色与逐像素不透明度。

    估色方式：沿偏差方向把水印色「推到饱和」（最先打到 0/255 的那个值）。
    设真实水印色 C0、不透明度 a，则 O-B = a·(C0-B)。只凭一张图无法把 a 与 C0 分开，
    但只要把水印色取成同方向的 C = B + s·(O-B)（s 为饱和倍数），再用 a' = a/s 反解，
    还原结果依然严格等于 B ——「色偏与不透明度」本就耦合，这样取能保证彩色水印
    （红章、彩色 logo）也沿正确方向还原，而不是一律当白色处理。
    """
    dev = obs - bg
    dv = dev.sum(axis=2)
    if polarity > 0:
        pool = zone & (dv > 0.5)
        if int(pool.sum()) < 20:
            return None
        core = pool & (dv >= np.percentile(dv[pool], 60))
    else:
        pool = zone & (dv < -0.5)
        if int(pool.sum()) < 20:
            return None
        core = pool & (dv <= np.percentile(dv[pool], 40))

    d = dev[core].mean(axis=0).astype(np.float32)          # 每通道平均偏差
    bref = bg[core].mean(axis=0).astype(np.float32)         # 该处背景色
    scale = np.inf
    # 每通道还剩多少余量到饱和，取最小的那个作为外推倍数
    for c in range(3):
        if abs(float(d[c])) < 1e-3:
            continue
        room = (255.0 - bref[c]) if d[c] > 0 else bref[c]
        scale = min(scale, max(float(room), 1.0) / abs(float(d[c])))
    if not np.isfinite(scale) or scale <= 0:
        scale = 1.0
    color = np.clip(bref + scale * d, 0.0, 255.0).astype(np.float32)
    return color, projection_alpha(obs, bg, color), core


def _fit_unblend(obs, bg, zone_soft):
    """在给定的背景估计上定方向、搜 (k, p)，返回最优还原图与残差指标。"""
    zone = zone_soft > 0.5
    bg_lum = bg.mean(axis=2)
    obs_lum = obs.mean(axis=2)

    cands = []
    for pol in (1.0, -1.0):
        got = _polarity_candidate(obs, bg, zone, pol)
        if got is None:
            continue
        color, a0, core = got
        a0 = _fill_alpha_over_content(a0, obs_lum, bg_lum, pol)
        core = core & (a0 > 0.10)
        if int(core.sum()) < 80:
            continue
        base_e = float(np.abs(obs_lum - bg_lum)[core].mean())
        if base_e < 1e-6:
            continue
        a = np.clip(s_curve(a0, S_CURVE_P) * zone_soft, 0.0, ALPHA_CAP)
        b = unblend(obs, a, color)
        err = float(np.abs(b.mean(axis=2) - bg_lum)[core].mean())
        ratio = err / base_e
        peak = float(np.percentile(a[core], 95))
        # 偏亮方向判得松一些；偏暗方向收紧：把真实暗内容（黑字、暗部）误判成水印
        # 会直接把画面抹掉，风险远大于「退回修补兜底」的代价。
        ok = ((ratio < ACCEPT_RATIO and peak < LIGHT_PEAK_MAX) if pol > 0
              else (ratio < DARK_RATIO_MAX and peak < DARK_PEAK_MAX))
        cands.append({
            "pol": pol, "color": color, "a0": a0, "core": core, "ok": ok,
            "base_e": base_e, "err": err, "ratio": ratio, "peak": peak, "a": a, "b": b,
        })
    if not cands:
        return None

    if os.environ.get("WM_DEBUG"):
        for c in cands:
            sys.stderr.write(
                "    [pol %+.0f] ratio=%.2f base=%.1f peak=%.2f ok=%s color=%s\n"
                % (c["pol"], c["ratio"], c["base_e"], c["peak"], c["ok"],
                   [int(round(float(v))) for v in c["color"]])
            )

    ok_c = [c for c in cands if c["ok"]]
    pick = min(ok_c, key=lambda c: c["ratio"]) if ok_c else min(cands, key=lambda c: c["ratio"])
    accepted = pick["ok"]
    polarity = pick["pol"]

    # 方向定了，再细化强度 k 与边缘陡峭度 p（S 型陡峭化补偿按像素估 a 带来的软边）
    best = (pick["err"], 1.0, S_CURVE_P, pick["a"], pick["b"])
    if accepted:
        for p in (1.0, S_CURVE_P, 1.6):
            ap = s_curve(pick["a0"], p)
            for k in np.arange(0.70, 1.51, 0.05):
                a = np.clip(ap * float(k) * zone_soft, 0.0, ALPHA_CAP)
                b = unblend(obs, a, pick["color"])
                e = float(np.abs(b.mean(axis=2) - bg_lum)[pick["core"]].mean())
                if e < best[0]:
                    best = (e, float(k), p, a, b)
    err, k, p, a, b = best
    if a is None:
        return None

    # 解混后仍明显比背景「脏」的零散像素：局部修补，只补零星残留，保住纹理。
    # 只针对「仍残留水印方向偏差」的像素，避免把水印底下本该保留的深色内容（文字
    # 笔画、阴影）当成残留一起补掉。
    dev_lum = (obs_lum - bg_lum) * polarity
    bad = (np.abs(b.mean(axis=2) - bg_lum) - np.abs(obs_lum - bg_lum)) > RESID_PATCH
    bad &= (a > 0.15) & (dev_lum > 0)
    if int(bad.sum()) > 40:
        m = cv2.dilate(bad.astype(np.uint8) * 255, np.ones((5, 5), np.uint8))
        res = cv2.inpaint(obs.astype(np.uint8), m, 5, cv2.INPAINT_TELEA)
        patch = res.astype(np.float32)
        b = np.where((m > 0)[..., None], patch, b)

    core = pick["core"]
    after_e = float(np.abs(b.mean(axis=2) - bg_lum)[core].mean())
    info = {
        "ok": accepted,
        "k": round(k, 3),
        "p": round(p, 2),
        "polarity": polarity,
        "color": [int(round(float(c))) for c in pick["color"]],
        "alpha_peak": round(float(np.percentile(a[core], 95)), 3),
        "err": round(after_e, 2),
        "err_base": round(pick["base_e"], 2),
        "ratio": round(after_e / pick["base_e"], 3) if pick["base_e"] > 1e-6 else 99.0,
    }

    # alpha 尖峰裁剪（只影响输出，不参与上面「是否解混成功」的判定）：
    # 单张图里「亮部」和「半透明白字」在数值上无法区分 —— 照片里的高光、白墙、
    # 白衣服会被按像素投影估成偏高的 alpha，一减就成脏斑。上限取「参与解混判定的
    # 那些像素（core）的 95 分位」，再放宽一点：core 是真正符合水印模型的部分，
    # 用它当基准不会被空白区域拉低，也不会误伤整片较实的水印。
    cap = ALPHA_CAP
    if int(core.sum()) >= 64:
        cap = _clamp(float(np.percentile(a[core], 95)) * ALPHA_CAP_MARGIN, 0.02, ALPHA_CAP)
    info["alpha_cap"] = round(cap, 3)
    if cap < ALPHA_CAP and float(a.max()) > cap:
        a = np.minimum(a, cap)
        b = unblend(obs, a, pick["color"])

    return b, a, info


def try_unblend(crop, mask_soft):
    """对涂抹区尝试反 alpha 解混。成功返回 (还原图, alpha, 说明)，否则 (None, 说明)。"""
    h, w = crop.shape[:2]
    obs = crop.astype(np.float32)
    short = min(h, w)

    # 第 1 轮：两个尺度的背景估计各解一次，挑残差更低的尺度。
    # 中值核必须远大于水印笔画宽度，才能真正把水印「吃掉」；而笔画粗细事先不知道，
    # 所以两种尺度都试（细字用小核、粗 logo 用大核），让残差来挑。
    first = []
    for ksize in (_odd_around(short / 22 + 5, 9, 81), _odd_around(short / 8 + 5, 11, 101)):
        bg = cv2.medianBlur(crop, ksize).astype(np.float32)
        got = _fit_unblend(obs, bg, mask_soft)
        if got is None:
            continue
        b, a, info = got
        info["ksize"] = ksize
        first.append((info["ratio"], ksize, b, info))
    if not first:
        return None, {"reason": "no-signal"}
    first.sort(key=lambda c: c[0])
    _r, ksize, b, info = first[0]
    passes = [(b, a, info)]

    # 后续几轮：拿还原图重新估背景，再解一次（背景/不透明度交替求解）。
    # 第一轮只减掉大半水印，中值仍会被剩下的水印抬高 —— 落在中间调背景上的水印
    # 正是这样被低估的（残影的来源）。背景重估后这部分能收敛回来。
    for _ in range(EM_ROUNDS):
        bg = cv2.medianBlur(np.clip(b, 0.0, 255.0).astype(np.uint8), int(ksize)).astype(np.float32)
        got = _fit_unblend(obs, bg, mask_soft)
        if got is None:
            break
        b, a, info = got
        info["ksize"] = ksize
        passes.append((b, a, info))

    # 取最后一个「通过门槛」的结果（收敛轮最准）；都不过就退回修补兜底
    ok_passes = [p for p in passes if p[2].get("ok")]
    if not ok_passes:
        return None, passes[-1][2]
    return ok_passes[-1], ok_passes[-1][2]


# ---- LaMa 修补兜底 ---------------------------------------------------------

def _tighten_mask(img, mask_bin):
    """修补兜底前，把涂抹区收窄到「真正的水印笔画」。

    用户涂抹（尤其是框选）通常比水印大一圈：整框都送去修补，等于让模型重画一整片
    内容，结果就是整块糊掉 —— 这是「不透明水印」最常见的抱怨。其实只有笔画本身的
    信息丢了，笔画之间的内容原样还在，所以只补笔画，画面纹理基本不受影响。

    判据：水印是「压在最上面的一层」，它比它自己的周围亮（暗水印则更暗）一截，
    而且尺度小（笔画细）或自身平坦（半透明底板）。所以用顶帽/黑帽这种「局部高反差」
    来认，而不是拿绝对亮度比大小 —— 后者会把本来就亮的大块实物当水印。
    """
    zone = mask_bin > 0
    if int(zone.sum()) < 256:
        return mask_bin
    lum = img.astype(np.float32).mean(axis=2)
    z_lum = lum[zone]
    p50 = float(np.percentile(z_lum, 50))
    up = float(np.percentile(z_lum, 98)) - p50
    dn = p50 - float(np.percentile(z_lum, 2))
    if max(up, dn) < 20.0:
        # 涂抹区里没有明显偏离的「另一层」，收不出笔画
        return mask_bin
    # 用「局部高反差」而不是「绝对亮度」来认笔画：
    #   水印笔画压在任何背景上都比周围亮（暗水印则更暗）一截，且比核细；
    #   顶帽 = 原图 - 开运算，恰好只留下「细且比周围亮」的结构，与背景本身有多亮
    #   无关。这样既不会把本来就很亮的大块实物（米白外套、白墙）算成水印
    #   （整块入选 → 掩膜巨大 → 修补后一片糊），也不会漏掉压在亮背景上的字
    #   （「防伪」这类压在白墙上的小字以前就是这样漏掉的）。
    ks = _odd_around(min(img.shape[0], img.shape[1]) / 40.0, 17, 41)
    se = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (ks, ks))
    morph = cv2.MORPH_TOPHAT if up >= dn else cv2.MORPH_BLACKHAT
    resp = cv2.morphologyEx(img, morph, se).astype(np.float32).mean(axis=2)
    thr = max(0.30 * max(up, dn), 10.0)
    wm = (resp > thr) & zone
    if not np.any(wm):
        return mask_bin

    wm8 = wm.astype(np.uint8)
    # 闭运算补掉笔画内部的小洞（粗笔画中间常有反光/渐变）；核要小，
    # 大核会把相邻两行字连成一条，后面就没法按笔画尺度处理了
    wm8 = cv2.morphologyEx(wm8, cv2.MORPH_CLOSE, np.ones((3, 3), np.uint8))
    # 去掉零星噪点：连通块太小的一律不要，否则修补后满屏小黑点
    n, labels, stats, _cc = cv2.connectedComponentsWithStats(wm8, connectivity=8)
    if n <= 1:
        return mask_bin
    keep_lut = (stats[:, cv2.CC_STAT_AREA] >= 25).astype(np.uint8)
    keep_lut[0] = 0
    keep = keep_lut[labels].astype(bool)

    # 半透明「底板」：像「陆洁」这种名字条、红色徽标底，是压在画面上的一块实心色片，
    # 笔画擦掉了底板还留着，肉眼就是一块洗不掉的灰方块。特征：尺度比笔画大、
    # 整体比周围亮（或暗）一截、自身平坦无纹理 —— 用「大核中值」当周围环境的参考。
    kp = _odd_around(min(img.shape[0], img.shape[1]) / 12.0, 61, 151)
    big_plate = np.zeros(img.shape[:2], np.uint8)
    if int(zone.sum()) >= 40000:  # 只在大范围涂抹时启用，小框按笔画处理即可
        med = cv2.medianBlur(img, kp).astype(np.float32).mean(axis=2)
        dev = lum - med
        mu = cv2.blur(lum, (9, 9))
        mu2 = cv2.blur(lum * lum, (9, 9))
        std = np.sqrt(np.maximum(mu2 - mu * mu, 0.0))
        plate = (np.abs(dev) > max(0.16 * max(up, dn), 18.0)) & (std < 9.0) & zone
        plate = cv2.morphologyEx(plate.astype(np.uint8) * 255, cv2.MORPH_CLOSE, np.ones((7, 7), np.uint8))
        plate = cv2.morphologyEx(plate, cv2.MORPH_OPEN, np.ones((3, 3), np.uint8))
        np_n, np_lb, np_st, _npc = cv2.connectedComponentsWithStats(plate, connectivity=8)
        for i in range(1, np_n):
            if np_st[i, cv2.CC_STAT_AREA] >= 900:
                big_plate[np_lb == i] = 255
    keep = keep | (big_plate > 0)

    # 保护照片里的实物：水印笔画是「同一种颜色」，金属纽扣/拉链头这类带反射的彩色
    # 块状物颜色明显偏离水印主色，涂抹框把它们套进来时不要跟着一起抹掉。
    # 判据 = 与涂抹区里「最极端那部分像素」的颜色距离 + 块状（细长的分隔条/笔画不动），
    # 这样红色印章这类彩色水印也照样保留（它自己就是主色）。
    c_est = img[wm8 > 0].reshape(-1, 3).astype(np.float32).mean(axis=0) if np.any(wm8) else None
    hsv = cv2.cvtColor(img, cv2.COLOR_BGR2HSV)
    if c_est is not None:
        for i in range(1, n):
            if not keep_lut[i]:
                continue
            cw_i = int(stats[i, cv2.CC_STAT_WIDTH])
            ch_i = int(stats[i, cv2.CC_STAT_HEIGHT])
            if min(cw_i, ch_i) < 12 or max(cw_i, ch_i) / float(max(1, min(cw_i, ch_i))) > 3.0:
                continue  # 细长 → 更像笔画/分隔条，保留
            comp = labels == i
            mean_col = img[comp].reshape(-1, 3).astype(np.float32).mean(axis=0)
            dist = float(np.linalg.norm(mean_col - c_est))
            sat = float(hsv[..., 1][comp].mean())
            if dist > 45.0 and sat >= 45.0:
                keep[comp] = 0

    cov = float(keep.sum()) / float(zone.sum())
    if cov < 0.01 or cov > 0.80:
        # 几乎收不出笔画，或者收完和原来差不多：没有收窄的余地，按原区域修补
        return mask_bin
    return (keep * 255).astype(np.uint8)


def _solidify_mask(mask_bin, legacy=False):
    """把收窄后的掩膜「做实」：小块补凸包，再外扩一圈。

    修补模型对「贴着水印字形挖出来的薄孔」补得很差：孔的边界本身就是水印的亮像素，
    模型会顺着这个边界把亮度延续进洞里，补完只剩一层淡淡的字形残影 —— 看起来就是
    「根本没去掉」。把孔做成形状完整、边界落在干净背景上的实心块，模型才补得干净。

    小范围涂抹（logo、小字）按块补凸包，外扩半径跟着笔画尺度走；
    大范围涂抹（整条信息带）里常有 90px 高的大字，补凸包等于把一大片背景一起挖掉，
    修补后必然糊，所以这类大块只做小幅外扩。
    """
    n, labels, stats, _cc = cv2.connectedComponentsWithStats(mask_bin, connectivity=8)
    if n <= 1:
        return mask_bin
    out = np.zeros_like(mask_bin)
    sizes = []
    for i in range(1, n):
        area = int(stats[i, cv2.CC_STAT_AREA])
        if area < 20:
            continue
        comp = (labels == i).astype(np.uint8) * 255
        big = max(int(stats[i, cv2.CC_STAT_WIDTH]), int(stats[i, cv2.CC_STAT_HEIGHT])) > 72
        if legacy or not big:
            cnts, _ = cv2.findContours(comp, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
            hulls = [cv2.convexHull(c) for c in cnts if cv2.contourArea(c) >= 15.0]
            if hulls:
                hull_area = float(sum(cv2.contourArea(h) for h in hulls))
                if hull_area <= 3.0 * float(area):
                    cv2.fillPoly(out, hulls, 255)
                    sizes.append(min(int(stats[i, cv2.CC_STAT_WIDTH]), int(stats[i, cv2.CC_STAT_HEIGHT])))
                    continue
        out[comp > 0] = 255
    if not np.any(out):
        return mask_bin
    if legacy:
        r = int(round(0.25 * float(np.median(sizes)))) if sizes else 4
        r = int(_clamp(r, 3, 6))
        return cv2.dilate(out, np.ones((2 * r + 1, 2 * r + 1), np.uint8))
    # 外扩刚好盖住抗锯齿边和 JPEG 振铃：太小会留淡影，太大整片糊
    return cv2.dilate(out, np.ones((11, 11), np.uint8))


def _expand_to_clean(img, mask_bin, max_steps=6, step=3):
    """把小范围涂抹的孔往外扩到「边界上不再压着水印」为止。

    小徽标这类水印常常带一圈浅浅的描边/底板，用户框的时候往往只框到文字，孔沿正好
    切在描边上：修补完描边还留着半个圈，看起来就是「没擦干净」。所以看边界这一圈
    还有没有明显偏离背景的像素，有就整圈外扩，最多 18px。
    """
    lum = img.astype(np.float32).mean(axis=2)
    kp = _odd_around(min(img.shape[0], img.shape[1]) / 12.0, 61, 151)
    dev = lum - cv2.medianBlur(img, kp).astype(np.float32).mean(axis=2)
    out = mask_bin.copy()
    for _ in range(max_steps):
        ring = (cv2.dilate(out, np.ones((3, 3), np.uint8)) > 0) & (out == 0)
        if int(ring.sum()) == 0:
            break
        # 背景本身就有纹理时（草地、衣服）dev 也会大，用「占比」判断而不是「有没有」
        if float((np.abs(dev[ring]) > 8.0).mean()) < 0.22:
            break
        out = cv2.dilate(out, np.ones((2 * step + 1, 2 * step + 1), np.uint8))
    return out


def _tile_starts(lo, hi, stride):
    """覆盖 [lo, hi] 的窗口起点序列（步长 stride，最后一段对齐到 hi）。"""
    starts = []
    s = lo
    while s + stride <= hi:
        starts.append(s)
        s += stride
    starts.append(max(lo, hi - stride + 1))
    return starts


def _crop_pad(arr, x0, y0, x1, y1, fill=0):
    """裁剪任意（可能越界）的窗口；越界部分按镜像补齐（mask 用 0 补）。"""
    h, w = arr.shape[:2]
    left, top = max(0, -x0), max(0, -y0)
    right, bottom = max(0, x1 - w), max(0, y1 - h)
    crop = arr[max(0, y0):min(h, y1), max(0, x0):min(w, x1)]
    if left or top or right or bottom:
        mode = cv2.BORDER_REPLICATE if fill is None else cv2.BORDER_CONSTANT
        crop = cv2.copyMakeBorder(crop, top, bottom, left, right, mode, value=fill)
    return crop


def _lama_run(sess, in_img, in_mask, win, mwin):
    """对一张 512×512 输入跑一次推理，返回同尺寸结果（uint8）。"""
    img_blob = np.ascontiguousarray((win.astype(np.float32) / 255.0).transpose(2, 0, 1)[None])
    mask_blob = np.ascontiguousarray((mwin > 0).astype(np.float32)[None, None])
    out = sess.run(None, {in_img: img_blob, in_mask: mask_blob})[0]
    res = np.transpose(out[0], (1, 2, 0))
    return np.clip(res, 0.0, 255.0).astype(np.uint8)


def lama_inpaint(img, mask_bin, model_path, progress):
    """修补兜底：按 512 窗口在**原生分辨率**上分块推理，再羽化拼回。

    模型输入死定 512×512：把整块区域缩到 512 再放大回来，细笔画会被压成几像素，
    模型只能补出一片低频色块（「糊」的根源）。改成分块后每一块都是 1:1，笔画在原
    分辨率下进模型，补出来的纹理就细。块与块之间留 25% 重叠，重叠区只取「离窗口
    中心最近」的那一块的结果（锥形权重选块，不做多块平均，否则两次幻觉叠加又变糊）。
    """
    import onnxruntime as ort  # noqa: E402  延迟加载：解混成功时根本不需要它

    progress(0.35, "预处理")
    h, w = img.shape[:2]
    ys, xs = np.where(mask_bin > 0)
    bx0, bx1 = int(xs.min()), int(xs.max())
    by0, by1 = int(ys.min()), int(ys.max())

    size = LAMA_SIZE
    stride = size * 3 // 4
    sx = _tile_starts(bx0, bx1, stride)
    sy = _tile_starts(by0, by1, stride)
    windows = [(cx, cy) for cy in sy for cx in sx]

    progress(0.45, "载入模型")
    sess = ort.InferenceSession(model_path, providers=["CPUExecutionProvider"])
    in_img = sess.get_inputs()[0].name
    in_mask = sess.get_inputs()[1].name

    if len(windows) > MAX_TILES:
        # 区域实在太大：分块会跑很久，退回整区单次推理（旧行为），只保证能出结果
        return _lama_whole(sess, in_img, in_mask, img, mask_bin, progress)

    half = size // 2
    # 拼接权重：块中间取 1，靠近窗口边缘（重叠带）余弦衰减到 0。
    # 它只决定「多个窗口重叠时谁说了算」，不决定「改多少」——是否替换由 mask 决定，
    # 否则贴在水印上的像素刚好落在窗口边缘时会被权重压成几乎不改。
    taper = max(8, (size - stride) // 2)
    ramp = np.ones(size, np.float32)
    ramp[:taper] = np.hanning(2 * taper)[:taper]
    ramp[size - taper:] = ramp[:taper][::-1]
    weight_win = ramp[:, None] * ramp[None, :]

    acc = np.zeros((h, w, 3), np.float32)
    best = np.zeros((h, w), np.float32)
    n = len(windows)
    for i, (cx, cy) in enumerate(windows):
        progress(0.45 + 0.30 * (i + 1) / n, "修复中")
        # 每块负责 [cx, cx+stride) × [cy, cy+stride)，窗口以它为中心取 512×512
        wx0 = cx + stride // 2 - half
        wy0 = cy + stride // 2 - half
        win = _crop_pad(img, wx0, wy0, wx0 + size, wy0 + size, fill=None)
        mwin = _crop_pad(mask_bin, wx0, wy0, wx0 + size, wy0 + size, fill=0)
        if win.shape[0] != size or win.shape[1] != size:
            win = cv2.resize(win, (size, size), interpolation=cv2.INTER_NEAREST)
            mwin = cv2.resize(mwin, (size, size), interpolation=cv2.INTER_NEAREST)
        res = _lama_run(sess, in_img, in_mask, win, mwin)

        wgt = weight_win

        gy0, gy1 = wy0, wy0 + size
        gx0, gx1 = wx0, wx0 + size
        iy0, iy1 = max(0, gy0), min(h, gy1)
        ix0, ix1 = max(0, gx0), min(w, gx1)
        if iy0 >= iy1 or ix0 >= ix1:
            continue
        oy0, ox0 = iy0 - gy0, ix0 - gx0
        sl = (slice(iy0, iy1), slice(ix0, ix1))
        wsl = (slice(oy0, oy0 + (iy1 - iy0)), slice(ox0, ox0 + (ix1 - ix0)))
        sub = wgt[wsl]
        bsub = best[sl]
        upd = sub > bsub  # 重叠区只认「离窗口中心最近」的那一块，避免多块结果平均成糊
        if np.any(upd):
            acc_view = acc[sl]
            acc_view[upd] = res[wsl].astype(np.float32)[upd]
            bsub[upd] = sub[upd]
            best[sl] = bsub

    touched = best > 0
    out = img.copy()
    if np.any(touched):
        patched = img.copy()
        patched[touched] = np.clip(acc[touched], 0.0, 255.0).astype(np.uint8)
        patched = _unsharp(patched)
        # 替换强度只看 mask（羽化后），保证笔画处一定是修好的
        alpha = (cv2.GaussianBlur(mask_bin, (5, 5), 0).astype(np.float32) / 255.0)[..., None]
        out = (img.astype(np.float32) * (1.0 - alpha) + patched.astype(np.float32) * alpha).astype(np.uint8)
    return out


def _lama_whole(sess, in_img, in_mask, img, mask_bin, progress):
    """整区单次推理（旧行为）：区域太大时的兜底，512 缩放会有平滑感。"""
    progress(0.55, "修复中")
    h, w = img.shape[:2]
    ys, xs = np.where(mask_bin > 0)
    bx0, bx1 = int(xs.min()), int(xs.max())
    by0, by1 = int(ys.min()), int(ys.max())
    bw, bh = bx1 - bx0 + 1, by1 - by0 + 1
    margin = int(round(0.35 * max(bw, bh)))
    x0 = max(0, bx0 - margin)
    y0 = max(0, by0 - margin)
    x1 = min(w, bx1 + margin + 1)
    y1 = min(h, by1 + margin + 1)
    crop = img[y0:y1, x0:x1]
    cmask = mask_bin[y0:y1, x0:x1]
    ch, cw = crop.shape[:2]

    size = LAMA_SIZE
    scale = size / max(ch, cw)
    nh, nw = max(1, round(ch * scale)), max(1, round(cw * scale))
    inter = cv2.INTER_AREA if scale < 1 else cv2.INTER_CUBIC
    crop_r = cv2.resize(crop, (nw, nh), interpolation=inter)
    mask_r = cv2.resize(cmask, (nw, nh), interpolation=cv2.INTER_NEAREST)
    px = (size - nw) // 2
    py = (size - nh) // 2
    canvas = np.zeros((size, size, 3), np.uint8)
    mcanvas = np.zeros((size, size), np.uint8)
    canvas[py:py + nh, px:px + nw] = crop_r
    mcanvas[py:py + nh, px:px + nw] = mask_r

    res512 = _lama_run(sess, in_img, in_mask, canvas, mcanvas)
    res_crop_r = res512[py:py + nh, px:px + nw]
    res_crop = cv2.resize(res_crop_r, (cw, ch), interpolation=cv2.INTER_CUBIC)
    res_full = img.copy()
    res_full[y0:y1, x0:x1] = _unsharp(res_crop)

    mask_blur = cv2.GaussianBlur(mask_bin, (5, 5), 0)
    alpha = (mask_blur.astype(np.float32) / 255.0)[:, :, None]
    return (img * (1.0 - alpha) + res_full * alpha).astype(np.uint8)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True)
    ap.add_argument("--strokes", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--model", required=True)
    args = ap.parse_args()

    t0 = time.time()

    def progress(pct, label, name=""):
        emit({"t": "p", "pct": pct, "label": label, "name": name})

    img = read_image(args.src)
    if img is None:
        emit({"t": "done", "status": "err", "message": "图片无法读取"})
        return 1
    h, w = img.shape[:2]

    try:
        with open(args.strokes, "r", encoding="utf-8") as f:
            strokes = json.load(f)
        if not isinstance(strokes, list):
            strokes = []
    except (OSError, ValueError):
        strokes = []

    mask = build_mask(img.shape, strokes)
    if mask.max() == 0:
        emit({"t": "done", "status": "err", "message": "未涂抹或框选任何区域"})
        return 1

    progress(0.10, "分析水印")

    # 涂抹区按 mask 包围盒外扩一圈：解混只需要略多一点上下文，
    # 修补兜底（LaMa）需要更多周边纹理，故外扩量沿用旧版尺度。
    ys, xs = np.where(mask > 0)
    bx0, bx1 = int(xs.min()), int(xs.max())
    by0, by1 = int(ys.min()), int(ys.max())
    bw, bh = bx1 - bx0 + 1, by1 - by0 + 1
    margin = int(round(0.45 * max(bw, bh)))
    x0 = max(0, bx0 - margin)
    y0 = max(0, by0 - margin)
    x1 = min(w, bx1 + margin + 1)
    y1 = min(h, by1 + margin + 1)

    crop = img[y0:y1, x0:x1]
    cmask = mask[y0:y1, x0:x1]
    # 涂抹边界做轻微羽化：解混后 a→0 处本身就等于原像素，羽化只影响边缘过渡
    mask_soft = cv2.GaussianBlur(cmask.astype(np.float32), (7, 7), 0) / 255.0

    mode = "inpaint"
    out_img = None
    info = {}

    zone_area = int((mask > 0).sum())
    progress(0.30, "估算水印层")
    if zone_area <= 20000:
        # 小范围涂抹：直接整块修补。解混在这种小徽标上经常「判过但擦不净」——
        # 底板是低 alpha、文字是高 alpha（常顶到 cap），一个 cap 两边都伺候不好，
        # 结果就是一层淡淡的字形。整块补更干净，背景也够简单。
        got, reason = None, {"reason": "small-zone"}
    else:
        got, reason = try_unblend(crop, mask_soft)
    if got is not None:
        b, a, info = got
        progress(0.80, "还原背景")
        # 解混结果直接贴回：a=0 处还原式恒等于原像素，不会出现拼接痕迹
        full = img.copy()
        full[y0:y1, x0:x1] = np.clip(b, 0, 255).astype(np.uint8)
        out_img = full
        mode = "unblend"

    if out_img is None:
        # 兜底：水印接近不透明 / 背景过于复杂 / 没检测到可还原的半透明层。
        zone_area = int((mask > 0).sum())
        if zone_area <= 20000:
            # 小范围涂抹（徽标、小字）：用户就是把这一小块圈出来要去掉，
            # 直接补整块最干净；收窄成笔画反而会把描边/底板切成半截留成环。
            # 只需把孔外扩到「边界上没有水印像素」为止。
            mask_tight = _expand_to_clean(img, mask)
        else:
            # 大范围涂抹：必须先收窄到真正的水印笔画（只补笔画本身），
            # 再把笔画「做实」成边界干净的块（薄孔会让模型把字形补成一层淡影）。
            mask_tight = _tighten_mask(img, mask)
            mask_tight = _solidify_mask(mask_tight)
        info = dict(reason or {})
        info["mask_tight"] = round(float((mask_tight > 0).sum()) / max(1, float((mask > 0).sum())), 3)
        mask_d = mask_tight
        try:
            out_img = lama_inpaint(img, mask_d, args.model, progress)
        except ImportError as exc:  # noqa: BLE001
            sys.stderr.write("onnxruntime load failed: {}\n".format(exc))
            emit({"t": "done", "status": "error",
                  "message": "图像运行时加载失败：缺少系统运行库或 CPU 不支持，请联系支持"})
            return 2
        except Exception as exc:  # noqa: BLE001
            emit({"t": "done", "status": "err", "message": "模型加载或推理失败：{}".format(exc)})
            return 1
        mode = "inpaint"

    progress(0.90, "写出结果")
    out_dir = os.path.dirname(args.out)
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    if not write_image(args.out, out_img):
        emit({"t": "done", "status": "err", "message": "结果写出失败"})
        return 1

    emit(
        {
            "t": "done",
            "status": "ok",
            "out": args.out,
            "seconds": round(time.time() - t0, 1),
            "mode": mode,
            "info": info,
        }
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
