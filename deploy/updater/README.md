# 自动更新（COS + Tauri updater）

应用会自己检查新版本，用户点一下确认就能更新，不用再在群里传安装包。

## 一、整体链路

```
客户端（dpt.exe）
  ├─ 每天 10:00 定时检查；距上次检查超过 24h 的，启动 90 秒后补查一次
  ├─ 或右键悬浮球 -> 检查更新（手动）
  ├─ GET latest.json（COS 静态清单）
  ├─ 版本比当前新 -> 弹确认框（列出「本机版本之后」每个版本的说明、会重启程序）
  └─ 用户点「立即更新」-> 下载（气泡显示百分比）-> 被动模式安装 -> 自动重启
```

安装走 NSIS 的 `passive` 模式：只有一个小进度条窗口，不需要点任何按钮；不是安装向导。

## 二、COS 上的目录结构

Bucket `prina-1413661498`，地域 `ap-shanghai`，公开读、私有写：

```
desktop-pet-tool/update/latest.json                          # 清单（Cache-Control: max-age=60）
desktop-pet-tool/update/1.0.2/dpt_1.0.2_x64-setup.exe        # 安装包
desktop-pet-tool/update/1.0.2/dpt_1.0.2_x64-setup.exe.sig    # 签名
desktop-pet-tool/update/latest/dpt-setup-latest.exe          # 固定名的兜底手动下载
```

`latest.json` 的内容由 `tools/release.mjs` 生成，形如：

```json
{
  "version": "1.0.8",
  "notes": "优化 C",
  "pub_date": "2026-12-14T08:00:00Z",
  "notes_history": [
    { "version": "1.0.6", "notes": "修复 A", "date": "2026-12-10T08:00:00Z" },
    { "version": "1.0.7", "notes": "新增 B", "date": "2026-12-12T08:00:00Z" },
    { "version": "1.0.8", "notes": "优化 C", "date": "2026-12-14T08:00:00Z" }
  ],
  "platforms": {
    "windows-x86_64": {
      "signature": "<.sig 文件的完整内容，不是路径>",
      "url": "https://prina-1413661498.cos.ap-shanghai.myqcloud.com/desktop-pet-tool/update/1.0.8/dpt_1.0.8_x64-setup.exe"
    }
  }
}
```

`notes` 只放本版说明（老客户端只认这个字段）。`notes_history` 是从
`deploy/updater/notes-history.json` 累积出来的全部版本记录，客户端只用其中
「本机版本之后」的那一段。

## 二点五、更新说明怎么累积、怎么显示

记忆文件：`deploy/updater/notes-history.json`（进仓库），每条是
`{ version, notes, date }`，按版本升序。`yarn push` 每次把本次说明追加进去，
再整份写进 `latest.json`；构建或上传失败会随版本号一起回滚，不会留下没发出去的条目。

客户端（`src-tauri/src/update.rs`）只显示 `本机版本 < version ≤ 目标版本` 的条目，
最新的排最上面：

| 本机 | 线上 | 确认框里看到的说明 |
| --- | --- | --- |
| 1.0.5 | 1.0.8 | 1.0.6 / 1.0.7 / 1.0.8 |
| 1.0.7 | 1.0.8 | 1.0.8 |
| 1.0.8 | 1.0.8 | 不弹框（已是最新） |

已经装过的版本不会再出现，装完再查就一条都不剩。两个上限：清单里最多带 60 条历史
（`HISTORY_MAX`），确认框里最多列 8 条，超出时末尾加一句「另有 N 个更早的版本」
（`MAX_NOTE_VERSIONS`）。

老的 `latest.json`（没有 `notes_history`）照样能用：客户端退回显示 `notes` 单条说明。

## 三、发版（一条命令）

```powershell
yarn push
```

执行后依次是：

1. 自动把版本号 +1（当前 `1.0.1` → `1.0.2`，三处配置一起改）；
2. 提示「请输入本次更新说明」（回车可跳过，默认写“常规更新”）；
3. 带签名构建 NSIS 安装包，并把本次说明追加到 `deploy/updater/notes-history.json`；
4. 上传到 COS（顺序：`.sig` → 安装包 → 手动下载副本 → `latest.json`，清单最后传，
   避免用户拿到指向不存在文件的清单）；
5. 回读远端 `latest.json`，确认版本号已经生效。

脚本本体是 `tools/release.mjs`，用 Node 跑（机器上只有 Windows PowerShell 5.1，
PowerShell 版本和中文编码容易出问题，所以不走 PowerShell）。

上传走的是 COS V5 签名直传，**第一次运行会问你一次 SecretId / SecretKey**，保存到
`C:\Users\Administrator\.cos\dpt-upload.json`（不进仓库）。也可以用环境变量
`COS_SECRET_ID` / `COS_SECRET_KEY`，或者装 `coscli` 让脚本优先走 coscli。
建议用只给这个桶写权限的子账号密钥。

其它参数：

```powershell
yarn push -- --dry-run                 # 只算版本和说明，不动文件
yarn push -- --version 1.2.0           # 手动指定版本
yarn push -- --notes "改了啥"           # 不交互，直接给说明
yarn push -- --skip-build              # 包已构建，只重生成清单并上传
yarn push -- --skip-upload             # 只构建，不上传
```

## 四、签名密钥（只生成一次）

```powershell
npm run tauri signer generate -- -w "$env:USERPROFILE\.tauri\dpt-updater.key" --ci
```

- 私钥：`~/.tauri/dpt-updater.key` —— **离线备份，绝不进 git**。丢了以后所有已装用户都收不到更新。
- 公钥：已经写死在 `src-tauri/tauri.conf.json > plugins.updater.pubkey`，换密钥等于换整条更新链。
- 构建时必须带 `TAURI_SIGNING_PRIVATE_KEY`（`tools/release.mjs` 会自动设），否则 Tauri 不产出 `.sig`。

## 五、第一次上线：必须先手动发一次

现在的 1.0.0 里没有更新逻辑，它不会自己找到新版本。所以：

1. 用 1.0.1（已含更新功能）构建一次，手动发给所有同事装一遍；
2. 之后每次发版都只走 `release.ps1`，他们那边会自动收到提示。

## 六、常见问题

| 现象 | 原因 / 处理 |
| --- | --- |
| 手动点「检查更新」报错 | 看 `latest.json` 是否可公开访问、`signature` 是否是 `.sig` 内容而非路径 |
| 提示有新版本但下载失败 | COS 对象路径与清单里的 `url` 不一致，或对象不是公开读 |
| 点了更新、重启后还是旧版本 | 安装被拦（杀软 / 用户取消）。启动 8 秒后会提示「上次更新未完成」并给出手动下载地址 |
| 改了清单但用户端没反应 | `latest.json` 被缓存了，确认 Cache-Control 是 `max-age=60` 且已刷新 CDN |
| 确认框里只有本版一条说明 | 清单里没有 `notes_history`（那次是旧脚本发的），下一次发版起就会带上区间说明 |
| 想补改历史上某一版的说明 | 直接改 `deploy/updater/notes-history.json` 里那一版，下次 `yarn push` 会带上去 |
| 想回滚 | updater 只升不降：把旧代码版本号调高（如 1.0.3）重新发一版 |
