// 构建 NSIS 安装包，顺便把签名私钥喂给 tauri。
//
// 为什么需要这一层：tauri.conf.json 里开了 createUpdaterArtifacts，构建时必须能找到
// 签名私钥，否则 tauri 会在打包最后一步直接报
// "A public key has been found, but no private key"。
// 直接跑 `yarn build:win` 走的是 `tauri build`，环境变量里没有私钥，所以会失败。
//
// 用法：
//   yarn build            等价 tauri build（全部 bundle 类型）
//   yarn build:win        只出 NSIS 安装包
//   TAURI_SIGNING_PRIVATE_KEY=/path/to/key yarn build:win   换一把钥匙

import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const KEY_PATH = join(homedir(), '.tauri', 'dpt-updater.key');

const key = process.env.TAURI_SIGNING_PRIVATE_KEY || KEY_PATH;
if (!existsSync(key)) {
    console.error(`\n找不到签名私钥：${key}`);
    console.error('自动更新包必须签名，缺了这把钥匙 tauri 会拒绝打包。');
    console.error('要么把私钥放回这个位置，要么用 TAURI_SIGNING_PRIVATE_KEY 指定路径。\n');
    process.exit(1);
}

const args = ['build', ...process.argv.slice(2)];
console.log(`> tauri ${args.join(' ')}   (signing key: ${key})`);

const r = spawnSync('tauri', args, {
    stdio: 'inherit',
    shell: true,
    env: {
        ...process.env,
        TAURI_SIGNING_PRIVATE_KEY: key,
        // 私钥没设口令，给空串；不设这个 tauri 会去交互询问，CI 里会卡住
        TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? '',
    },
});

process.exit(r.status ?? 1);
