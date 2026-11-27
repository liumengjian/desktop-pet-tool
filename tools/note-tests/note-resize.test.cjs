// 便签等比缩放的前端逻辑测试：不依赖真实鼠标，直接把 note.html 的内联脚本
// 放进 vm 里跑，模拟 pointerdown / pointermove 并检查发给后端的缩放参数。
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

const source = fs.readFileSync('ui/note.html', 'utf8').match(/<script>([\s\S]*?)<\/script>/)[1];
const calls = [];
const events = {};
const win = { innerWidth: 400, innerHeight: 300 };

function classList() {
  const set = new Set();
  return {
    add: (n) => set.add(n),
    remove: (n) => set.delete(n),
    toggle: (n, on) => (on ? set.add(n) : set.delete(n)),
    contains: (n) => set.has(n),
  };
}

function zone(dir) {
  return {
    dataset: { dir },
    addEventListener: (type, fn) => { events['zone:' + dir + ':' + type] = fn; },
    setPointerCapture() {},
    releasePointerCapture() {},
  };
}

const zones = ['n', 's', 'w', 'e', 'nw', 'ne', 'sw', 'se'].map(zone);
const shot = {
  naturalWidth: 800,
  naturalHeight: 600,
  src: '',
  decode: async () => {},
};
const closeBtn = { addEventListener: () => {} };

const context = vm.createContext({
  console,
  setTimeout,
  requestAnimationFrame: () => 1,
  window: {
    get innerWidth() { return win.innerWidth; },
    get innerHeight() { return win.innerHeight; },
    addEventListener: (type, fn) => { events['window:' + type] = fn; },
    __TAURI__: {
      core: {
        invoke: async (name, args) => {
          calls.push([name, args]);
          if (name === 'note_get_note') return 'data:image/png;base64,AAAA';
          if (name === 'note_resize') {
            // 后端真的改了窗口尺寸，后续读到的 innerWidth/innerHeight 要跟着变
            win.innerWidth = args.w;
            win.innerHeight = args.h;
          }
          return null;
        },
      },
    },
  },
  document: {
    getElementById: (id) => (id === 'shot' ? shot : closeBtn),
    body: { classList: classList() },
    querySelectorAll: (sel) => (sel === '.rz' ? zones : []),
    addEventListener: () => {},
  },
});

vm.runInContext(source, context);
const settle = () => new Promise((r) => setTimeout(r, 20));
const fire = (type, x, y, extra = {}) => events['window:' + type](
  { pointerId: 1, screenX: x, screenY: y, clientX: x, clientY: y, ...extra },
);
const resizeAt = async (dir, dx, dy) => {
  events['zone:' + dir + ':pointerdown']({
    button: 0, pointerId: 1, screenX: 0, screenY: 0,
    currentTarget: zones.find((z) => z.dataset.dir === dir),
    preventDefault() {}, stopPropagation() {},
  });
  fire('pointermove', dx, dy);
  fire('pointerup', dx, dy, {});
  await settle(); // 等异步 invoke 落地
  return calls.filter(([n]) => n === 'note_resize').pop()[1];
};
const reset = () => { win.innerWidth = 400; win.innerHeight = 300; };

(async () => {
  await settle();
  assert.equal(calls.filter(([n]) => n === 'note_get_note').length, 1, '应取一次便签图片');

  // 1) 右下角拖动：宽高同时变大，比例不变，左上角固定
  reset();
  const se = await resizeAt('se', 40, 40);
  assert.equal(se.anchor, 'tl', '右下拉动应固定左上角');
  assert(se.w > 400 && se.h > 300, '右下拉动应变大');
  assert(Math.abs(se.h / se.w - 0.75) < 0.01, '比例应保持 4:3');
  assert.equal(se.cssW, 400, '上报的是缩放前的 CSS 宽');

  // 2) 左上角拖动：固定右下角
  reset();
  const nw = await resizeAt('nw', -40, -40);
  assert.equal(nw.anchor, 'br');
  assert(Math.abs(nw.h / nw.w - 0.75) < 0.01);

  // 3) 只拖右边：高度按比例跟着长，固定左上角
  reset();
  const e = await resizeAt('e', 100, 0);
  assert.equal(e.anchor, 'tl');
  assert.equal(e.w, 500, '右边右移 100 → 宽 500');
  assert.equal(e.h, 375, '高度按 4:3 换算');
  assert.equal(e.cssH, 300);

  // 4) 只拖左边：固定右上角，高度随宽度变化
  reset();
  const w = await resizeAt('w', 50, 0);
  assert.equal(w.anchor, 'tr');
  assert.equal(w.w, 350);
  assert.equal(w.h, 263);

  // 5) 拖上边：固定左下角；拖下边：固定左上角
  reset();
  assert.equal((await resizeAt('n', 0, -60)).anchor, 'bl');
  reset();
  assert.equal((await resizeAt('s', 0, 90)).anchor, 'tl');

  // 6) 缩到极小仍保持比例且不塌成 0
  reset();
  const tiny = await resizeAt('se', -4000, -4000);
  assert(tiny.w >= 60 && tiny.h >= 60, '最小尺寸不应小于 60');
  assert(Math.abs(tiny.h / tiny.w - 0.75) < 0.02, '极小尺寸也要保持比例');

  // 7) 放到极大有上限，且比例不变
  reset();
  const huge = await resizeAt('se', 4000, 4000);
  assert(huge.w <= 1600, '最多放大到 4 倍');
  assert(Math.abs(huge.h / huge.w - 0.75) < 0.01);

  // 8) 横向与纵向同时拖动时，取变化更大的方向，避免两轴互相打架
  reset();
  const mixed = await resizeAt('se', 20, 60);
  assert.equal(mixed.w, Math.round(300 * (360 / 300) * (4 / 3)), '纵向变化更大时应按纵向换算宽度');
  assert(Math.abs(mixed.h / mixed.w - 0.75) < 0.01);

  // 9) 贴边时高亮、贴右上角时让开关闭按钮
  reset(); // 上一轮缩放改过窗口尺寸，先恢复 400×300
  fire('pointermove', 2, 100, {});
  assert.equal(context.document.body.classList.contains('edge'), true, '贴左边应高亮');
  fire('pointermove', 398, 4, {});
  assert.equal(context.document.body.classList.contains('grip-ne'), true, '贴右上角应让开 ×');
  fire('pointermove', 200, 150, {});
  assert.equal(context.document.body.classList.contains('edge'), false);

  console.log('note-resize: 全部通过');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

