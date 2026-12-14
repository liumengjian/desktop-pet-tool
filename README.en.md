# dpt

English | [中文](README.md)

A **Tauri** desktop floating ball.
The installer is about **21 MB** (it uses the system WebView2, with no bundled browser engine; most of the size comes from the embedded Chinese font subset).

## Features

### 1. The floating ball

- **Off-white round ball**: drag it anywhere on the desktop, always on top, expressions rendered live by the emotion-ball engine (SVG + plain JS, zero dependencies)
- **App icon**: a dark graphite rounded square, a cream floating ball and a pale lilac cleanup orbit, with no text. The same artwork ships as a multi-size ICO (16/24/32/48/64/128/256), a 512 px PNG and a 32 px tray image; the small sizes use slightly heavier facial features so the face remains readable at 16 px
- **Left click**: wake up / dismiss the bubble that is currently open. **Left click no longer opens the input box**; the paste bubble is opened only from the right-click menu item "Copy documents"
- **Right-click menu** (three tool sections, today's todos, plus the app section):
  - System tools: **Junk cleanup** / **Large files** / **C: drive cleanup** / **Screen brightness**
  - Daily tools: **Copy documents** / **Document tools** / **File search** / **Remove watermark** / **Screenshot**
  - Business tools: **Face match** / **Image layout** / **ID extraction** / **Extract files**
  - Today's todos: a standalone top-level entry after the business tools (see section 14)
  - App: **Open temp folder** / **Clean temp folder** / **Launch at login** / **Settings** / **Quit**
  - Once you have opened any tool, left-clicking the ball reopens that tool
- **Expressions** (32 emotion-ball faces, expression only — no mouth):
  - Built-in **pool of 27 random expressions**: every 1.2–4.2 s one is shown, then it falls back to "idle blank stare"
  - Fixed triggers: copy succeeded → happy; copy failed → sad; three quick clicks → angry (3 s); a file dragged onto the ball → **searching for material** (emotion-ball 40, kept until the document panel closes); a document job running → permanently angry (so random faces do not interrupt); 1 min 50 s idle → sleepy (10 s); 2 min idle → asleep (zzz drifting at the top right), and a click/drag wakes it through the sleepy transition
  - Eyes **follow the mouse across the whole screen** (engine gaze looks at the cursor; the gaze is fixed while angry)

### 2. Copy documents

Right-click "Copy documents" → paste a direct file URL (http/https, follows redirects up to 10 hops) → press Enter → the file is downloaded and written to the clipboard as a standard `CF_HDROP`, so Ctrl+V in WeChat / DingTalk / WeCom sends the file itself.

### 3. Document tools (inside the bubble, no separate window)

Drop files onto the ball and a chat bubble appears next to it; the whole flow never leaves the ball:

1. **Drop** → the bubble lists the pending files (remove one by one, or add more)
2. **Two action buttons**: `Convert` / `Compress`
3. "Convert" reveals the **target format** chips; "Compress" reveals **three strength levels** (Smaller / Standard / Sharper)
4. "Start" → a **progress ring around the ball plus a percentage pill under it**, while the bubble shows the current file and percentage
5. On completion a **result bubble** appears: the size change of every file plus an "Open temp folder" button
6. If you dismiss the bubble mid-run, the job keeps going and the progress stays on the ball

All outputs land in the **temp folder** (default `%TEMP%\desktop-pet-tool`); "Open temp folder" opens it with **this run's files selected**, the same folder as the files downloaded by "Copy documents", so "Clean temp folder" wipes everything at once.

### 4. File search

Right-click "File search" → a bubble appears next to the ball. It matches file names fuzzily and lists the relevant files on this PC or on a network share within seconds:

1. **Source folder (optional)**: leave empty to search every local disk (fixed drives + USB). Pick a folder with **Browse**, or type a path, to search only that folder — local folders, mapped drives and `\\server\share` all work; entering just a server name such as `\\DS423` enumerates every disk share on that server and searches them all
2. **Keyword**: part of the file name is enough, case-insensitive; separate words with spaces to require all of them
3. **Ranking**: prefix hit → contains → all keywords → in-order fuzzy (`年度报告` finds `2024年度总结报告`)
4. **Result row**: file name, folder, size and modified date; click the row or "Reveal" to select it in Explorer, or "Open" to launch it with the default app
5. **Bounded**: at most 300 rows (scanning stops as soon as the cap is reached), system folders and junctions are skipped, and you can stop at any time; the summary shows how many entries were scanned and how long it took

Search is read-only: it never moves, renames or deletes anything.

### 5. Face matching

Right-click "Face matching" opens the same kind of bubble, with **two upload groups**. It pairs the people in the two groups one-to-one and produces a single Word file:

1. **Two upload areas**: `Group 1` / `Group 2`, each taking several photos (remove one by one, or add more); supported formats are `png / jpg / jpeg / bmp / tif / webp`, and non-images are rejected with a message
2. "Start" → the **progress ring around the ball plus a percentage pill**, while the bubble shows the current stage (preparing / downloading det_10g.onnx / Group 1 photo5.png / writing Word)
3. On completion a result bubble appears: how many pairs were found, how many were left unmatched, the Word path and an "Open temp folder" button

Matching rules:

- **One-to-one across the two groups**: each photo in group 1 pairs with at most one photo of group 2 and vice versa, so no photo is reused; pairing is a globally optimal assignment, not per-file maximum, and low-similarity combinations are left unpaired
- **Face only**: detect → five-point alignment → embedding → cosine similarity. **No OCR**, so printed names or ID numbers on the visa photo play no part
- **Local CPU inference**: InsightFace ONNX — SCRFD `det_10g` for detection, ResNet50 `w600k_r50` for embeddings; thread count is `min(4, CPU-1)`, and a few dozen photos usually take ten-odd seconds

Model delivery:

- Models and the onnxruntime dependencies are **downloaded on first use** into `<install dir>\data\face\v1\` (for example `D:\tools\dpt\data\face\v1\`; `models\` + `deps\` + `marker.json`, about 233 MB) and work offline afterwards
- The base URL sits in `BASE_URL` in `src-tauri\src\face\models.rs` (currently `.../desktop-pet-tool/face-models/pack`); the manifest and sha256 values are documented in `tools\face-models\README.md`. Whether anything is downloaded depends only on the local files being complete and their sha256 matching — `marker.json` merely records the cached version for troubleshooting
- A failed download exits with the reason instead of dying halfway

Word layout:

- One Word file (`人脸比对.docx`, written to the temp folder) with **exactly one pair per page**: group 1 on the left, group 2 on the right, centred side by side, each image at most 7.5 cm wide and 10.3 cm tall
- Pages carry **no heading, no table, no file name, no similarity text** — just the two photos
- When anything is left unmatched, the **last page** lists it in plain text: `共配对 N 组。第一组 未匹配 x 张，第二组 未匹配 y 张，无法自动处理 z 张`, followed by file name plus best score or the skip reason. If everything matched, that page does not exist

Thresholds:

- Whether a pair may be formed is decided by `--low` (default **0.35**); anything below it is never assigned
- Status wording and the manual-review count use `--high` (default **0.45**)
- Both live as argparse defaults in `src-tauri\binaries\pdfconv\scripts\face_match.py`, and Rust never passes them, so **changing the defaults is global**. In dev the script is read from the repo, so a rerun picks it up without a rebuild
- Measured on real samples: impostors peak around 0.11 while true pairs score 0.55–0.78, so the defaults leave a wide margin and rarely need tuning

Small faces:

- The detection viewport is fixed at 640 (SCRFD is trained at that scale; raising it actually hurts recall). When a face's short side is below 112 px, the face is cropped with a 2.5× expanded box, upscaled to a 640 frame, re-detected for landmarks, and aligned plus embedded from that upscaled image
- Only a short side below 24 px counts as "face too small" and gets skipped; pairs below 112 px still form normally and are merely flagged as `lowq` in the JSON payload (the Word page shows no text)

### 6. Remove watermark

Right-click "Daily tools" → "Remove watermark" opens the same kind of bubble. Pick an image, paint or box the watermark on the canvas, and the watermark is subtracted from the pixels locally (falling back to model inpainting when it cannot be separated cleanly), producing a new PNG:

1. **Pick an image**: supported formats are `png / jpg / jpeg / bmp / tif / webp`, non-images are rejected with a message. The canvas fits the image on first load; **scroll the wheel while the cursor is over the canvas to zoom in / out (0.4–4×)**, with the image layer and the mask layer scaled together
2. **Two ways to mark the area**: a **Brush** (adjustable size) or a **Box** rectangle; strokes can be undone or cleared, and their coordinates are mapped back to the original image by the current display scale
3. Click "Remove" → the **progress ring around the ball plus a percentage pill**, while the bubble shows the current stage (preparing model / inferring)
4. On completion a result bubble shows the output path plus an "Open temp folder" button; the output lands in the shared temp folder

Inpainting notes:

- **Two routes: alpha un-blending first, inpainting as fallback.** A watermark is a translucent overlay (`O = (1-a)·B + a·C`); once `a` and the watermark colour `C` are estimated per pixel, the contribution is subtracted mathematically, so paper texture, patterns and letter strokes survive intact. When estimation is unreliable (nearly opaque watermark, busy background) it falls back to LaMa inpainting
- **Watermark detection does not rely on an absolute brightness threshold**: inside the marked region it looks for local high-contrast strokes (top-hat / black-hat morphology), so a bright but flat object such as a cream coat is not mistaken for a watermark; on large painted areas it also detects semi-transparent backplates (large-kernel median residual plus local flatness) and cleans them too
- **Small regions (≤ 20k px) are patched as a whole**, with the hole expanded outwards until the border residual is clean; inside large regions thick strokes are only dilated a few pixels instead of being convex-hulled, and thin strokes are joined per word, so nearby detail survives
- Pipeline: strokes + automatic watermark detection → dilate and feather the mask → crop a local context tile per mask area (so the whole image is not squeezed into 512) → blend back only inside the mask by alpha
- **Local CPU inference**: a LaMa ONNX inpainting model (`inpainting_lama.onnx`, about 92 MB); the onnxruntime runtime is reused from face matching, so it is not downloaded twice
- **Models are downloaded on first use** into `<install dir>\data\watermark\v1\` (for example `D:\tools\dpt\data\watermark\v1\`; `models\` + `deps\` + `marker.json`) and work offline afterwards; deps reuse `data\face\v1\deps` first, and fall back to downloading the same ort package only when the face copy is absent
- The manifest and sha256 values are documented in `deploy\watermark-models\README.md`; you can also place the onnx manually into `models\` for offline use

### 7. Image layout (a batch of images → Word)

Right-click "Business tools" → "Image layout" to lay a batch of images out on a grid inside a Word file:

1. **Pick several images**: `png / jpg / jpeg / bmp / tif / webp`; non-images are rejected with a message, and you can remove or add entries at any time
2. **Per-page grid**: the grid picker selects R rows × C columns (up to **10×10**), plus the **fill direction** — horizontal (fill a row, then wrap) or vertical (fill a column, then move to the next column)
3. Click "Lay out" → the progress ring and percentage on the ball → `图片集合.docx` is written to the temp folder, with a result bubble and an "Open temp folder" button

Layout notes:

- **Full A4 pages with a fixed R×C grid**: each cell holds one image scaled proportionally (small images are never upscaled, whitespace is left instead, nothing is stretched), and excess images continue on a new page
- **No table borders**: images are absolutely positioned on the page inside the A4 content area (10466×14858 twips); no heading, no file names, no page numbers — a pure image layout, ready to print
- Generated in pure Rust (reusing `zip_min` deflate packaging and image encoding), so it **needs neither Office / WPS nor a Python sidecar**; the job can be cancelled
- Rows, columns and direction are saved back to the config (`albumCols` / `albumRows` / `albumDir`) and reused next time

### 8. Extract card info

Right-click "Business tools" → "Extract card info", add **images / PDFs / Word (docx)** in the bubble, and get `证件信息表.xlsx`:

- **Seven fixed columns**: guest name / gender / date of birth / document type / document number / nationality / age (full years, computed from the birthday)
- **Seven document types**: ID card / passport / Taiwan entry permit / Hong Kong–Macau travel permit / military ID / Taiwan compatriot permit / home-return permit
- For ID cards the birth date and gender come straight from the 18-digit number, so only the number has to be read correctly
- Passports are read from the two MRZ lines first, but the **name is emitted in the printed order** on the document (for example `ANG HO SENG`, not the MRZ surname-first order); when MRZ line 1 is missed it falls back to the printed name line, so single-name passports (`ANNICE`, `FRORENCIA`) still get a name
- Fields that cannot be recognised stay empty, but **the row is never dropped**, so it can be completed by hand; files are appended in the order you added them
- **Everything runs locally**: PP-OCRv4 detection + recognition ONNX (det ≈ 4.5 MB, rec ≈ 10 MB, Chinese dictionary 32 KB — about 16 MB together), so card data never leaves the machine; models are downloaded on first use into `<install dir>\data\idcard\v1\`, reusing the face-matching onnxruntime
- If the source long side is under 960 px, the image is upscaled (capped at 2×) before detection, so names/numbers/MRZ on small screenshots stay above the detection threshold; the upscaled image is also used for cropping, otherwise boxes mapped back to the original would be dropped by the small-size filter
- PDFs are rendered page by page and docx files have their embedded images extracted; both feed the same OCR pipeline. Progress shows preparing / downloading models / recognising a file name / writing the table

### 9. Screenshot

Right-click "Daily tools" → "Screenshot" (or press the shortcut you recorded in Settings) to dim the screen and start selecting:

1. **Select**: drag out a region, move it by dragging, resize from the corners; double-click or Enter confirms, right-click / Esc cancels
2. **Pin**: the captured region is pinned to the top of the desktop — borderless, no title bar, absent from the taskbar, at the same position and size as the selection — and **copied to the clipboard** at the same time, so Ctrl+V drops it into WeChat or a document
3. **Interact**: drag the picture to move the note, drag an edge or corner to resize; hovering reveals a `×` at the top right that closes it (Esc works too)
4. **Shortcut**: Settings → screenshot shortcut → click "Record" and press a chord (for example `Ctrl+Shift+K`); it applies globally once saved, and leaving it empty disables it. While recording, the background listener is paused so recording cannot trigger itself; unsupported or taken chords are reported immediately
5. Capture uses Win32 GDI `BitBlt` through the existing windows crate (**no new screenshot dependency**); pinned shots only live for the current session and **do not survive a restart**
6. This menu entry used to be called "Desktop note". Nothing else changed — it was always capture + pin — the label now simply matches what it does

### 10. Screen brightness

Right-click "System tools" → "Screen brightness" to get one chip per display (Main / Display 2 …), each adjustable on its own:

- **Brightness** 0–100% and **colour temperature** 4600K–6500K, with the kelvin value shown next to the slider
- **Presets**: Day (100% / 6500K), Reading (75% / 5220K), Night (45% / 4100K), Reset
- **Two complementary paths**: when DDC/CI is available it drives the **monitor backlight** directly (genuinely saves power; usually external monitors only); otherwise it falls back to `SetDeviceGammaRamp` **software dimming** (works on any panel but can only dim, and is ignored by the driver while HDR is on). The bubble tells you which path this display uses
- Values are stored per display device name (`\\.\DISPLAY1`) in the config key `screenLevels` and applied at startup; "Reset" clears that display's entry

### 11. Disk cleanup

Right-click "System tools" → "Junk cleanup" / "C: drive cleanup" / "Large files" → a **1000×760 window** opens (resizable) with three tabs sharing one backend. Scans run off the main thread and can be cancelled at any time.

**Junk cleanup**

- **15 categories**: user temp files, Windows temp folder, Windows update cache, Delivery Optimization cache, thumbnails and icon cache, shader cache, crash dumps, Windows error reports, component (CBS) logs, system internet cache, browser cache (Chrome / Edge, off by default), Recycle Bin (off by default), old drivers, uninstall leftovers, registry leftovers
- Scanning is **read-only**: sizes and item counts are shown first, nothing is deleted until you tick a category and confirm; each row can be expanded to show paths and sizes
- Old drivers: enumerated with `pnputil /enum-drivers`, drivers referenced by `HKLM\SYSTEM\...\Class` are kept, and every package is exported with `pnputil /export-driver` into `%APPDATA%\com.desktop-pet-tool.float\cleanup-backup\drivers-<timestamp>\` before removal
- Uninstall leftovers: three Uninstall registry roots are compared against first-level folders under Program Files / ProgramData; entries without an uninstaller that still occupy space are listed and **moved to the Recycle Bin** (restorable)
- Registry leftovers: only uninstall entries whose icon and install path both point at missing paths and do not use `msiexec`; a `.reg` backup is exported first, then `RegDeleteTreeW` runs restricted to the `...\CurrentVersion\Uninstall\` subtree
- **Recycle Bin, leftovers, registry, old drivers always require a second confirmation** that lists sizes, counts or the affected paths

**Large files**

- Pick drives and a threshold (100 MB / 300 MB / 500 MB / 1 GB). A **bounded-concurrency** walker (2 threads by default, at most 8, scaled by CPU cores) runs without following junctions and skips `C:\Windows`, `$Recycle.Bin`, `System Volume Information`, `Recovery` and `Boot`
- `pagefile.sys` / `hiberfil.sys` / `swapfile.sys` / `memory.dmp` are protected and never appear in the list
- Results are sorted by size with path, size and modified time; rows can be ticked individually or all at once, and "Open location" reveals the file. Deletion only accepts **paths that came from the current scan** and re-validates each file
- The backend keeps up to 4000 rows; the UI renders the largest 500 to stay responsive

**C: drive cleanup**

- **Where the space went**: first-level folders are aggregated into a bar chart (`C:\Users\<user>` is expanded one level automatically); click a folder to drill down and go back up. Files directly under the C: root (`pagefile.sys`, `hiberfil.sys`, `swapfile.sys`, etc.) are grouped into a read-only **Root system files** row and are not treated as a drillable folder
- **System cleanup**: hibernation file, page file, Windows.old, Recycle Bin, restore points, component store
  - Hibernation: `powercfg -h off` (also turns hibernation off)
  - Windows.old: `takeown` + `icacls` + `rd`
  - Restore points: `vssadmin delete shadows /for=C: /all /quiet`
  - Component store: opening the C: tab automatically runs `DISM /AnalyzeComponentStore` to read the actual usage (administrator rights, usually tens of seconds) and shows it on the card; cleanup uses `dism /online /cleanup-image /startcomponentcleanup`
  - The page file is reported but never deleted
- **App cache cleanup**: scans and lists every cache grouped by app, covering 20+ cache groups for WeChat, QQ, WeCom, Feishu, DingTalk, WPS, CapCut, Premiere, Photoshop, npm, conda, pip, JetBrains, Visual Studio, Codex, Claude, Doubao Work and WorkBuddy
  - Each cache item is split into "7 days ago / 30 days ago / 90 days ago / 6 months ago / earlier"; each bucket can be selected independently. The scan timestamp is fixed so cleanup never removes files created after the scan
  - Only the cache, log and temp folders listed in the rules are touched; chat databases, sessions and project folders are never included
  - Chat images / videos / received files from WeChat, QQ and WeCom, WPS auto backups and Premiere / Photoshop auto-saves are historical content: marked **risky**, off by default, and deleting them affects message history or recovery
  - A second confirmation is required. Only regular files in the selected age buckets and outside reparse points are deleted; `.db` / `.sqlite` / `.db-wal` database files are protected. Files locked by a running app are counted as failures
  - WeChat 4.x reads its custom data drive from `%APPDATA%\Tencent\xwechat\config\*.ini` (for example `D:\data`) and scans `xwechat_files` there; other apps follow their common default paths, so an app that is not installed or uses a custom data folder will not appear
- **App migration**: lists apps installed on C: (name / version / install path / folder size) and can move them to another fixed drive
  - `robocopy /E /MOVE` into `<drive>:\AppMoved\<folder>` → remove the empty source folder → `cmd /c mklink /J` leaves a **junction** at the original path, so the app still starts from where it was installed
  - Any failure moves the content back to the original path; the app is never left half-migrated
  - Pre-flight checks: target is a fixed drive, is not C:, and has at least folder size + 512 MB free
- System cleanup and migration need administrator rights; the window detects a standard user and offers **Restart as admin**

Progress is pushed over the `cleanup-progress` event (`{task, files, bytes}` or `{task, stage}`, throttled to 180 ms).

### 12. File shred

Once installed, the current user's Explorer context menu gains a **Shred file** entry (written under HKCU, so no administrator rights are needed):

- Select any file or folder in Explorer → right-click → **Shred file**; the ball opens a confirmation bubble listing names, sizes and file counts (on Windows 11 use "Show more options" in the collapsed context menu first)
- "End processes holding the files" is checked by default; nothing is deleted until you press **Shred** — the context menu itself never deletes anything
- Every file is overwritten end to end with random data (1 MiB chunks, xorshift64), deleted, then folders are removed deepest-first. Read-only / hidden / system attributes are cleared first
- When a delete fails, Restart Manager names the processes holding the file; after confirmation they are terminated (system-critical ones such as `explorer`, `lsass`, `svchost` and this app are skipped), the app waits for handles to be released and retries. If it still fails and the process is elevated, the path is registered with `MoveFileExW(MOVEFILE_DELAY_UNTIL_REBOOT)` for deletion on the next restart
- Drive roots and `C:\Windows` itself are refused; symbolic links / junctions are unlinked without touching the target; at most 200,000 entries are expanded per run
- Multi-selection makes Explorer start one process per item; a named mutex plus a named pipe merges those requests into the running ball instead of spawning several balls
- Progress is throttled to 120 ms and can be cancelled at any time; the finish page reports freed bytes, terminated processes and items that could not be deleted
- Menu text follows the UI language (`文件粉碎` / `Shred file` / `Shred folder`), the registry is rewritten and Explorer refreshed on language change, and the NSIS hook removes the keys on uninstall

### 13. Today's todos (calendar + desktop panel)

Right-click → **Today's todos** and the **bubble pops up next to the ball** (no separate window): a month calendar on top, the selected day's list below.

1. **Calendar**: month view starting on Monday, every day is selectable. Days with todos carry a small dot, today is tinted blue, the selected day is filled blue; `‹` `›` move by month and clicking the month title jumps back to today
2. **Day list**: tick an item to complete it, `×` deletes it, and the input at the bottom adds a new one on Enter. **Any day before today is read-only** — no adding, no ticking, no deleting; the check circles and delete buttons are disabled, the add row collapses, the bubble says "Past days are view-only", and the server rejects those writes again
3. **Plan ahead**: just pick a future day and write the todos there; they become that day's list when the day arrives
4. **Float on desktop**: the switch at the top right pins a **frosted-glass panel to the top-right corner** (always on top, off the taskbar, draggable) showing **today's** todos only. Each row can be ticked: completed rows get a **filled blue check plus grey strikethrough**, unfinished rows keep an empty circle and normal text. The panel height follows the number of items and scrolls internally when long
5. **Rollover**: while floating, a background thread compares the local date every 20 seconds, so after midnight (or after waking from sleep) the panel swaps to the new day's todos by itself
6. Data lives on the server (below); the device **must be activated**, and a different activation code means a different todo list

**Data and identity**: the client never touches the database. Everything goes through the self-hosted `dpt-server` under `/api/todo/*` (`list` / `add` / `update` / `delete`) with the **local activation code** as the identity — that code already means "one machine, one person", so no user table was added. The server gains one `todo_items` table (`code + day + content + done + sort`), capped at 100 items per day; records with `day < CURDATE()` are always refused, seconding the read-only state in the UI.

**How the glass is done**: with a transparent window, CSS `backdrop-filter` can only blur the window's own content, never the desktop behind it — so the panel calls the undocumented Win32 `SetWindowCompositionAttribute` to let the system compositor apply acrylic (falling back to blur), then lays a very thin milky CSS tint on top and asks DWM for rounded corners on Windows 11.

### 15. Extract files

Right-click "Business tools → Extract files": a bubble collects every file from several folders, at any depth, and packs them flat into **`文件提取结果.zip`**, always in the temp folder:

1. **Sources**: "Choose folders" opens the system picker with multi-select (`Ctrl` / `Shift` or a mouse box); rows can be removed one by one
2. **Type filter** (optional): `jpg,png,pdf` keeps only those extensions; leave empty for everything
3. **Move mode** (optional): off by default; with "Move (delete originals)" the sources are deleted only **after the archive is fully written**, so a failed pack never loses files
4. Press "Extract" → first an indeterminate "Scanning folders… N files found", then a percentage plus the current file name

Traversal and packing rules:

- **Breadth-first to the bottom**: each selected folder goes into a queue, subfolders are enqueued as they are read, until no level is left; files are written in discovery order, up to 200,000 per run
- **Flat inside the archive**: the original hierarchy is not kept (`A\B\E.pdf` and `A\D.docx` both sit at the archive root)
- **No overwriting inside**: if the batch already used the name it becomes `report (2).pdf`; the result page reports how many were renamed
- **No clobbering old output**: if `文件提取结果.zip` already exists, this run produces `文件提取结果 (2).zip` instead
- **Safety**: symlinks / junctions are never followed; cancelling or failing deletes the half-written archive

The result page shows the folder count scanned, files packed with the archive size, and renamed / skipped / failed counts (up to 4 failures listed); "Open temp folder" jumps straight to the archive.

## Supported formats and conversion matrix

| Input | Can convert to | Compressible |
|---|---|---|
| Image `png/jpg/jpeg/bmp/gif/tif/tiff/webp` | jpg, png, bmp, tif, pdf | ✅ |
| Word `docx` | txt, html, md, pdf | ✅ |
| Word legacy `doc` (OLE CFB) | txt, md, html, docx, pdf | ❌ (convert to docx first) |
| `rtf` / `odt` / `epub` | txt, md, html, docx, pdf | ❌ |
| Sheet `xlsx` | csv, txt, html, pdf | ✅ |
| Sheet `ods` | csv, xlsx, txt, html, docx, pdf | ❌ |
| Slides `pptx` | txt, html, md, pdf | ✅ |
| Slides `odp` | txt, md, html, docx, pdf | ❌ |
| `pdf` | txt, md, html, docx, xlsx, pptx, jpg, png | ✅ |
| `txt` | docx, html, pdf | — nothing to compress |
| `md` | docx, html, txt, pdf | — nothing to compress |
| `html/htm` | txt, md, pdf | — nothing to compress |
| `csv` | xlsx, txt, html, pdf | — nothing to compress |
| Legacy `xls` / `ppt` | — | — not supported yet |

- Hard limit of **2 GB per file**; files above it never enter the list
- With several files the target formats are intersected; when the intersection is empty the union is used and each file is reported at run time
- Compression levels: images by longest edge and quality, Office by repacking and stripping optional parts, PDF by streaming rewrite plus image resampling

## Language

The UI is available in **Chinese (default)** and **English**:

- Switch it in **Settings → Language / 语言**; the change applies immediately and is saved without pressing Save
- The whole main-process side follows: right-click menu, tray menu, system dialog titles, document job prompts, the Explorer **Shred file** label
- The front end follows too: paste bubble, document bubble, file-search bubble, face-matching bubble, watermark bubble, image-layout bubble, card-extraction bubble, file-extraction bubble, brightness bubble, desktop note bubble and screenshot overlay, shred bubble, result rows, settings page
- The choice is stored in `config.json` as `lang` (`zh` | `en`); old config files without the field fall back to Chinese

## Usage

1. After launch an off-white ball appears at the bottom right of the screen
2. **To send a file link**: right-click → "Daily tools" → "Copy documents" → paste the direct URL and press Enter → switch to the chat window and press Ctrl+V
3. **To convert / compress a document**: drop the file onto the ball → pick "Convert" or "Compress" → pick a format or level → Start → when it finishes click "Open temp folder"
4. **To find a file**: right-click → "Daily tools" → "File search" → type part of the name → leave the source folder empty for this PC, or click "Browse" to pick a folder / share → Start → click "Reveal" on a row to select it in Explorer, or "Open" to launch it
5. **To match photos**: right-click → "Business tools" → "Face matching" → upload photos into both groups → Start → when it finishes click "Open temp folder" for the Word file
6. **To remove a watermark**: right-click → "Daily tools" → "Remove watermark" → pick an image → paint or box the watermark → Start → when it finishes click "Open temp folder" for the PNG
7. **To lay a batch of images out in Word**: right-click → "Business tools" → "Image layout" → pick images → choose rows/columns per page and the direction → Lay out → take `图片集合.docx`
8. **To extract card info**: right-click → "Business tools" → "Extract card info" → add card images / PDFs / Word files → Extract → take `证件信息表.xlsx` (name, gender, birthday, document type and number, nationality, age)
9. **To pin a screenshot on the desktop**: right-click → "Daily tools" → "Desktop note" → drag a region → double-click to confirm; the shot is pinned on top and copied to the clipboard. Record the shortcut in Settings to capture with one chord afterwards
10. **To adjust brightness / colour temperature**: right-click → "System tools" → "Screen brightness" → pick a display → drag the sliders or hit a preset
11. **To free disk space**: right-click → "System tools" → "Junk cleanup" / "C: drive cleanup" / "Large files" → scan, tick, confirm; the C: tab also shows what occupies the drive, cleans app caches by age bucket, and can migrate apps to another disk
12. **To keep a todo list**: right-click → "Today's todos" → pick a day on the calendar (future days included) → add items with Enter → turn on "Float on desktop" at the top right to pin a frosted-glass panel in the top-right corner and tick today's items there
13. **To gather files together**: right-click → "Business tools" → "Extract files" → choose one or more folders → optionally type extensions → Extract; every file at every depth is flattened into `文件提取结果.zip` in the temp folder

## Requirements

- Windows 10/11 (system WebView2)
- [Rust](https://rustup.rs/) 1.90+ (GNU toolchain) + MinGW (w64devkit with gcc/dlltool)
- Node.js 18+ (for the tauri CLI)

## Development and packaging

```bash
# install the tauri CLI
npm install

# dev mode (hot reload)
npm run dev

# build the Windows installer
npm run build                # same as: tauri build
npm run build:win            # same as: tauri build --bundles nsis
```

Output: `src-tauri\target\release\bundle\nsis\dpt_<version>_x64-setup.exe` (about 21 MB, NSIS wizard installer with a selectable install directory)

Offline build:

```powershell
cd src-tauri; $env:CARGO_NET_OFFLINE='true'; cargo build --offline --release
cd ..; $env:CARGO_NET_OFFLINE='true'; npx tauri build --bundles nsis
```

> When only the front end changed, touch `src-tauri\src\lib.rs` before packaging, otherwise the incremental build does not re-embed the `ui/` assets.
> If the terminal cannot find `cargo`, reopen it or run:
> ```powershell
> $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path;C:\w64devkit\w64devkit\bin"
> ```

## Testing

`tools\docs-smoke` is an end-to-end smoke test that reuses the real sources through `include!` and needs no Tauri runtime:

```powershell
cd tools\docs-smoke
$env:CARGO_NET_OFFLINE='true'
cargo run --offline --quiet                 # all assertions
cargo run --offline --quiet -- compress <file> small   # compress a single file directly
```

It covers images / Office / PDF / structured conversion / legacy `.doc` text extraction / table rendering into PDF; it prints `ALL PASS` when everything passes.

## Project layout

| Path | Purpose |
|---|---|
| `ui\index.html` | Floating-ball UI (paste bubble, document bubble, emotion-ball container, progress ring) |
| `ui\styles.css` | Styles (bubbles, document panel, chips, ring) |
| `ui\renderer.js` | Interaction logic (clicks/drag/expressions/downloads/document bubble state machine) |
| `ui\i18n.js` | Chinese/English dictionary, `t()` with placeholders, `data-i18n` static text application |
| `ui\settings.html` | Settings window (540 px wide; language, temp folder, always on top, close action, screenshot-shortcut recorder) |
| `ui\note.html` | Screenshot window: the pinned screenshot, drag to move, eight-way corner/edge resize, hover-only close button |
| `ui\index.html` | Main window: also hosts the today's-todos bubble (month calendar, day list with add/delete/tick, read-only past days, floating switch) |
| `ui\todofloat.html` | Desktop todo panel: frosted glass, tick today's items, distinct done style, auto height |
| `ui\snip.html` | Screenshot selection overlay: drag to draw, move/resize, double-click or Enter to confirm, right-click or Esc to exit |
| `ui\cleanup.html` `ui\cleanup.css` `ui\cleanup.js` | Disk cleanup window: junk / large files / C: cleanup tabs |
| `src-tauri\src\cleanup\mod.rs` | Cleanup entry: task state, `cleanup-progress` events, disk/permission/path helpers, PowerShell `-EncodedCommand` runner, all cleanup commands |
| `src-tauri\src\cleanup\walk.rs` | Bounded-concurrency walker: size totals, large-file collection, folder aggregation, cancellable, modified-time/extension filters, no junction following |
| `src-tauri\src\cleanup\junk.rs` | 15 junk rules, scanning and cleaning (recycle bin, leftovers, drivers, registry) |
| `src-tauri\src\cleanup\reg.rs` | Registry reads, uninstall leftovers, orphan entries, old driver enumeration/backup/removal, apps on C: |
| `src-tauri\src\cleanup\large.rs` | Large-file scan and validated deletion |
| `src-tauri\src\cleanup\cdrive.rs` | C: space analysis, system cleanup actions, app sizes and migration |
| `src-tauri\src\cleanup\cache.rs` | App cache rules, per-app/age-bucket scan, risky chat media marking and guarded cleanup |
| `ui\docs.html` `ui\docs.js` `ui\docs.css` | The old standalone "document tool window" pages, **no longer opened** (logic moved into `renderer.js`), kept for later cleanup |
| `ui\vendor\emotion-ball\` | emotion-ball engine (rings / emotions / ball / engine, vendored as is) |
| `src-tauri\src\lib.rs` | Rust main process: windows and visible-region clipping, global mouse polling, dragging, downloads, clipboard, tray and context menu, config, document and disk-cleanup commands |
| `src-tauri\src\i18n.rs` | Main-process language state (`t(zh, en)`) for menus, tray, dialogs and document prompts |
| `src-tauri\src\drop_target.rs` | OLE drop target (dropped files → queue → notify the ball) |
| `src-tauri\src\docs\mod.rs` | Document job scheduling: format matrix, job thread, progress/done events, output folder |
| `src-tauri\src\face\models.rs` | Face model delivery: manifest verification, download, unpack into `face\v1`, `marker.json` |
| `src-tauri\src\face\mod.rs` | Face-matching job: group validation, sidecar thread (`catch_unwind`), `face-progress` events, Word output |
| `src-tauri\src\watermark\models.rs` | Watermark model delivery: manifest verification, download, unpack into `watermark\v1`; ort runtime reused from face |
| `src-tauri\src\watermark\mod.rs` | Watermark job: image validation, sidecar thread, `wm-progress` events, PNG output |
| `src-tauri\src\filesearch\mod.rs` | File-search job: drive / share enumeration, background scan threads, `fs-batch` / `fs-progress` / `fs-done` events, reveal and open |
| `src-tauri\src\filesearch\engine.rs` | File-search pure logic: keyword scoring, share-path normalization, skipped folders and depth-first walk (no tauri dependency, testable on its own) |
| `src-tauri\src\album\mod.rs` | Image layout: path validation, A4 grid docx assembly (absolutely positioned images, proportional scaling, automatic paging, grid-capacity unit tests), `album-progress` events |
| `src-tauri\src\extract\mod.rs` | File extraction: breadth-first walk over several folders, flat entries written into `文件提取结果.zip`, duplicate renaming, move mode deletes sources only after the archive is written, `ex-progress` / `ex-done` events |
| `src-tauri\src\idcard\mod.rs` | Card extraction job: file validation, sidecar launch, per-line progress, seven-column Excel via `rows_to_xlsx`, `idcard-progress` events |
| `src-tauri\src\idcard\models.rs` | OCR model delivery: det/rec/dictionary manifest verification, unpack into `idcard\v1`, onnxruntime reused from `face\v1\deps` |
| `src-tauri\src\note\mod.rs` | Screenshot: GDI capture, pinned window (borderless, always on top, off the taskbar), clipboard image (PNG + BMP), resize and close |
| `src-tauri\src\todo\mod.rs` | Today's todos: `/api/todo/*` calls with the activation code, the menu only emits `todo-open` (no window is built), the acrylic floating panel (plus DWM rounded corners), the 20-second midnight watcher and the events shared by bubble and panel |
| `src-tauri\src\note\hotkey.rs` | Shortcut parsing and press-edge detection: chord normalisation, capture-time suppression, dual VK handling for Win |
| `src-tauri\src\display\mod.rs` | Brightness / colour temperature: DDC/CI backlight and gamma software dimming paths, display enumeration, per-device persistence |
| `src-tauri\src\single.rs` | Single-instance mutex + named-pipe IPC: merges the processes Explorer starts for a multi-selection into one ball; `--fetch-pdf-deps` / `--elevated` are exempt |
| `src-tauri\src\shred\mod.rs` | Shred entry point: path queue, confirmation measurement, `shred-progress` / `shred-done` events, context-menu self-check |
| `src-tauri\src\shred\engine.rs` | Shred engine: walk and measure, random overwrite, delete with retry, delete-on-reboot, throttled progress (unit tests included) |
| `src-tauri\src\shred\shell.rs` | Registers / removes the Explorer verbs under `HKCU\Software\Classes\*\shell` and `Directory\shell`, then refreshes Explorer with `SHChangeNotify` |
| `src-tauri\src\shred\lock.rs` | Restart Manager lock detection and process termination (system-critical processes skipped) |
| `src-tauri\binaries\pdfconv\scripts\face_match.py` | Matching sidecar: detect / align / embed / assign / write Word, printing one JSON progress line per step |
| `src-tauri\binaries\pdfconv\scripts\watermark_erase.py` | Watermark sidecar: strokes + automatic watermark detection (top-hat / black-hat contrast, backplate detection), alpha un-blending first with LaMa fallback, alpha-blended write-back, one JSON progress line per step |
| `src-tauri\binaries\pdfconv\scripts\idcard_ocr.py` | Card OCR sidecar: PP-OCRv4 det/rec inference, document classification and field parsing (ID-number derivation, passport MRZ plus printed-name correction), one JSON progress line per step |
| `tools\face-models\` | Model packaging script, manifest and upload example (for COS delivery) |
| `deploy\watermark-models\` | Watermark model manifest and upload notes (for COS delivery) |
| `src-tauri\src\docs\` other modules | `office_ops` / `image_ops` / `pdf_ops` / `pdf_render` / `pdf_text` / `pdf_font` / `pdf_stream` / `pdf_extract` / `pdf_write` / `legacy` / `from_pdf` / `office_write` / `to_pdf` / `text_ops` / `pptx_write` / `zip_min` / `doc_binary` |
| `src-tauri\tauri.conf.json` | Window and packaging configuration |
| `tools\docs-smoke\` | End-to-end smoke test and fixtures for the document features |
| `src-tauri\icons\` | App icons: multi-size `icon.ico` (16/24/32/48/64/128/256), `icon.png` (512 px) and tray `tray.png` (32 px) |

## Implementation notes

- **No local Office / WPS required**: Word (DOC/DOCX) → PDF downloads a standalone LibreOffice layout engine from COS on first use and caches it for offline conversion. It preserves document fonts, page settings, tables, headers and footers. See [runtime deployment](deploy/word-runtime/README.md). Other converters retain their existing implementations.
- **Legacy `.doc`**: reads `WordDocument` / `0Table` / `1Table` out of the CFB container, extracts text through `PlcPcd` pieces, handles field codes, table cells and paragraph control characters, then emits structured blocks
- **All document interaction stays on the ball**: the main window is 500×620, but `SetWindowRgn` keeps only the visible region at the bottom right; expanding a bubble only enlarges the clickable region
- **Event routing**: document progress / done events go to the main window (`docs-progress` / `docs-done`); there is no separate `docs` window any more. Image layout and card extraction use the same bubble channel (`album-progress`, `idcard-progress`)
- **Image layout never touches Office**: the A4 content area is split into cells in twips (10466×14858), images are decoded, scaled to fit their cell and packed into `word/media`, then placed with `<wp:posOffset>` and paginated with `<w:pageBreakBefore/>`, so there are no table borders and nothing shifts (every grid capacity is unit-tested)
- **Card extraction is fully local**: PP-OCRv4 det/rec ONNX plus the Chinese dictionary are downloaded and sha256-verified on first use into `data\idcard\v1`, reusing the face onnxruntime overlay; PDFs are rendered page by page and docx images extracted before feeding the same OCR pipeline — nothing is uploaded
- **Note capture reuses the existing windows crate**: `GetDC` / `CreateCompatibleDC` / `BitBlt` / `GetDIBits` grab a top-down DIB, and the clipboard receives both PNG and BMP (WeChat and documents paste it directly), with no new screenshot crate. The global shortcut is polled with `GetAsyncKeyState`, pausing while recording so capture does not trigger itself
- **Two brightness paths**: `SetMonitorBrightness` (DDC/CI backlight) first, then `SetDeviceGammaRamp` software dimming as fallback; DDC/CI is a synchronous I2C call, serialised behind a mutex so several displays cannot interrupt each other, and values are stored per device name such as `\\.\DISPLAY1`
- **Drop safety**: a dropped file is only queued inside `IDropTarget::Drop`; the front end is notified after the OLE drag loop exits, so nothing drives WebView2 synchronously from the drop callback
- **Language switch**: the setting is saved through `config_set`, which rebuilds the tray menu and emits `config-changed` to the main and settings windows; the front end re-renders in place
- **One output folder**: `resolve_output_dir()` reads `temp_dir` from the config (default `%TEMP%\desktop-pet-tool`); "Open temp folder" opens it with the current run's outputs selected, and "Clean temp folder" acts on every artefact

## Known limitations

- Legacy binary **`.xls` (BIFF8)** and **`.ppt`** are not wired in yet; such files report "no available target format"
- `.doc` cannot be compressed directly; `.doc → docx` tables become tab-separated paragraphs (`.doc → pdf` does produce a full table grid)
- `xlsx → pdf` exports only the first worksheet; `pptx → pdf` is a text-first layout ("text + images + page title"); `pdf → xlsx` carries text only and does not rebuild tables
- `docx` tables do not repeat the header row across pages
- PDF rasterisation does not parse CFF/Type1 outlines, and `ICCBased` is always treated as RGB
- Scanned PDFs or PDFs without ToUnicode produce no text and fail with an error; run OCR first
- The embedded font is Noto Sans SC only (sans-serif); no serif font is embedded
- Face matching only handles frontal or near-frontal faces: profiles, occlusion, backlight and sunglasses tend to be missed. The detection viewport is fixed at 640, so enlarging the whole image does not improve small-face recall — cropping the face does
- Face matching does no OCR, so printed names or ID numbers on the visa photo are ignored; when the two groups differ in size, the extra people are listed on the last page instead of being force-paired
- Watermark removal infers from the marked region: pixels hidden under the watermark cannot be recreated from nothing, so large occlusions, violent texture changes or a watermark over a busy pattern may make the un-blending unreliable, fall back to inpainting and leave faint traces; the selection must cover the whole watermark (including the translucent backplate) or the uncovered part is left untouched; the CPU model takes tens of seconds on first load
- Image layout uses a fixed R×C grid per page, so tall images leave whitespace (scaled proportionally, never cropped); v1 adds no image captions, headers/footers or table borders
- Card extraction depends on a sharp, flat capture: glare, bent corners, photocopies, handwriting or documents outside the seven types tend to lose fields; when a passport MRZ is covered it must fall back to the printed name line and may still contain a typo, so spot-check the sheet after import
- Pinned screenshots (formerly "Desktop note") only live for the current session: quitting the app discards them (nothing is persisted or restored). With an empty shortcut nothing is registered, so use a chord such as `Ctrl+Shift+K`
- Today's todos needs the updated `dpt-server`: until the server runs a build with `/api/todo/*` the bubble reports a bad server response, and an unactivated device cannot use it at all (the same gate as translation). "Before today is read-only" is judged by the server's local date, so a server outside UTC+8 may flip that boundary a few hours early or late
- Screen brightness: only monitors with DDC/CI (usually external ones) can really change their backlight; the rest use software dimming (darker only). With HDR enabled the driver ignores gamma changes. Colour temperature spans 4600K–6500K
- Old-driver enumeration depends on `pnputil`: a standard user only sees a "requires administrator" note
- Shredding overwrites in software: SSD TRIM / wear levelling, cloud-sync version history and filesystem leftovers cannot be fully erased by any app. Files that cannot be deleted at all (mostly those needing administrator rights) are only scheduled for deletion on the next restart and stay in place until then
- App migration can fail for apps with services, drivers or self-updaters, and some apps refuse to start after their path changes. Quit the app before migrating
- C: analysis walks every file and can take minutes on a full or mechanical drive; it is cancellable. Only first-level folders are aggregated (`Users\<user>` goes one level deeper), and you can drill down for more
- DISM component cleanup can take 5–30 minutes; keep the window open
- File extraction never follows symlinks / junctions; the result is always `文件提取结果.zip` in the temp folder (a numeric suffix avoids clobbering an older one); duplicate names inside are renamed, never overwritten; one run handles at most 200,000 files; move mode deletes sources only after the archive is written

## Config file

`%APPDATA%\com.desktop-pet-tool.float\config.json` — stores the temp folder path, always-on-top, autostart, close behaviour, language (`lang`), the image-layout grid and direction (`albumCols` / `albumRows` / `albumDir`), the screenshot shortcut (`noteHotkey`, an empty array disables it), whether today's todos float on the desktop (`todoFloat`, boolean) and per-display brightness / colour temperature (`screenLevels`, keyed by device names such as `\\.\DISPLAY1`). The folder keeps the identifier `com.desktop-pet-tool.float` and does not change with the `dpt` display name.

