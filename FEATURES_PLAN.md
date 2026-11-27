# 本轮需求 · 落地方案

## 实现进度（2026-11-26）

| 编号 | 状态 | 说明 |
|---|---|---|
| A 水印弹窗放大 | ✅ 已完成 | 维持球边气泡；视口 420→500、气泡 380→460、画布 220→320；`DESIGN_W/MAIN_W/tauri.conf` 同步。 |
| B onnxruntime DLL 报错 | ✅ 已完成 | 随包补齐 `msvcp140 / msvcp140_1 / msvcp140_atomic_wait / msvcp140_codecvt_ids`；两个脚本 `_add_dll_directory` 登记 deps/capi/python 目录并并入 PATH；ort 导入失败返回可读终行。 |
| C 大面积水印模糊 | ✅ 已完成（不提示） | 局部上下文裁剪送模型（避免整张压到 512）、等比矩形填充防拉伸、修复区 unsharp 锐化；不做任何模糊提示。 |
| D 图片转 Word | ✅ 已完成 | 新模块 `album`：多选图片、10×10 网格选行列、横/纵排列；纯 Rust 拼 docx 表格嵌图；布局写入配置记忆；菜单/气泡/i18n 已接线；`cargo check` 通过、JS 语法通过。 |
| E 证件信息提取 → Excel | 🟡 代码完成，待模型就位 | 后端模块 `idcard`（选文件/校验/拉起 sidecar/汇总出表，`rows_to_xlsx`）；脚本 `idcard_ocr.py`（PP-OCRv4 det+rec，本机推理，七类证件识别与字段解析，身份证可从号码反推生日/性别）；气泡/菜单/i18n 已接线；`cargo check` 通过、JS 语法通过。**阻塞**：COS 上还没有 OCR 模型包与 manifest 哈希。 |
| F 桌面便签 + 快捷键 | ⬜ 待动工 | 设计见第 6 节；关闭方式：**悬浮显示右上角关闭按钮，离开隐藏**。已核对：windows 0.59 Gdi 提供 `GetDC/CreateCompatibleDC/CreateCompatibleBitmap/BitBlt/GetDIBits/DeleteObject`，可走既有 windows crate，不新增截屏依赖。 |

### 待部署 / 待确认
- E 需要先在 COS `idcard-models/pack/` 放置：`ch_PP-OCRv4_det_infer.onnx`、`ch_PP-OCRv4_rec_infer.onnx`、`ppocr_keys_v1.txt`，并补 `manifest.json`（name/sha256/bytes）；onnxruntime 复用 `face-deps-v1.zip`。模型就位后需用真实证件样片调 OCR 解析与字段正则。
- 证件类型固定七类：身份证 / 护照 / 赴台证 / 港澳通行证 / 军官证 / 台胞证 / 回乡证；Excel 表头：游客姓名 性别 出生日期 证件类型 证件号码 国籍 年岁（周岁，Rust 按生日推算，国籍缺省中国）。
- B 的 CRT DLL 已进安装包资源目录；旧机器升级后随新版安装包补齐，无需改 COS。

---

# 原始方案（待拍板后动工）

> 参照 `WATERMARK_PLAN.md` 惯例：先给诊断与方案，确认路线后再改源码。
> 现状技术栈：Tauri 2 + 原生 JS 前端（`ui/`），Rust 主进程，内嵌 Python sidecar（cv2 / numpy / fitz / python-docx），onnxruntime 按 face / watermark 同一套「首用下载 + 哈希校验 + 本地缓存」链路。

## 0. 输入

- 图一（报错截图）：`ImportError: DLL load failed while importing onnxruntime_pybind11_state: 找不到指定的模块。` 大部分电脑正常，少部分报错。
- 图二（大面积水印）：底部整条姓名 / 时间 / 日期 / 地点 / 品牌水印，去除后模糊。
- 三项新功能，均要求做成**独立菜单项**：图片集合转 Word、批量证件信息提取生成表格、桌面便签（截屏置顶 + 可录制快捷键）。

## 1. 诊断结论

### 1.1 图一：onnxruntime DLL 加载失败（部分电脑）

**调用链**：内嵌 Python → `sys.path` 叠加 `WM_DEPS / FACE_DEPS` → `import onnxruntime` → 加载 `onnxruntime.dll` 及其 VC++ CRT 依赖。

**根因判断**：

- 随包 `binaries/pdfconv/python/` 目录里只有 `vcruntime140.dll`、`vcruntime140_1.dll`，**缺 `msvcp140.dll`**。onnxruntime.dll 依赖 VC++ 运行库（vcruntime140 / vcruntime140_1 / msvcp140）。开发机、装过其它软件的机器 System32 已有 msvcp140；干净 / 精简系统没有 → `LoadLibrary` 报 126「找不到指定的模块」。这与「大部分正常、少部分报错」的现象吻合。
- 次要因素：两个脚本（`watermark_erase.py`、`face_match.py`）在 import onnxruntime 前**没有** `os.add_dll_directory` 登记 ort 的 capi 目录，DLL 搜索依赖包内 `__init__` 自身处理；个别环境 PATH 受限时会失效。
- 极老 CPU 缺 AVX 指令集也可能加载失败（表现更接近非法指令，而非 126，现场用 diag 日志区分）。
- 下载解压损坏会**所有机器**复现，与本次现象不符，排除为主因。

**修复（不引入新 Rust 依赖）**：

1. 把 x64 `msvcp140.dll`（按需含 `msvcp140_1.dll` / `msvcp140_atomic_wait.dll` / `msvcp140_codecvt_ids.dll`，以 onnxruntime.dll 实际 `dumpbin /dependents` 结果为准）放入 `binaries/pdfconv/python/`，与 `vcruntime140.dll` 同目录。`tauri.conf.json` 的 resources 已打包该目录，**无需改 COS**。
2. 脚本侧：`_prepend` 叠加目录后，对 deps 目录及其 `capi` 子目录调用 `os.add_dll_directory`，并追加进 `PATH`，然后再 import onnxruntime。
3. 导入 / 建会话失败兜底：`try/except` 包住，终行 `message` 可读化（「图像运行时加载失败：缺少系统运行库或 CPU 不支持，请联系支持」），stderr 尾部照旧带回诊断。
4. 关键步骤写 diag 日志（现有 `diag()` 链路），方便现场区分 126 / 指令集 / 解压损坏。

### 1.2 图二：大面积水印去除后模糊

**结论**：被水印盖住的像素已从原图消失，任何修复模型都无法还原不存在的细节，只能按周边纹理推测填充；遮罩面积越大、背景越复杂，推测结果越平滑模糊。这是 inpainting 的能力上限，不是 bug。

**可缓解档位**（默认建议 B）：

- **A 仅提示**：mask 面积占比 > 阈值（约 12%）时，前端 / 结果行提示「大面积为模型推测填充，可能模糊」。
- **B（默认）提示 + 双引擎 + 后处理**：增加 OpenCV Telea 传统修复（`cv2.inpaint`，零新依赖）作为可切换 / 兜底；对修复区做轻度锐化（unsharp mask）；大面积时给提示。
- **C 换更强修复模型**：体积与 CPU 耗时明显上升，二期再议。
- 实务建议：图二这种底部整条水印，**裁切条带**比修复更干净；二期可在气泡里加「裁剪保留区」入口。

## 2. 任务总览

| 编号 | 需求 | 形态 | 后端路线 | 状态 |
|---|---|---|---|---|
| A | 水印弹窗放大 | 前端常量 / CSS | 无 | 待拍板方案 |
| B | DLL 报错修复 | 打包资源 + 脚本加固 | 无新依赖 | 待动工 |
| C | 大面积模糊对策 | 脚本 + 提示 | 无新依赖 | 默认 B 档 |
| D | 图片集合转 Word | 独立菜单项 + 气泡 | 纯 Rust 生成 docx | 待动工 |
| E | 证件信息提取 → Excel | 独立菜单项 + 气泡 | OCR 路线待定 | **阻塞于选型** |
| F | 桌面便签 + 快捷键 | 独立菜单项 + 钉窗 + 设置项 | Win32 / clipboard-rs | 待动工 |

## 3. 任务 A：水印弹窗放大

**现状尺寸**：`.wm-bubble` 宽 380；`.wm-canvas-wrap` 高 220；`WM_W=420`、`WM_MAX_H=508`；主窗口设计视口 420×620（`DESIGN_W/H`、`MAIN_W/H`、`tauri.conf.json`）。

两个方案：

- **方案①（推荐，改动小）**：维持球边气泡，把视口宽度从 420 提到约 500，wm 气泡宽到约 460、画布高约 320。其它气泡固定宽右对齐，不受影响。涉及 `DESIGN_W`、`MAIN_W`、`tauri.conf` width、`WM_W / WM_MAX_H`、CSS。
- **方案②**：水印编辑器改成独立无边框 / 可缩放窗口（比照 settings 窗口链路），画布空间更大；改动大于①，且与现有球边交互不一致。

## 4. 任务 D：图片集合转 Word

**入口**：右键菜单独立项「图片转 Word」（id `img2word`），与文档工具 / 人脸比对同级；左键复用 `last_tool` 链路自动接入。

**前端气泡**（对照 `faceBubble` 结构）：

- 多选图片入队（复用多选对话框思路，过滤图片扩展名）；列表展示缩略图 / 文件名 / 移出。
- 布局选择器：仿 Word 插入表格的网格选择器，hover 选 R 行 × C 列（上限如 6×6）；排列方向二选一：**横向**（先行后列，一行填满再换行）/ **纵向**（先列后行）。
- 开始 → 进度（复用 docs-progress 通道模式）→ 完成页：产物 docx + 打开临时文件夹。

**后端**：

- 新模块 `src-tauri/src/album/mod.rs`（或挂 docs 子模块）；命令 `album_pick` / `album_start { paths, cols, rows, direction }` / `album_cancel` / `album_open_outdir`。
- docx 生成走纯 Rust：复用 `office_write` 的 XML 转义、zip 打包链路；新建 R×C 表格，单元格内图片按单元格宽高比 contain 适配；图片用 `image` crate 解码、缩放后编入 `word/media`；A4 页边距、单元格内边距给默认值。
- 产物落 `resolve_output_dir` 统一临时目录。
- i18n：`album.*` 中英双份补齐。

**边界**：v1 不加图片标题 / 注释、不加页眉页脚；顺序按选择列表顺序。

## 5. 任务 E：证件信息提取 → Excel（阻塞于 OCR 路线）

**表头固定**：游客姓名 / 性别 / 出生日期 / 证件类型 / 证件号码 / 国籍 / 年岁。

**年岁**：按出生日期算**周岁**（距今整年数，生日未到减 1），公历。

**输入解析**（图片 / PDF / Word 批量上传）：

- PDF：fitz 逐页渲染或抽取内嵌图（参考现有 `pdf_extract` 链路）。
- Word：sidecar 脚本用 python-docx 抽取内嵌图（新增）。
- 图片：直接入队。

**OCR 路线（已定）**：本地 ONNX，模型放 COS 首用下载，不联网识别、证件信息不出本机。候选模型包（仿 face-deps 链路，manifest 回填 sha256/bytes）：

| 文件 | 说明 | 参考体积 |
|---|---|---|
| `ch_PP-OCRv4_det_infer.onnx` | 文本检测（DB） | ~5MB |
| `ch_PP-OCRv4_rec_infer.onnx` | 中文识别（mobile，平衡）；追求识别率可换 server 版 rec | ~100MB |
| `ppocr_keys_v1.txt` | 中文字典（6625 字） | ~30KB |

**OCR 路线分叉**：

| 路线 | 说明 | 优点 | 代价 / 风险 |
|---|---|---|---|
| ① 本地 ONNX OCR（默认建议） | PP-OCRv4 检测 + 识别 ONNX + 中文字典，首用下载约 30–50MB，缓存 / 校验复用 face / watermark 同一套 models 链路；sidecar 新脚本 `idcard_ocr.py`，复用 onnxruntime 叠加目录 | 离线可用，证件 PII 不出本机；与现有架构一致 | 开发量：det/rec 推理 + 字典 + 字段解析；CPU 识别速度中等 |
| ② Windows 系统 OCR | WinRT `OcrEngine`，零模型下载 | 不新增大体积依赖 | 依赖系统简体中文语言包；倾斜 / 复印件准确率一般；Rust WinRT 互操作成本中等 |
| ③ 云端 OCR | 第三方证件识别 API | 准确率最高 | 需联网 + 密钥；证件信息上传第三方，旅游团证件场景不建议 |

**证件范围**（待确认）：仅身份证 / 身份证 + 护照 + 港澳台通行证 / 一期只做身份证、预留扩展位。

**解析规则（一期身份证）**：18 位证号 → 出生日期（7–14 位）、性别（17 位奇男偶女）；姓名取证号上方姓名行；国籍默认中国；识别不到的字段留空，行保留。

**Excel 写出**：复用 `rows_to_xlsx`；表头一行，每人一行；未识别人员不丢弃，字段留空便于人工补；原图文件名留作核对（二期可加备注列）。

**风险**：OCR 准确率依赖证件清晰度；结构化解析对排版敏感。

## 6. 任务 F：桌面便签（截屏置顶 + 快捷键）

**功能拆解**：

1. **入口**：菜单独立项「桌面便签」（id `note`）。点击 → 进入截屏模式。
2. **截屏覆盖层**：新建无边框、全屏、透明、置顶覆盖虚拟屏的窗口；HTML 半透明压暗 + 拖拽橡皮筋选框；Esc 取消；松开确认选区。
3. **抓屏**：Win32 GDI `BitBlt` 抓虚拟屏选区（windows crate 的 Gdi 特性已启用）；存临时 PNG。
4. **钉窗**：选区位置 / 尺寸新建无边框、无标题栏、透明、置顶、不入任务栏的窗口，只显示那张截图；不出现任何按钮 / 标题。内存中维护便签窗口列表。
5. **剪贴板**：截图同时通过 clipboard-rs `set_image(RustImageData::from_bytes(png))` 写入剪贴板（现有依赖已支持 `set_image`，无需新依赖）。
6. **关闭方式**（默认建议右键关闭）：在便签截图上点右键即关闭该钉窗；备选双击 / 中键。v1 不做重启后保留（本次会话有效）。
7. **快捷键设置**（设置页新增表单项）：
   - 配置结构新增 `note_hotkey: Vec<String>`（归一化按键序列，如 `["Ctrl","Shift","A"]`），空 = 未设置。
   - 设置页交互：点输入框进入录制态 → 捕获下一次按键组合（修饰键 + 主键）→ 反显到表单项（如 `Ctrl+Shift+A`）→ 保存写入配置；支持清空。
   - 全局触发：后台线程 Win32 `RegisterHotKey` 注册组合键；触发后发事件进入截屏模式；注册失败（被占用）toast 提示。配置变更 / 退出时注销旧热键。
   - 不引入 `tauri-plugin-global-shortcut`，沿用现有 windows crate 直调 Win32 的风格。

**挂载点**：

- `capabilities/default.json` 的 `windows` 数组补上新窗口 label（覆盖层、钉窗）；权限复用 `core:window` 现有项。
- 新窗口构建比照 `open_settings_command` 的 async + `run_on_main_thread` 链路，避免死锁。
- i18n：`note.*`、`set.hotkey.*` 中英双份。

## 7. 统一挂载清单（动工前对照）

- **lib.rs**：`mod` 声明；`MenuHandles` 加句柄；`build_menu` 加菜单项；`TOOL_MENU_IDS` 加 id；`run_tool_menu_item` 分支；`open_*` 发事件；State 管理；`generate_handler!` 注册命令；`Config` 加字段（`note_hotkey`）。
- **前端**：`index.html` 气泡结构；`renderer.js` 状态机 / 事件监听；`styles.css`；`i18n.js` 中英。
- **设置页**：`settings.html` 录制表单项 + 保存读取；`SETTINGS_H` 按需加大。
- **打包**：`tauri.conf` resources 已含 python / scripts；新 CRT DLL 入 python 目录。

## 8. 待确认事项

1. 任务 A 弹窗放大：方案①加宽视口 / 方案②独立窗口？
2. 任务 E OCR 路线：①本地 ONNX / ②系统 OCR / ③云端？证件范围做到哪一档？
3. 任务 C 大面积对策：默认 B（提示 + 传统引擎 + 锐化）是否认可？
4. 任务 F 便签关闭方式：右键 / 双击 / 中键？是否需要重启后保留？
5. 任务 D 网格行列上限与默认排列方向（横向 / 纵向）。

## 9. 验收用例（概要）

- **B**：干净虚拟机（不装 VC++ redist）首次去水印不再报 126；人脸比对同链路不回归。
- **D**：N 张图按 R×C 与方向排入 docx，单元格图片不变形，产物在临时目录可打开。
- **E**：样例证件批量进 → Excel 七列齐全，年岁与生日一致，未识别字段留空。
- **F**：菜单 / 快捷键均可进入截屏；选区钉在桌面最上层、无标题栏；剪贴板可粘贴出该图；右键关闭；设置页录制反显与触发一致。
