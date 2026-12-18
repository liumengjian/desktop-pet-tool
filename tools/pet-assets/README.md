# 桌宠素材生成与抠像管线

`ui/pets/<id>/` 下的运行时素材统一为：

- `rest.webp`：512×512 透明静帧，1024 设计画布（主体高 800、脚底锚点居中 `(512, 952)`）缩放而来。
- `<action>.webm`：512×512、24fps、VP9 + alpha（`yuva420p`），动作包括
  `idle`（循环）、`greet`、`happy`、`sad`、`angry`（循环）、`yawn`、`work`（循环）、
  `sleep`、`sleep_loop`（循环）、`wake`（= `sleep` 倒放）。

## 1. 生成绿幕素材

用 CodeBuddy CLI 的 `ImageGen` / `VideoGen` 工具（模型 `kling-image-v4` /
`kling-video-v4`）生成纯绿色背景（`#00b140`）的静帧与动作视频。

长提示词直接作为命令行参数容易被 `.cmd` 批处理拆坏，先写入 UTF-8 文本文件再通过 stdin 传给 CLI：

```powershell
$prompt = Get-Content -LiteralPath prompt.txt -Raw -Encoding UTF8
$prompt | & "D:\nodejs\node.exe" "D:\nodejs\node_modules\@tencent-ai\codebuddy-code\bin\codebuddy" `
  -p -y --add-dir 'E:/project/desktop-pet-tool'
```

动作视频统一把绿幕端坐主图作为 `first_frame`（固定机位，避免参考图模式的推拉变焦）；
`sleep` 用「端坐首帧 + 底部对齐后的蜷睡尾帧」，`sleep_loop` 用底对齐蜷睡静帧作为首帧。

## 2. 抠像

依赖：Python 3.13（numpy、opencv-python、Pillow）+ ffmpeg（默认取
`E:\project\overseas-social-tool\node_modules\ffmpeg-static\ffmpeg.exe`，可用 `FFMPEG` 覆盖）。

```powershell
$py = 'C:\Users\Administrator\AppData\Local\Programs\Python\Python313\python.exe'
$assets = 'E:\project\desktop-pet-tool\tools\pet-assets'

# 静帧：输出 rest.png（1024 画布）与 rest.webp（512 运行时）
& $py "$assets\key_still.py" raw\jianzhou\jianzhou-rest-greenscreen.png ..\ui\pets\jianzhou

# 动作：--align-from 用主图把比例和脚底锚点对齐到 rest.webp
& $py "$assets\key_video.py" raw\jianzhou\idle.mp4 ..\ui\pets\jianzhou\idle.webm `
  --align-from raw\jianzhou\jianzhou-rest-greenscreen.png --pingpong
& $py "$assets\key_video.py" raw\jianzhou\sleep.mp4 ..\ui\pets\jianzhou\sleep.webm `
  --align-from raw\jianzhou\jianzhou-rest-greenscreen.png
& $py "$assets\key_video.py" raw\jianzhou\sleep.mp4 ..\ui\pets\jianzhou\wake.webm `
  --align-from raw\jianzhou\jianzhou-rest-greenscreen.png --reverse
& $py "$assets\key_video.py" raw\jianzhou\sleep_loop.mp4 ..\ui\pets\jianzhou\sleep_loop.webm `
  --align-from raw\jianzhou\jianzhou-rest-greenscreen.png --anchor-bottom --anchor-x 264 --pingpong
# 其余一次性动作（greet/happy/sad/yawn）只传 --align-from；循环动作 work 额外加 --pingpong
```

循环动作（`idle` / `angry` / `work` / `sleep_loop`）用 `--pingpong` 做正放 + 倒放，
首尾严格无缝；`wake` 用 `--reverse` 倒放 `sleep`。`sleep_loop` 用自己的首帧做底部锚点
（`--anchor-bottom --anchor-x 264`），保证与 `sleep` 末帧的蜷睡位置一致。

`raw/jianzhou/` 只保留两个绿幕参考图（`jianzhou-rest-greenscreen.png`、
`jianzhou-sleep-ref-aligned.png`）和 9 条动作原片（`idle/greet/happy/sad/angry/yawn/work/sleep/sleep_loop.mp4`），
运行时 11 个文件在 `ui/pets/jianzhou/`。

抠像算法集中在 `key_common.py`：色度距离（`CD_MAX=0.17`）判背景、只保留四边连通的背景与
最大前景连通块、边界软 alpha（视频 sigma 1.2 避免锯齿）、边缘颜色向内部前景净化、
全局与边缘去绿溢；`dark_green` 仅允许出现在贴近明确绿幕背景的区域，避免把深色鼻头误判成背景。

## 3. 前端接入

新增宠物需要同时改：

- `ui/settings.html` 的 `PETS` 卡片列表（缩略图 `pets/<id>/rest.webp`、名称/描述 i18n key）；
- `ui/renderer.js` 的 `PET_IDS`；
- `ui/i18n.js` 中英文案；
- `src-tauri/src/lib.rs` 的 `pet_id` 注释。

`PetPlayer` 会固定读取 `ui/pets/<id>/rest.webp` 以及 `PET_ACTIONS` 中列出的 10 个动作文件名，
新宠物只要素材文件名一致即可直接接入。