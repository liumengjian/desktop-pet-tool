#!/usr/bin/env node
// 备用脚本：把豆包 CLI 原生包上传到 COS（desktop-pet-tool/doubao-cli/<版本>/...）。
// 注意：客户端现已直接从豆包官方 CDN 下载（见 src-tauri/src/doubao/mod.rs 的 ZIP_URL），
// 默认不再需要上传到 COS；仅当官方 CDN 不可用、要临时切回 COS 时才用本脚本。
// 使用时需先把签名的 zip 放回 deploy/doubao-cli/pack/（该目录已在 .gitignore 中忽略）。
// 凭据与 tools/release.mjs 一致：~/.cos/dpt-upload.json 或环境变量 COS_SECRET_ID/COS_SECRET_KEY。
//
// 用法：node deploy/doubao-cli/upload.mjs

import { createHash, createHmac } from 'node:crypto';
import { createReadStream, existsSync, readFileSync, statSync } from 'node:fs';
import { request } from 'node:https';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const DIR = dirname(fileURLToPath(import.meta.url));
const BUCKET = 'prina-1413661498';
const REGION = 'ap-shanghai';
const HOST = `${BUCKET}.cos.${REGION}.myqcloud.com`;
const PREFIX = 'desktop-pet-tool/doubao-cli';
const CRED_PATH = join(homedir(), '.cos', 'dpt-upload.json');

const VERSION = '2.41.1';
const ZIP_NAME = `doubao-cli-${VERSION}-win-x64-signed.zip`;
const ZIP_PATH = join(DIR, 'pack', ZIP_NAME);
const EXPECTED_SHA = 'dbf4681ffd4ec730d30f5932c6283805623a78985bfce2668a84634d9bd12935';

if (!existsSync(ZIP_PATH)) throw new Error(`找不到安装包：${ZIP_PATH}`);
const sha256 = createHash('sha256').update(readFileSync(ZIP_PATH)).digest('hex');
if (sha256 !== EXPECTED_SHA) throw new Error(`SHA-256 不匹配：${sha256}`);

let cred;
if (process.env.COS_SECRET_ID && process.env.COS_SECRET_KEY) {
    cred = { secretId: process.env.COS_SECRET_ID, secretKey: process.env.COS_SECRET_KEY };
} else if (existsSync(CRED_PATH)) {
    cred = JSON.parse(readFileSync(CRED_PATH, 'utf8'));
} else {
    throw new Error(`没有 COS 上传凭据：${CRED_PATH}`);
}

const sha1hex = (s) => createHash('sha1').update(s, 'utf8').digest('hex');
const hmacHex = (key, s) => createHmac('sha1', key).update(s, 'utf8').digest('hex');

function cosAuthorization(key) {
    const now = Math.floor(Date.now() / 1000);
    const keyTime = `${now};${now + 3600}`;
    const httpString = `put\n/${key}\n\nhost=${HOST}\n`;
    const stringToSign = `sha1\n${keyTime}\n${sha1hex(httpString)}\n`;
    const signKey = hmacHex(cred.secretKey, keyTime);
    const signature = hmacHex(signKey, stringToSign);
    return `q-sign-algorithm=sha1&q-ak=${cred.secretId}&q-sign-time=${keyTime}&q-key-time=${keyTime}`
        + `&q-header-list=host&q-url-param-list=&q-signature=${signature}`;
}

function cosPut(local, key, type, cache) {
    return new Promise((resolve, reject) => {
        const size = statSync(local).size;
        const req = request({
            hostname: HOST, port: 443, method: 'PUT', path: `/${key}`,
            headers: {
                Authorization: cosAuthorization(key),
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

const remoteZip = `${PREFIX}/${VERSION}/${ZIP_NAME}`;
const manifestLocal = join(DIR, 'pack', 'manifest.json');
const manifest = {
    version: VERSION,
    platforms: {
        'win32-x64': {
            url: `https://${HOST}/${remoteZip}`,
            sha256,
            bytes: statSync(ZIP_PATH).size,
            root: `doubao-cli-${VERSION}-win-x64`,
            exe: `doubao-cli-${VERSION}-win-x64/doubao.exe`,
        },
    },
};
const fs = await import('node:fs');
fs.writeFileSync(manifestLocal, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

const mb = (statSync(ZIP_PATH).size / 1024 / 1024).toFixed(1);
console.log(`上传 ${ZIP_NAME}（${mb} MB）...`);
const t0 = Date.now();
const r1 = await cosPut(ZIP_PATH, remoteZip, 'application/zip', 'max-age=31536000');
if (r1.status !== 200) throw new Error(`上传安装包失败：HTTP ${r1.status}\n${r1.body}`);
console.log(`  安装包 OK（${((Date.now() - t0) / 1000).toFixed(1)}s）`);

const r2 = await cosPut(manifestLocal, `${PREFIX}/${VERSION}/manifest.json`, 'application/json', 'max-age=300');
if (r2.status !== 200) throw new Error(`上传清单失败：HTTP ${r2.status}\n${r2.body}`);
console.log(`  清单 OK：https://${HOST}/${PREFIX}/${VERSION}/manifest.json`);
console.log(`  安装包地址：https://${HOST}/${remoteZip}`);