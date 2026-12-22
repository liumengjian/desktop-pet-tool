#!/usr/bin/env node
// 一键发版：自动算版本号 -> 问更新说明 -> 带签名构建 -> 推送 COS -> 回读校验
//
// 用 Node 写（而不是 PowerShell）：机器上只自带 Windows PowerShell 5.1，
// 脚本里的中文和 UTF-8 输出在 5.1 下容易乱码，Node 这边没有这类问题，而且 yarn 本来就在。
//
// 用法：
//   yarn push                       自动 +1 版本、问更新说明、构建、上传
//   yarn push -- --dry-run          只看会发什么版本，不动任何文件
//   node tools/release.mjs --version 1.2.0 --notes "改了啥"
//   node tools/release.mjs --skip-build        包已构建，只重生成清单并上传
//   node tools/release.mjs --skip-upload       只构建，不上传
//
// 前置：签名私钥 ~/.tauri/dpt-updater.key（丢了就再也发不出更新，务必离线备份）

import { createHash, createHmac } from 'node:crypto';
import { createReadStream, existsSync, readFileSync, statSync, writeFileSync, mkdirSync, copyFileSync, rmSync } from 'node:fs';
import { request } from 'node:https';
import { spawn, spawnSync } from 'node:child_process';
import { homedir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import readline from 'node:readline/promises';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
process.chdir(ROOT);

const BUCKET = 'prina-1413661498';
const REGION = 'ap-shanghai';
const COS_BASE = `https://${BUCKET}.cos.${REGION}.myqcloud.com/desktop-pet-tool/update`;
const KEY_PATH = join(homedir(), '.tauri', 'dpt-updater.key');
const CRED_PATH = join(homedir(), '.cos', 'dpt-upload.json');

const CONF = 'src-tauri/tauri.conf.json';
const PKG = 'package.json';
const CARGO = 'src-tauri/Cargo.toml';
const NSIS_DIR = 'src-tauri/target/release/bundle/nsis';
const DIST = 'dist/update';
// 版本说明的累积记录：每次发版往这里追加一条，再整份塞进 latest.json
const HISTORY = 'deploy/updater/notes-history.json';
// 清单里最多带这么多条。客户端只会用到「比本机版本新」的那几条，
// 留 60 条足够覆盖落后几十个版本的用户，清单体积也还在几 KB 以内。
const HISTORY_MAX = 60;

const tty = process.stdout.isTTY;
const c = (code, s) => (tty ? `\x1b[${code}m${s}\x1b[0m` : s);
const info = (s) => console.log(c(36, s));
const ok = (s) => console.log(c(32, s));
const warn = (s) => console.log(c(33, s));

// ---------- 参数 ----------
const argv = process.argv.slice(2);
const flag = (name) => argv.includes(`--${name}`);
const opt = (name) => {
    const i = argv.indexOf(`--${name}`);
    return i >= 0 ? argv[i + 1] : undefined;
};

if (flag('help') || flag('h')) {
    console.log('yarn push [--version 1.0.2] [--notes "说明"] [--dry-run] [--skip-build] [--skip-upload]');
    process.exit(0);
}

// ---------- 1. 版本号 ----------
const confText = readFileSync(CONF, 'utf8');
const current = (confText.match(/"version"\s*:\s*"([^"]+)"/) || [])[1];
if (!current) throw new Error('没能在 tauri.conf.json 里读到当前版本号');

let version = opt('version');
if (!version) {
    const [maj, min, patch] = current.split('.').map(Number);
    version = `${maj}.${min}.${patch + 1}`;
    info(`当前版本 ${current} -> 新版本 ${version}`);
}
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error(`版本号要写成 1.0.2 这种三段式：${version}`);

// ---------- 2. 更新说明 ----------
let notes = opt('notes');
let rl;
const ask = async (question) => {
    if (!process.stdin.isTTY) return '';
    rl ??= readline.createInterface({ input: process.stdin, output: process.stdout });
    return (await rl.question(question)).trim();
};

if (notes === undefined) {
    console.log('');
    notes = await ask('请输入本次更新说明（回车跳过）：');
}
if (!notes) notes = '常规更新';
console.log(`更新说明：${notes}`);

// ---------- 2.5 版本说明历史 ----------
// 客户端只展示「比本机版本新」的条目：1.0.5 升 1.0.8 只看到 1.0.6 / 1.0.7 / 1.0.8，
// 装完再查一条都不剩。历史存在仓库里，每次发版追加，随 latest.json 一起下发。
const pubDate = new Date().toISOString().replace(/\.\d{3}Z$/, 'Z');

const cmpVersion = (a, b) => {
    const pa = String(a).split('.').map((n) => parseInt(n, 10) || 0);
    const pb = String(b).split('.').map((n) => parseInt(n, 10) || 0);
    for (let i = 0; i < 3; i += 1) {
        const d = (pa[i] || 0) - (pb[i] || 0);
        if (d !== 0) return d;
    }
    return 0;
};

function loadHistory() {
    if (!existsSync(HISTORY)) return [];
    try {
        const arr = JSON.parse(readFileSync(HISTORY, 'utf8'));
        if (!Array.isArray(arr)) throw new Error('顶层不是数组');
        return arr.filter((e) => e && typeof e.version === 'string');
    } catch (e) {
        warn(`历史说明读不出来，本次按空历史处理：${e.message}`);
        return [];
    }
}

// 重发同一版本、或用 --version 回填旧号重发时，同版本旧条目让位给这次的新说明
const history = loadHistory()
    .filter((e) => cmpVersion(e.version, version) < 0)
    .concat([{ version, notes, date: pubDate }])
    .sort((a, b) => cmpVersion(a.version, b.version))
    .slice(-HISTORY_MAX);

info(`历史说明 ${history.length} 条：${history.map((e) => `v${e.version}`).join(' · ')}`);

if (flag('dry-run')) {
    console.log('');
    info(`[dry-run] 将发布 ${version}，说明：${notes}`);
    console.log(`[dry-run] 安装包：dpt_${version}_x64-setup.exe`);
    console.log(`[dry-run] 清单地址：${COS_BASE}/latest.json`);
    console.log(`[dry-run] 清单会带上以上 ${history.length} 条历史；举例：`);
    console.log(`[dry-run]   本机 1.0.5 的用户会看到 ${history.filter((e) => cmpVersion(e.version, '1.0.5') > 0).map((e) => `v${e.version}`).join('、') || '（无）'}`);
    console.log(`[dry-run]   本机 ${version} 的用户会看到（无，已是最新）`);
    rl?.close();
    process.exit(0);
}
rl?.close();

// ---------- 3. 写版本号（失败必须整段退回去） ----------
console.log('');
info(`[1/4] 写入版本号 ${version}`);

// 版本号只能在构建前写：tauri build 从 tauri.conf.json 取版本，安装包文件名也依赖它。
// 但构建/上传任何一步失败、或中途 Ctrl+C，都不该把它留在磁盘上 ——
// 否则下次 push 会在错的版本上再 +1，空跳号，还要人工记住用 --version 补救。
const LOCK = 'src-tauri/Cargo.lock';
const snapshots = new Map(); // 文件 -> 写入前的原文
let released = false;        // 已经有东西真正发出去：此后的版本号必须保留
let historyBefore;           // 历史说明文件写入前的内容（null = 原本不存在，undefined = 还没写）

function rollbackVersion(reason) {
    let touched = false;
    for (const [file, text] of snapshots) {
        try {
            if (readFileSync(file, 'utf8') === text) continue;
            writeFileSync(file, text, 'utf8');
            console.log(`      已还原 ${file}`);
            touched = true;
        } catch { /* 还原失败不阻断退出 */ }
    }
    // 历史说明同样要还原：否则会留下一条没真正发出去的版本
    if (historyBefore !== undefined) {
        try {
            if (historyBefore === null) {
                if (existsSync(HISTORY)) rmSync(HISTORY, { force: true });
            } else {
                writeFileSync(HISTORY, historyBefore, 'utf8');
            }
            console.log(`      已还原 ${HISTORY}`);
            touched = true;
        } catch { /* 忽略 */ }
    }
    // Cargo.lock 的那条版本是 cargo 在构建时跟着同步的，单独改回去
    try {
        if (existsSync(LOCK)) {
            const text = readFileSync(LOCK, 'utf8');
            const re = /(name = "desktop-pet-tool"\r?\nversion = ")[^"]+(")/;
            if (re.test(text)) {
                writeFileSync(LOCK, text.replace(re, `$1${current}$2`), 'utf8');
                touched = true;
            }
        }
    } catch { /* 忽略 */ }
    if (touched) warn(`版本号已退回 ${current}（${reason}）。修好后直接重跑 yarn push 即可，不会跳号。`);
}

function cleanup(reason) {
    if (released) return;
    released = true; // 防止 exit / SIGINT 重复触发
    rollbackVersion(reason);
}
process.on('exit', (code) => { if (code !== 0) cleanup(`退出码 ${code}`); });
process.on('SIGINT', () => { cleanup('已中断'); process.exit(130); });

const replaceFirst = (file, pattern, to) => {
    const text = readFileSync(file, 'utf8');
    const re = new RegExp(pattern, 'm');
    if (!re.test(text)) throw new Error(`${file} 里没有找到版本号字段`);
    if (!snapshots.has(file)) snapshots.set(file, text);
    writeFileSync(file, text.replace(re, to), 'utf8');
    console.log(`      ${file}`);
};

replaceFirst(CONF, `"version":\\s*"${current}"`, `"version": "${version}"`);
replaceFirst(PKG, `"version":\\s*"${current}"`, `"version": "${version}"`);
replaceFirst(CARGO, `^version = "${current}"`, `version = "${version}"`);

// ---------- 4. 构建 ----------
if (!existsSync(KEY_PATH)) {
    throw new Error(`找不到签名私钥：${KEY_PATH}\n生成命令：npx tauri signer generate -w ${KEY_PATH} --ci`);
}

const exeName = `dpt_${version}_x64-setup.exe`;
const exePath = join(NSIS_DIR, exeName);
const sigPath = `${exePath}.sig`;

if (flag('skip-build')) {
    info('[2/4] 跳过构建');
    if (!existsSync(exePath)) throw new Error(`没找到安装包：${exePath}（版本号对上没？）`);
} else {
    info('[2/4] 构建 NSIS 安装包（带签名，几分钟）...');
    const r = spawnSync('npm run build:win', {
        stdio: 'inherit',
        shell: true,
        env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY: KEY_PATH, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: '' },
    });
    if (r.status !== 0) {
        throw new Error(`构建失败（退出码 ${r.status}）`);
    }
}
if (!existsSync(sigPath)) throw new Error(`没找到签名文件：${sigPath}（构建时是不是漏了 TAURI_SIGNING_PRIVATE_KEY？）`);

// ---------- 5. 本地待上传文件 ----------
info('[3/4] 生成 latest.json');
const verDir = join(DIST, version);
mkdirSync(verDir, { recursive: true });
mkdirSync(join(DIST, 'latest'), { recursive: true });

copyFileSync(exePath, join(verDir, exeName));
copyFileSync(sigPath, join(verDir, `${exeName}.sig`));
copyFileSync(exePath, join(DIST, 'latest', 'dpt-setup-latest.exe'));

const signature = readFileSync(sigPath, 'utf8').trim();
const manifest = {
    version,
    notes,
    pub_date: pubDate,
    // 客户端据此列出「本机版本之后」的每一条说明，老的字段 notes 仍只放本版
    notes_history: history,
    platforms: {
        'windows-x86_64': {
            signature,
            url: `${COS_BASE}/${version}/${exeName}`,
        },
    },
};

// 历史文件是下次发版接着往下写的来源，和清单一起落盘（上传失败会随版本号一起回滚）
historyBefore = existsSync(HISTORY) ? readFileSync(HISTORY, 'utf8') : null;
mkdirSync(dirname(HISTORY), { recursive: true });
writeFileSync(HISTORY, `${JSON.stringify(history, null, 2)}\n`, 'utf8');
console.log(`      ${HISTORY}`);

const manifestPath = join(DIST, 'latest.json');
writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

// 上传顺序：先小后大，清单最后。否则用户可能拿到指向不存在文件的清单。
const objects = [
    { local: join(verDir, `${exeName}.sig`), key: `desktop-pet-tool/update/${version}/${exeName}.sig`, type: 'application/octet-stream', cache: 'max-age=31536000', label: '签名' },
    { local: join(verDir, exeName), key: `desktop-pet-tool/update/${version}/${exeName}`, type: 'application/octet-stream', cache: 'max-age=31536000', label: '安装包' },
    { local: join(DIST, 'latest', 'dpt-setup-latest.exe'), key: 'desktop-pet-tool/update/latest/dpt-setup-latest.exe', type: 'application/octet-stream', cache: 'max-age=60', label: '手动下载副本' },
    { local: manifestPath, key: 'desktop-pet-tool/update/latest.json', type: 'application/json', cache: 'max-age=60', label: '清单' },
];

// ---------- 6. 上传 ----------
const sha1hex = (s) => createHash('sha1').update(s, 'utf8').digest('hex');
const hmacHex = (key, s) => createHmac('sha1', key).update(s, 'utf8').digest('hex');

// COS V5 签名：只把 host 放进签名头，Content-Type / Cache-Control 走普通头
function cosAuthorization(cred, host, key) {
    const now = Math.floor(Date.now() / 1000);
    const keyTime = `${now};${now + 3600}`;
    const httpString = `put\n/${key}\n\nhost=${host}\n`;
    const stringToSign = `sha1\n${keyTime}\n${sha1hex(httpString)}\n`;
    const signKey = hmacHex(cred.secretKey, keyTime);
    const signature = hmacHex(signKey, stringToSign);
    return `q-sign-algorithm=sha1&q-ak=${cred.secretId}&q-sign-time=${keyTime}&q-key-time=${keyTime}`
        + `&q-header-list=host&q-url-param-list=&q-signature=${signature}`;
}

function cosPut(cred, { local, key, type, cache }) {
    return new Promise((resolve, reject) => {
        const host = `${BUCKET}.cos.${REGION}.myqcloud.com`;
        const size = statSync(local).size;
        const req = request({
            hostname: host,
            port: 443,
            method: 'PUT',
            path: `/${key}`,
            headers: {
                Authorization: cosAuthorization(cred, host, key),
                'Content-Type': type,
                'Cache-Control': cache,
                'Content-Length': size,
            },
        }, (res) => {
            let body = '';
            res.setEncoding('utf8');
            res.on('data', (d) => { body += d; });
            res.on('end', () => resolve({ status: res.statusCode, body }));
        });
        req.on('error', reject);
        createReadStream(local).pipe(req);
    });
}

async function loadCredential() {
    if (process.env.COS_SECRET_ID && process.env.COS_SECRET_KEY) {
        return { secretId: process.env.COS_SECRET_ID, secretKey: process.env.COS_SECRET_KEY };
    }
    if (existsSync(CRED_PATH)) {
        const saved = JSON.parse(readFileSync(CRED_PATH, 'utf8'));
        if (saved.secretId && saved.secretKey) return saved;
    }
    if (!process.stdin.isTTY) {
        throw new Error(`没有 COS 上传凭据。设置环境变量 COS_SECRET_ID / COS_SECRET_KEY，或创建 ${CRED_PATH}`);
    }
    warn(`首次推送需要 COS 密钥（会存到 ${CRED_PATH}，不进仓库；建议用只给这个桶写权限的子账号）`);
    rl = readline.createInterface({ input: process.stdin, output: process.stdout });
    const secretId = (await rl.question('SecretId：')).trim();
    const secretKey = (await rl.question('SecretKey：')).trim();
    rl.close();
    if (!secretId || !secretKey) throw new Error('密钥不能为空');
    mkdirSync(dirname(CRED_PATH), { recursive: true });
    writeFileSync(CRED_PATH, `${JSON.stringify({ secretId, secretKey }, null, 2)}\n`, 'utf8');
    warn(`已保存到 ${CRED_PATH}`);
    return { secretId, secretKey };
}

if (flag('skip-upload')) {
    info('[4/4] 跳过上传，文件已就绪：');
    objects.forEach((o) => console.log(`      ${o.local}  ->  ${o.key}`));
    released = true; // 有意保留这次构建的版本号，之后可用 --skip-build 补传
    process.exit(0);
}

console.log('');
const firstPublish = await new Promise((resolve) => {
    const host = `${BUCKET}.cos.${REGION}.myqcloud.com`;
    const req = request({ hostname: host, path: '/desktop-pet-tool/update/latest.json', method: 'GET' }, (res) => {
        res.resume();
        resolve(res.statusCode === 404);
    });
    req.on('error', () => resolve(false));
    req.end();
});

const coscliOk = spawnSync('coscli --version', { shell: true, stdio: 'ignore' }).status === 0;
// 签名、安装包、手动下载副本互不依赖，可并行上传（两个 52MB 各 35s 串行太慢）；
// 清单必须最后传，否则客户端可能拿到指向还没传完的安装包的清单。
const manifestObj = objects[objects.length - 1];
const payloadObjs = objects.slice(0, -1);
if (coscliOk) {
    info('[4/4] 用 coscli 上传');
    const coscliPut = (o) => new Promise((resolve, reject) => {
        console.log(`      -> ${o.key}`);
        const p = spawn(`coscli cp "${o.local}" "cos://${BUCKET}/${o.key}" --endpoint cos.${REGION}.myqcloud.com`, { shell: true, stdio: 'inherit' });
        p.on('error', reject);
        p.on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`上传失败：${o.key}（退出码 ${code}）`))));
    });
    await Promise.all(payloadObjs.map(coscliPut));
    await coscliPut(manifestObj);
} else {
    info('[4/4] 直连 COS 上传');
    const cred = await loadCredential();
    const cosPutChecked = async (o) => {
        const mb = (statSync(o.local).size / 1024 / 1024).toFixed(2);
        process.stdout.write(`      ${o.label}  ${mb} MB ... `);
        const res = await cosPut(cred, o);
        if (res.status !== 200) {
            console.log('');
            throw new Error(`上传 ${o.key} 失败：HTTP ${res.status}\n${res.body}\n`
                + '（403 多为密钥或桶权限问题；也可装 coscli，或手动上传）');
        }
        console.log('OK');
    };
    await Promise.all(payloadObjs.map(cosPutChecked));
    await cosPutChecked(manifestObj);
}

// 四个对象都传上去了，版本号必须留住，不能再回滚
released = true;

// ---------- 7. 回读校验 ----------
console.log('');
info('校验远端清单...');
try {
    const remote = await new Promise((resolve, reject) => {
        const host = `${BUCKET}.cos.${REGION}.myqcloud.com`;
        const req = request({ hostname: host, path: `/desktop-pet-tool/update/latest.json?t=${Date.now()}`, method: 'GET' }, (res) => {
            let body = '';
            res.setEncoding('utf8');
            res.on('data', (d) => { body += d; });
            res.on('end', () => resolve(body));
        });
        req.on('error', reject);
        req.end();
    });
    const remoteJson = JSON.parse(remote);
    if (remoteJson.version === version) ok(`OK  ${COS_BASE}/latest.json 已是 ${version}`);
    else warn(`远端还是 ${remoteJson.version}，可能是 CDN/缓存未刷新`);
} catch (e) {
    warn(`回读失败（不影响已上传的文件）：${e.message}`);
}

console.log('');
ok(`发版完成：${version}`);
if (firstPublish) {
    warn('这是第一次发布清单：老版本没有更新能力，需要手动把安装包发给同事装一次。');
}
console.log(`安装包：${join(DIST, version, exeName)}`);
