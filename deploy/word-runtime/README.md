# Word 转 PDF 引擎与 COS 上传清单

Word（DOC/DOCX）转 PDF 现在直接由独立 LibreOffice 排版引擎导出，不再抽取文字重新排版，也不会给文档添加文件名标题。不要求用户安装 Office、WPS 或 LibreOffice。

## 需要上传的文件

只上传下面一个 ZIP，保持对象名不变，并沿用现有模型文件的公开读取设置：

| 项目内文件 | COS 对象路径 |
|---|---|
| `deploy/word-runtime/pack/libreoffice-26.2.7-win-x64-v1.zip` | `tools/desktop-pet-tool/word-runtime/pack/libreoffice-26.2.7-win-x64-v1.zip` |

- Bucket：`prina-1413661498`
- Region：`ap-shanghai`
- 文件大小：520,312,593 字节（约 496.2 MiB）
- SHA256：`45bfcda6145c97f245f8e055b45a9c227a041adfd6392e5714b346fb45f3fed0`
- 最终下载地址：[引擎 ZIP](https://prina-1413661498.cos.ap-shanghai.myqcloud.com/tools/desktop-pet-tool/word-runtime/pack/libreoffice-26.2.7-win-x64-v1.zip)

`manifest.json` 是随应用编译的本地清单，**无需上传 COS**。不要上传 `.preview/` 下的 MSI、解压目录或测试文件。主安装包不包含这份大引擎 ZIP。

上传前对象尚未就绪时，首次使用会明确报告下载失败；不会退回旧版丢失版式的转换方式。上传完成后，包含此清单的新版本应用可直接使用。

## 下载和缓存

首次使用 Word→PDF 时，应用流式下载 ZIP，同时校验大小和 SHA256；校验成功后解压到独立暂存目录，通过运行时检查再发布缓存。取消或失败会清理本次暂存内容。

缓存位于应用安装数据目录：

```
data/word-runtime/lo-26-2-7-win-x64-v1/
  marker.json
  runtime/program/soffice.com
  runtime/program/soffice.exe
  runtime/program/soffice.bin
  runtime/share/...
```

命中有效缓存时不访问网络。每次转换使用独立用户配置和临时输出目录，不连接用户已有的 LibreOffice 实例，不修改原 Word；取消和超时只结束该任务启动的进程树。

独立引擎保留原始版式，但 Word 特有功能及缺失的原文字体仍可能引起差异。引擎包保留官方分发字体、VC++ 运行库、许可证和第三方声明；不会把开发机上的系统字体打包上传。

## 引擎来源与重建

版本：LibreOffice 26.2.7 Windows x64。

- [官方 MSI](https://download.documentfoundation.org/libreoffice/stable/26.2.7/win/x86_64/LibreOffice_26.2.7_Win_x86-64.msi)
- 官方 MSI SHA256：`480fecf759fc6393bd614fbf43753eb95a8198fc1a065d41b727e3b664cd1e59`
- [官方源代码归档](https://download.documentfoundation.org/libreoffice/src/26.2.7/)
- [LibreOffice 许可证说明](https://www.libreoffice.org/about-us/licenses/)

在项目根目录执行：

```powershell
# 下载官方 MSI、校验并做工作目录内的 administrative extraction；不会安装到系统。
pwsh -File tools/word-runtime/package-runtime.ps1 -FetchOfficialSource

# 若 .preview/word-runtime/admin 已有完整提取目录，可直接重新打包：
pwsh -File tools/word-runtime/package-runtime.ps1
```

脚本保留分发许可证，把官方 x64 VC++ DLL 放到引擎自身 program 目录，把官方字体放到 share/fonts/truetype；ZIP 流式打包，不把整个引擎读入内存。重新打包后以脚本生成的 `manifest.json` 为准；清单变化后需要重新编译应用，并上传与新清单对应的 ZIP。

## 验证命令

```powershell
cargo test --offline --manifest-path tools/docs-smoke/Cargo.toml --bin word-pdf-smoke
cargo test --offline --manifest-path tools/docs-smoke/Cargo.toml --bin word-runtime-smoke
python tools/docs-smoke/make_word_layout_fixture.py
cargo run --offline --manifest-path tools/docs-smoke/Cargo.toml --bin word-pdf-smoke -- .preview/word-runtime/admin .codex/tasks/word-pdf/layout-fixture.docx .codex/tasks/word-pdf/result.pdf
python tools/docs-smoke/verify_word_pdf.py .codex/tasks/word-pdf/result.pdf
```

烟测直接编译生产代码，验证两页 A4、字体与粗斜体、文字颜色、页眉页脚、合并表格和指定尺寸图片；源文件未改写。测试用 PDF 验证脚本需要 PyMuPDF。
