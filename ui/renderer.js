// ===== Tauri 桥接层（替代 Electron preload，接口保持 window.api.* 不变） =====
window.api = {
  startDownload: (url) => window.__TAURI__.core.invoke('download_start', { url }),
  onProgress: (cb) => window.__TAURI__.event.listen('download-progress', (e) => cb(e.payload)),
  getConfig: () => window.__TAURI__.core.invoke('config_get'),
  setConfig: (cfg) => window.__TAURI__.core.invoke('config_set', { newCfg: cfg }),
  pickTempDir: () => window.__TAURI__.core.invoke('config_pick_temp_dir'),
  // 右键悬浮球：先取菜单模型（条目 / 文案 / 勾选状态由主进程按当前语言与授权状态给），
  // 再按 id 回调执行。菜单本身在前端自绘，不再用 Windows 原生菜单。
  menuModel: () => window.__TAURI__.core.invoke('context_menu_model'),
  menuAction: (id) => window.__TAURI__.core.invoke('context_menu_action', { id }),
  // 打开上次右键用过的工具；没有记录时返回 false（前端据此回落到收起气泡）
  openLastTool: () => window.__TAURI__.core.invoke('open_last_tool'),
  // 主进程要求「输入激活码」时也会走这个事件，payload.mode 区分用途
  onActivateInput: (cb) => window.__TAURI__.event.listen('float-activate-input', (e) => cb(e.payload || {})),
  // 气泡里直接激活，不再打开任何窗口
  activate: (code) => window.__TAURI__.core.invoke('license_activate', { code }),
  // 气泡里直接登录管理员（不再开授权窗口的 login 视图）
  adminLogin: (username, password) => window.__TAURI__.core.invoke('admin_login_cmd', { username, password }),
  // 取一次「未激活」待提示标志（事件可能在监听注册前就发过了）
  promptTake: () => window.__TAURI__.core.invoke('license_prompt_take'),
  // 点「请输入激活码」气泡 → 打开激活窗口
  openLicense: () => window.__TAURI__.core.invoke('license_open'),
  onToast: (cb) => window.__TAURI__.event.listen('float-toast', (e) => cb(e.payload)),
  notifyBlur: () => window.__TAURI__.core.invoke('notify_blur'),
  // 上报「屏幕上有东西」的形状（球、气泡、菜单…）。后端直接拿它当窗口可见区域：
  // 形状以外既不绘制也不接收鼠标，透明留白就不会再挡住下面的程序。
  // 同一个 invoke 一条通路，不用再单独改窗口尺寸。
  setHitShapes: (shapes, cssW) => window.__TAURI__.core.invoke('window_shapes', {
    shapes, cssW,
  }),
  startDrag: () => window.__TAURI__.core.invoke('drag_start'),
  stopDrag: () => window.__TAURI__.core.invoke('drag_end'),
  requestClose: () => window.__TAURI__.core.invoke('request_close'),
  onGlobalMouse: (cb) => window.__TAURI__.event.listen('mouse-global', (e) => cb(e.payload)),
  onOutsideClick: (cb) => window.__TAURI__.event.listen('mouse-outside-click', () => cb())
};

const btn = document.getElementById('floatButton');
const miniClose = document.getElementById('miniClose');
let ballHovered = false;
const bubble = document.getElementById('bubble');
const bubbleClose = document.getElementById('bubbleClose');
const urlInput = document.getElementById('urlInput');
const progressWrap = document.getElementById('progressWrap');
const progressFill = document.getElementById('progressFill');
const progressText = document.getElementById('progressText');
const statusText = document.getElementById('statusText');
const msgBubble = document.getElementById('msgBubble');
const bubbleTitle = document.querySelector('#bubble .bubble-title');
const adminUser = document.getElementById('adminUser');
const adminPass = document.getElementById('adminPass');
const adminRow = document.getElementById('adminRow');
const adminGo = document.getElementById('adminGo');
// 输入气泡三种用途：url = 粘贴文件链接下载；license = 输入激活码；admin = 管理员登录
let inputMode = 'url';
let activating = false;
let adminLogining = false;

// ===== emotion-ball 表情引擎 =====
// 球体 / 眼睛 / 表情 / 粒子全部由引擎在 #eb-render 内渲染；
// idle:false 关闭引擎自带空闲逻辑，沿用下方现有计时器（1分50秒困 / 2分钟睡）
const ball = EmotionBall.create('#eb-render', {
  emotion: '02',    // 默认：待机放空
  shape: 'blob',    // 圆胖形，最接近现有圆球
  idle: false,      // 空闲计时由 renderer.js 控制
  eyeScale: 1.3,    // 小窗口（64px 主体）下放大眼睛保证可读（1.6 过大会连眼，取 1.3）
  eyeGap: 12,       // 左右眼各外推 12 单位，拉开间距防止眯眼/注视时连到一起
  zzzScale: 3.0     // 睡眠 zzz 放大 2 倍（64px 小窗下更清晰）
});

// ===== 宠物主体（外观样式选「宠物」时启用） =====
// 素材约定：ui/pets/<id>/ 下，1024×1024 统一画布、脚底锚点居中底对齐；
// 动作视频是带 alpha 通道的 VP9 WebM（体积小、WebView2 硬解），静帧 rest.png 兜底。
const PET_DISPLAY_SIZE = 160; // 宠物在桌面上的显示边长（CSS px），与球径设置无关
const PET_IDS = ['lihua', 'bichon', 'jianzhou', 'cowcat', 'orangecat', 'ragdoll', 'bluecat', 'goldcat', 'golden', 'calico', 'corgi', 'silvercat'];
// 每个动作由 1~N 段片段顺序组成：[文件名, 是否循环]
// - 循环片段用「正放+倒放」重编码（key_video.py --pingpong），首尾严格无缝；
// - 非循环片段播完自动进下一段；链的末尾播完自动回 idle；
// - 所有片段首尾都是「端坐姿势」，互相切换时在同一帧内硬切（不做透明度混合，避免双曝光残影）。
const PET_ACTIONS = {
  idle:  { clips: [['idle.webm', true]] },                             // 待机：呼吸/眨眼/摆尾循环
  greet: { clips: [['greet.webm', false]] },                           // 点击：抬爪打招呼
  happy: { clips: [['happy.webm', false]] },                           // 开心（复制成功）
  sad:   { clips: [['sad.webm', false]] },                             // 失落（复制失败）
  angry: { clips: [['angry.webm', false]] },                           // 生气（连点三下，播一遍）
  yawn:  { clips: [['yawn.webm', false]] },                            // 困（闲置 1'50"）
  work:  { clips: [['work.webm', true]] },                             // 专注干活（进度环显示时，循环）
  // 睡觉：先播一次「坐下→趴下蜷成团」进入过渡，再切无缝循环的蜷睡（身体不动、尾巴偶尔一甩）
  sleep: { clips: [['sleep.webm', false], ['sleep_loop.webm', true]] },
  // 醒来：蜷睡→抬起头坐起（sleep 倒放），接一个哈欠，最后回待机
  wake:  { clips: [['wake.webm', false], ['yawn.webm', false]] }
};
// 旧表情 id → 宠物动作
const EMOTION_TO_PET = {
  '00': 'sleep', // 睡眠
  '02': 'idle',  // 待机放空
  '10': 'happy', // 开心
  '12': 'sad',   // 失落
  '15': 'yawn',  // 疲惫（困）
  '21': 'angry'  // 生气
};
let petStyle = 'ball';
let petId = 'lihua';
let petEnabled = false;
let activePetId = '';
let petWorking = false;
let currentMood = '02';
const petStage = document.getElementById('petStage');
const petCanvas = document.getElementById('petCanvas');
const petCtx = petCanvas ? petCanvas.getContext('2d') : null;
const petVideos = [document.getElementById('petVideoA'), document.getElementById('petVideoB')];
const petStill = document.getElementById('petStill');

// 宠物播放器：两个隐藏 <video> 做解码源（后台交替播放），唯一可见层是 <canvas>。
// 每出一帧把「当前活动视频」画到 canvas 上；切换动作只是换绑到新视频，
// 同一个 canvas 在同一帧内换成新画面——不会两层叠影（残影），也没有两个 video 切显隐的空帧（闪动）。
// 支持多段动作链（sleep/wake），one-shot 播完自动进下一段或回待机；素材缺失/解码失败退回静帧 rest.webp。
const PetPlayer = {
  base: '',
  active: 0,
  action: '',   // 逻辑动作名（播放链中保持不变：sleep 第二段仍在播 sleep）
  seq: 0,
  pending: null, // 正在加载/等待首帧的目标 video（防止被上一次切换的清理误清）
  rvfcVideo: null,
  rvfcId: 0,
  queue: [],     // 排队等待播放的动作（不打断当前动作，播完这一遍再切）
  init(id) {
    const base = 'pets/' + id + '/';
    if (this.base === base) return;
    this.stop();
    this.base = base;
    const stillUrl = base + 'rest.webp';
    if (petStill.getAttribute('src') !== stillUrl) petStill.src = stillUrl;
  },
  // 把当前活动视频的当前帧画到 canvas（透明底视频直接保留 alpha）
  present() {
    const v = petVideos[this.active];
    if (!petCtx || !v || v.readyState < 2) return;
    petCtx.clearRect(0, 0, petCanvas.width, petCanvas.height);
    petCtx.drawImage(v, 0, 0, petCanvas.width, petCanvas.height);
    petStage.classList.add('video-ready');
  },
  // 逐帧回调：只负责把当前帧画到 canvas
  tickFrame(v) {
    if (this.rvfcVideo !== v) return;
    this.present();
  },
  // 跟随指定视频逐帧重绘（requestVideoFrameCallback 只在有新帧时回调，24fps 视频不会白跑）
  bindFrames(v) {
    this.unbindFrames();
    if (!v) return;
    this.rvfcVideo = v;
    if (typeof v.requestVideoFrameCallback === 'function') {
      const tick = () => {
        if (this.rvfcVideo !== v) return;
        this.tickFrame(v);
        if (this.rvfcVideo !== v) return;
        this.rvfcId = v.requestVideoFrameCallback(tick);
      };
      this.rvfcId = v.requestVideoFrameCallback(tick);
    } else {
      // 兜底：老内核没有逐帧回调时用 ~30fps 定时重绘
      this.rvfcId = setInterval(() => { if (this.rvfcVideo === v) this.tickFrame(v); }, 33);
    }
  },
  unbindFrames() {
    const v = this.rvfcVideo;
    if (v && this.rvfcId) {
      if (typeof v.cancelVideoFrameCallback === 'function') {
        try { v.cancelVideoFrameCallback(this.rvfcId); } catch (e) { /* ignore */ }
      } else {
        clearInterval(this.rvfcId);
      }
    }
    this.rvfcVideo = null;
    this.rvfcId = 0;
  },
  clearCanvas() {
    if (petCtx) petCtx.clearRect(0, 0, petCanvas.width, petCanvas.height);
  },
  stop() {
    this.seq++;
    this.unbindFrames();
    this.clearCanvas();
    petVideos.forEach((v) => {
      v.onplaying = v.oncanplay = v.onended = v.onerror = null;
      v.pause();
      v.removeAttribute('src');
      v.load();
    });
    petStage.classList.remove('video-ready');
    this.action = '';
    this.pending = null;
    this.queue.length = 0;
  },
  play(name, opts) {
    opts = opts || {};
    if (!this.base) return;
    const key = PET_ACTIONS[name] ? name : 'idle';
    // 强制重切（切换宠物外观 / 睡醒）：清空队列立即播
    if (opts.restart) {
      this.queue.length = 0;
      this.startAction(key);
      return;
    }
    // 同一逻辑动作正在播（含循环与 chain 中段）：默认不重复触发。
    // 例外：一次性动作播到一半，队列里又排着别的动作，说明这是新的一次请求（如上一只 happy 还没播完
    // 又完成了一个任务），要排到队尾接着播，不能丢
    if (key === this.action) {
      // greet 只由单击序列触发一次：即使队列里已有别的动作，也不重复排第二次打招呼
      if (key === 'greet') return;
      const clips = PET_ACTIONS[key].clips;
      const oneShot = !clips[clips.length - 1][1];
      if (!oneShot || !this.queue.length) return;
    }
    // 同一个动作已经在排队：去重，不重复入队（例如多次单击只排一次 greet；
    // happy/sad 被任务完成和表情事件各报一次也只会播一次）
    if (this.queue.indexOf(key) >= 0) return;
    // 待执行队列最多 2 个：继续点/继续来请求时丢掉最早排的那个，只保留最近的意图
    if (this.queue.length >= 2) this.queue.shift();
    this.queue.push(key);
    // 还没开始播、或当前是待机底噪循环：不必等它绕完一圈，立即进入新动作
    if (!this.action || this.action === 'idle') {
      this.startAction(this.queue.shift());
    }
  },
  // 开始一个新的逻辑动作（排队出队 / 强制重切都走这里）
  startAction(key) {
    this.action = key;
    this.startClip(key, 0);
  },
  // 一次性动作播完：队列里有下一个就接着播；否则按当前状态回落（干活中回 work，其余回 idle）
  finishAction() {
    const next = this.queue.shift();
    if (next) {
      this.startAction(next);
      return;
    }
    this.startAction(petWorking ? 'work' : 'idle');
  },
  startClip(action, idx) {
    const clips = PET_ACTIONS[action].clips;
    const clip = clips[idx];
    if (!clip) {
      // 链走完：按队列/当前状态接着播
      this.finishAction();
      return;
    }
    const seq = ++this.seq;
    const file = clip[0];
    const loop = !!clip[1];
    const prev = petVideos[this.active];
    const nextIdx = this.active === 0 ? 1 : 0;
    const next = petVideos[nextIdx];
    this.pending = next;
    next.oncanplay = next.onplaying = next.onended = next.onerror = null;
    // 不用原生 loop：播完触发 ended 后才好判断「这一圈结束」，由 onended 决定切走还是原地重播
    next.loop = false;
    next.onerror = () => {
      if (seq !== this.seq) return;
      if (this.pending === next) this.pending = null;
      // 该段不可用：链里还有下一段就接着试，否则退回静帧兜底
      if (idx + 1 < clips.length) {
        this.startClip(action, idx + 1);
        return;
      }
      // 整条链都失效：清掉逻辑动作与画布、露出静帧；队列里还有动作就继续试下一个
      this.action = '';
      this.unbindFrames();
      this.clearCanvas();
      petStage.classList.remove('video-ready');
      if (this.queue.length) this.startAction(this.queue.shift());
    };
    next.oncanplay = () => {
      if (seq !== this.seq) return;
      const p = next.play();
      if (p && p.catch) p.catch(() => {});
    };
    next.onplaying = () => {
      if (seq !== this.seq) return;
      if (this.pending === next) this.pending = null;
      // 切换动作：从这一帧起 canvas 改画新视频并逐帧跟随；旧视频立即暂停。
      // canvas 是唯一可见层，不涉及两个 video 的显隐/透明度切换，所以既不闪动也不残影。
      this.active = nextIdx;
      this.present();
      this.bindFrames(next);
      if (prev !== next) prev.pause();
      // 旧视频已不参与渲染，稍后释放它的解码器（避免两个解码器同时常驻）
      setTimeout(() => {
        if (prev === next) return;
        // 极快速往返：旧片段又变回当前活动片段 / 正被下一次切换当目标加载，不能清
        if (prev === petVideos[this.active] || prev === this.pending) return;
        prev.pause();
        prev.removeAttribute('src');
        prev.load();
      }, 120);
    };
    next.onended = () => {
      if (seq !== this.seq) return;
      if (loop) {
        // 循环片段播完这一圈：有排队动作就切下一个；状态不再对得上（如任务已结束 work 还没退场）就纠正；
        // 否则原地从 0 重播——素材首尾帧一致（正放+倒放重编码），视觉上无缝
        if (this.queue.length) {
          this.startAction(this.queue.shift());
          return;
        }
        if (this.action === 'work' && !petWorking) {
          this.startAction('idle');
          return;
        }
        if (this.action === 'idle' && petWorking) {
          this.startAction('work');
          return;
        }
        next.currentTime = 0;
        const p = next.play();
        if (p && p.catch) p.catch(() => {});
        return;
      }
      // 一次性片段：链里还有下一段就接着播，否则整条动作结束
      if (idx + 1 < clips.length) this.startClip(action, idx + 1);
      else this.finishAction();
    };
    next.src = this.base + file;
    if (next.readyState >= 2) {
      const p = next.play();
      if (p && p.catch) p.catch(() => {});
    }
  }
};

// 当前应用状态对应的宠物动作（休眠 > 表情 > 干活 > 待机）
function petActionForState() {
  if (sleeping) return 'sleep';
  if (moodActive) return EMOTION_TO_PET[currentMood] || 'idle';
  if (petWorking) return 'work';
  return 'idle';
}
// 表情清空 / 状态刷新时回到当前状态对应的动作（走队列，不打断正在播的动作）
function syncPetIdle() {
  if (petStyle !== 'pet' || !petEnabled) return;
  PetPlayer.play(petActionForState());
}

// ===== 任务与宠物的联动 =====
// 所有工具任务开始时调 petTaskStart()，结束时调 petTaskEnd(result)：
// true=成功播 happy，false=失败播 sad，null=取消/中止只回待机。
// 动作请求统一进 PetPlayer 队列：当前动作播完整一遍再切下一个，
// 所以任务再快，也会先把 work 完整播完再播 happy/sad，不会互相打断。
let petTaskCount = 0;
function petTaskStart() {
  petTaskCount++;
  petWorking = true;
  if (petStyle === 'pet' && petEnabled) PetPlayer.play('work');
}
function petTaskEnd(result) {
  if (petTaskCount > 0) petTaskCount--;
  if (petTaskCount > 0) return; // 还有任务在跑：保持 work 状态
  petWorking = false;
  if (petStyle !== 'pet' || !petEnabled) return;
  if (result === true) PetPlayer.play('happy');
  else if (result === false) PetPlayer.play('sad');
  else syncPetIdle();
}

let expanded = false;
let downloading = false;

// ===== 气泡固定：点标题栏的图钉后，气泡一直展示，只有点「×」才收起 =====
// 面板 key ↔ 气泡根元素：固定拦截、隐藏兜底共用同一套映射
const PANEL_ELS = {
  input: document.getElementById('bubble'),
  docs: document.getElementById('docsBubble'),
  dd: document.getElementById('ddBubble'),
  ip: document.getElementById('ipBubble'),
  fs: document.getElementById('fsBubble'),
  tr: document.getElementById('trBubble'),
  face: document.getElementById('faceBubble'),
  wm: document.getElementById('wmBubble'),
  album: document.getElementById('albumBubble'),
  idcard: document.getElementById('idcardBubble'),
  rail: document.getElementById('railBubble'),
  room: document.getElementById('roomBubble'),
  ex: document.getElementById('exBubble'),
  shred: document.getElementById('shredBubble'),
  disp: document.getElementById('dispBubble'),
  todo: document.getElementById('todoBubble'),
  chat: document.getElementById('chatBubble'),
  doubao: document.getElementById('doubaoBubble'),
};
const PANEL_OF_EL = new Map();
Object.keys(PANEL_ELS).forEach((key) => {
  if (PANEL_ELS[key]) PANEL_OF_EL.set(PANEL_ELS[key], key);
});
// 当前被固定的面板 key；null = 没有固定。同一时间只会固定一块气泡（它们占同一个位置）
let pinnedPanel = null;

function isPinned(panel) {
  return pinnedPanel === panel;
}

// 面板能否收起：固定中的面板只有用户的明确动作（点 × / 完成 等 force=true）才放行
function canHidePanel(panel, force) {
  if (pinnedPanel !== panel) return true;
  if (!force) return false;
  pinnedPanel = null;
  syncPinButtons();
  return true;
}

// 解除固定（不传 panel 表示解除任意当前固定）
function unpinPanel(panel) {
  if (pinnedPanel === null) return;
  if (panel !== undefined && pinnedPanel !== panel) return;
  pinnedPanel = null;
  syncPinButtons();
}

// 把固定状态同步到所有图钉按钮（class / aria / 中英文 title）
function syncPinButtons() {
  const t = (k) => (window.I18N ? window.I18N.t(k) : k);
  document.querySelectorAll('.bubble-pin').forEach((pinBtn) => {
    const on = pinBtn.dataset.pin === pinnedPanel;
    pinBtn.classList.toggle('active', on);
    pinBtn.setAttribute('aria-pressed', on ? 'true' : 'false');
    const label = t(on ? 'common.unpin' : 'common.pin');
    pinBtn.title = label;
    pinBtn.setAttribute('aria-label', label);
  });
}

function togglePin(panel) {
  if (!PANEL_ELS[panel]) return;
  pinnedPanel = pinnedPanel === panel ? null : panel;
  syncPinButtons();
}

// 悬浮球 hover 状态：由全局鼠标位置驱动，不依赖 WebView 的 :hover。
// Windows 原生右键菜单会打断 WebView 的 hover 状态，菜单关闭后 :hover 可能残留。
function setBallHovered(on) {
  on = !!on;
  if (ballHovered === on) return;
  ballHovered = on;
  btn.classList.toggle('hovered', on);
  // 关闭按钮只在 hover 时出现，可点区域跟着变
  syncHitShapes();
  // × 是 opacity 0.15s 淡出的，这期间它还在画、但 hover 已经结束。
  // 等淡出播完再收一次区域，否则边缘会被裁掉一条硬边（看着像锯齿）。
  if (!on) setTimeout(syncHitShapes, 200);
}

function updateBallHover(mx, my, wx, wy) {
  // 右键菜单展开期间不做悬浮判定：菜单可能盖住球，此时不该再冒关闭按钮
  if (ctxOpen) { setBallHovered(false); return; }
  const dpr = window.devicePixelRatio || 1;
  const x = (mx - wx) / dpr;
  const y = (my - wy) / dpr;
  const rect = btn.getBoundingClientRect();
  const closeRect = miniClose.getBoundingClientRect();
  const inBall = x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
  // 关闭按钮在主体外侧，鼠标移到 × 上时仍要算作悬浮，否则按钮会在点击前消失。
  const inClose = x >= closeRect.left && x < closeRect.right
    && y >= closeRect.top && y < closeRect.bottom;
  setBallHovered(inBall || inClose);
}

// 今日待办的状态：刻意声明在文件靠前的位置。下面的悬浮判定、点击收起、全局鼠标轮询
// 都会读 todo.open，声明晚了会踩到暂时性死区（TDZ）把整个脚本打断。
// 具体逻辑在文件末尾，数据全在服务端。
function todoYmd(d) {
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

const todo = {
  open: false,
  loading: false,
  reqSeq: 0,
  day: todoYmd(new Date()),                 // 当前选中的日子
  month: todoYmd(new Date()).slice(0, 7),   // 当前显示的月份 YYYY-MM
  today: todoYmd(new Date()),
  items: [],                                // 本月全部待办（日历圆点与当日清单都从这份数据取）
  float: false,
  err: '',
  lastH: 0,
  picked: false,                            // 用户手动选过日子/翻过月：关掉再开要保持住
};

// 豆包登录气泡状态：和 todo 一样声明在靠前位置，供悬浮判定 / 点击收起 / 失焦收起读取
// stage: checking | install | qr-wait | qr | success | account | error
const db = {
  open: false,
  stage: 'checking',
  phase: '',          // 安装阶段：download | verify | extract | done | error
  percent: 0,
  received: 0,
  total: 0,
  qr: '',             // 二维码图片 data URL
  error: '',
  gen: 0,             // 当前登录会话代号（丢弃过期事件）
  logging: false,     // 登录进程运行中（获取 / 等待扫码）
  installing: false,  // 组件下载解压中
  retry: 'status',    // 出错后「重试」的动作：status | install | login
  logoutBusy: false,
};

// 聊天气泡状态：和 todo / db 一样声明在靠前位置，供悬浮判定 / 点击收起 / 失焦收起读取
const chat = {
  open: false,
  loading: false,
  sending: false,
  reqSeq: 0,
  messages: [],       // 来自后端数据库的聊天记录
  attachments: [],    // 待发送附件：{ path, name, size }
  err: '',            // 底部提示（错误 / 状态）
  errKind: '',        // '' | 'err'
  draft: '',          // 生成失败时保留的输入
  lastH: 0,
};

// 任一工具气泡 / 输入气泡处于展开状态时，悬浮球不再显示拖拽抓手光标，
// 恢复系统默认箭头（抓手只在没有打开菜单、可直接拖动小球时出现）。
function anyPanelOpen() {
  return expanded || docs.open || face.open || album.open || idcard.open || rail.open || room.open
    || wm.open || fs.open || shred.open || disp.open || trState.open || todo.open || chat.open || db.open;
}

// 提示气泡（「临时文件夹已清理」「已复制」这类一行提示）和面板共用同一块可见区域。
// 判断「区域能不能收回球大小」时必须把它也算上：气泡还挂在屏上，区域先缩回去，
// 气泡顶部就会被裁剪矩形切掉一半（菜单里点「清理临时文件夹」最容易撞上这个时机）。
function msgBubbleOpen() {
  return !msgBubble.classList.contains('hidden');
}

function syncPanelCursor() {
  document.body.classList.toggle('panel-open', anyPanelOpen());
}

// 系统文件选择框 / 资源管理器是独立窗口，里面任何一次点击都会被全局轮询判定为
// 「点到球外面」，从而收起文档气泡。这两个标记用来在这类操作期间屏蔽该判定。
let docsPickerOpen = false;
let docsSuppressUntil = 0;
// 翻译的「选择文档」同样会打开系统选择框，期间不能把翻译气泡当成「点空白」收掉
let trPickerOpen = false;
let trSuppressUntil = 0;
let chatPickerOpen = false;
let chatSuppressUntil = 0;

// ===== 消息提示气泡（清理完成、复制成功等，对话冒泡样式） =====
let msgTimer = null;
// 未激活提示是「常驻气泡」：点一下就打开激活窗口，不自动消失（否则用户永远点不到）
let licensePromptOpen = false;
// 到点提醒气泡同样是常驻的：不自动消失，点它打开今日待办面板
let remindPromptOpen = false;

async function showMsg(msg, duration = 2200) {
  const text = typeof msg === 'string' ? msg : (msg && msg.text) || '';
  const kind = (msg && typeof msg === 'object' && msg.kind) || '';
  const sticky = kind === 'license' || kind === 'remind';
  // 有气泡固定时：提示浮在固定气泡上方展示，但不隐藏固定面板、也不缩窗口（固定气泡要一直展示）
  if (pinnedPanel) {
    clearTimeout(msgTimer);
    licensePromptOpen = kind === 'license' && sticky;
    remindPromptOpen = kind === 'remind' && sticky;
    msgBubble.textContent = text;
    msgBubble.classList.remove('hidden');
    requestAnimationFrame(() => bubbleShow(msgBubble));
    if (sticky) { msgTimer = null; return; }
    msgTimer = setTimeout(() => {
      bubbleHide(msgBubble);
      if (!pinnedPanel) resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
    }, duration);
    return;
  }
  // 若输入气泡仍展开，先隐藏（兜底；正常调用前已收起）
  if (expanded) {
    bubbleHide(bubble);
    expanded = false;
    urlInput.value = '';
    progressWrap.classList.add('hidden');
    statusText.textContent = '';
    statusText.className = 'status-text';
  }
  clearTimeout(msgTimer);
  licensePromptOpen = kind === 'license' && sticky;
  remindPromptOpen = kind === 'remind' && sticky;
  msgBubble.textContent = text;
  // 提前摘掉 display:none：入场动画仍等窗口尺寸落屏后在下一帧才播（此时 opacity 为 0，
  // 看不见），但「气泡已经在屏上」这件事从此可被 msgBubbleOpen() 读到，
  // 避免其它组件（如右键菜单淡出）卡在这一帧里把可见区域缩回球大小、把气泡切掉一半。
  msgBubble.classList.remove('hidden');
  // 同一时刻只留一个气泡：文档面板开着时先让它退场，消息结束后再原样放回。
  // 三者共用 bottom:100px / right:22px，且窗口尺寸各按自己那套给（224 / 320 / 224 宽），
  // 直接叠着显示就会互相压住、外层还被裁窄。
  if (docs.open || face.open || wm.open || fs.open || shred.open) {
    if (docs.open) bubbleHide(docsBubble);
    if (face.open) bubbleHide(faceBubble);
    if (wm.open) bubbleHide(wmBubble);
    if (fs.open) bubbleHide(fsBubble);
    if (shred.open) bubbleHide(shredBubble);
    await new Promise((r) => setTimeout(r, BUBBLE_HIDE_MS));
  }
  const box = measureMsg(text);
  // 区域始终右锚定：气泡右边距 22，宽度跟着文字走，球的位置不受影响。
  await resizeNow(Math.max(COLLAPSED_SIZE[0], box.width + 44), Math.round(box.height + ballArea()));
  // 等窗口尺寸真正落屏后再播放入场，避免气泡在窗口仍处于收缩尺寸时开始淡入而被裁切
  requestAnimationFrame(() => bubbleShow(msgBubble));
  if (sticky) {
    if (kind === 'license') licensePromptOpen = true;
    if (kind === 'remind') remindPromptOpen = true;
    msgTimer = null;
    return;
  }
  msgTimer = setTimeout(() => {
    bubbleHide(msgBubble);
    if (docs.open) {
      // 面板还开着（例如转换完成时弹的提示）：等消息退场后把窗口和面板交还给它
      setTimeout(() => { if (docs.open) docsLayout(); }, BUBBLE_HIDE_MS);
      return;
    }
    if (face.open) {
      setTimeout(() => { if (face.open) faceLayout(); }, BUBBLE_HIDE_MS);
      return;
    }
    if (wm.open) {
      setTimeout(() => { if (wm.open) wmLayout(); }, BUBBLE_HIDE_MS);
      return;
    }
    if (fs.open) {
      setTimeout(() => { if (fs.open) fsLayout(); }, BUBBLE_HIDE_MS);
      return;
    }
    if (shred.open) {
      setTimeout(() => { if (shred.open) shredLayout(); }, BUBBLE_HIDE_MS);
      return;
    }
    resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
  }, duration);
}

// ===== 展开 / 收起（主体始终显示，气泡在主体上方弹出） =====
// 收起时只需盖住「球 + 四周留白」：球径变了这两个数就跟着变（见 applyBallAppearance）。
let COLLAPSED_SIZE = [112, 112];
// 展开态是「输入气泡 + 球」：气泡固定 264×132，下面留给球的部分随球径变化。
let EXPANDED_SIZE = [264, 232];

// ===== 悬浮球外观（主题色 / 大小）=====
// 球体是 SVG 画的，颜色由引擎的主题色给；大小走 CSS 变量 --ball-size，
// 气泡、进度环、可点击区域全部由它推导，改一个地方就够。
const BALL_DEFAULT_COLOR = '#F3F0EA';
const BALL_MIN_SIZE = 56;
const BALL_MAX_SIZE = 200;
let ballSize = 64;
let ballColor = BALL_DEFAULT_COLOR;
// 眼睛颜色：空串 = 自动（按体色明暗配深浅），否则是 #RRGGBB
let ballEyeColor = '';

// 体色偏亮用深色眼睛，偏暗用浅色眼睛，避免「黑球看不清眼」
function eyeColorFor(hex) {
  const m = /^#?([0-9a-f]{6})$/i.exec(String(hex || '').trim());
  if (!m) return '#1A1A1A';
  const n = parseInt(m[1], 16);
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  const lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
  return lum < 0.45 ? '#FFFFFF' : '#1A1A1A';
}

function normalizeBallSize(v) {
  const n = Number(v);
  if (!Number.isFinite(n)) return 64;
  return Math.min(BALL_MAX_SIZE, Math.max(BALL_MIN_SIZE, Math.round(n)));
}

// 眼睛颜色只认 #RRGGBB，其它（含空串）一律当「自动」
function normalizeBallEyeColor(v) {
  const m = /^#?([0-9a-f]{6})$/i.exec(String(v || '').trim());
  return m ? '#' + m[1].toUpperCase() : '';
}

// 当前主体（球/宠物）在窗口底部的实际显示边长：宠物模式固定 PET_DISPLAY_SIZE，
// 悬浮球模式跟随设置里的 ballSize
function bodySize() {
  return petStyle === 'pet' ? PET_DISPLAY_SIZE : ballSize;
}

// 窗口底部留给主体的竖向高度（主体 + 上下留白）。所有面板的高度都是「内容 + 这块」算的。
function ballArea() {
  return bodySize() + 48;
}

// 面板实际能用的最大高度：主窗口 620 减去「球 + 留白」后剩下的空间。
// 球径可调到 200，球越大留给上方气泡的高度越少，这里必须跟着缩，
// 否则气泡顶到窗口外面会被裁掉（各面板的 `xxx_MAX_H` 仍作为设计上限）。
function panelMaxH(designMax) {
  return Math.min(designMax, Math.max(160, DESIGN_H - ballArea()));
}

// 把配置文件里的外观项落到界面上：球径走 CSS 变量 + 可点击区域，主题色走引擎主题
function applyBallAppearance(cfg) {
  if (!cfg) return;
  const color = /^#[0-9a-f]{6}$/i.test(String(cfg.ballColor || '')) ? cfg.ballColor : BALL_DEFAULT_COLOR;
  ballColor = color;
  const eye = normalizeBallEyeColor(cfg.ballEyeColor);
  ballEyeColor = eye;
  // 主题色就是默认米白时，回到引擎自带的柔光配色（不加镜面高光），保持原样；
  // 其它颜色才走「高光 + 更深暗部」的自定义分支，换色后球体依然是圆的。
  if (color.toUpperCase() === BALL_DEFAULT_COLOR.toUpperCase()) {
    ball.setTheme(null);
  } else {
    ball.setTheme(color, eye || eyeColorFor(color));
  }
  // 眼睛颜色单独下发：体色是默认米白时也能只换眼睛，不会连带打开镜面高光
  ball.setEyeColor(eye || null);

  // 主体样式：悬浮球 / 宠物（旧配置没有该字段时保持悬浮球）
  if (cfg.petStyle !== undefined) petStyle = cfg.petStyle === 'pet' ? 'pet' : 'ball';
  if (cfg.petId !== undefined) {
    const want = cfg.petId === 'cat' ? 'lihua' : cfg.petId; // 兼容旧配置的狸花猫 id
    petId = PET_IDS.indexOf(want) >= 0 ? want : 'lihua';
  }

  ballSize = normalizeBallSize(cfg.ballSize != null ? cfg.ballSize : ballSize);

  // 生效尺寸：宠物模式用固定展示边长（与球径设置无关），悬浮球模式跟随设置里的 ballSize
  const petOn = petStyle === 'pet';
  const eff = petOn ? PET_DISPLAY_SIZE : ballSize;

  // 宠物播放器：首次进入 / 换宠物时初始化并播当前状态对应动作；退出宠物模式时停掉解码
  const petChanged = petId !== activePetId;
  activePetId = petId;
  document.body.classList.toggle('pet-mode', petOn);
  petStage.classList.toggle('hidden', !petOn);
  if (petOn) {
    PetPlayer.init(petId);
    if (!petEnabled || petChanged) {
      petEnabled = true;
      PetPlayer.play(petActionForState(), { restart: true });
    }
  } else if (petEnabled) {
    petEnabled = false;
    PetPlayer.stop();
  }

  document.documentElement.style.setProperty('--ball-size', eff + 'px');
  // 「主体 + 四周留白」：右边 22 + 左侧阴影 26 / 下边 24 + 上边 24，都是固定量
  COLLAPSED_SIZE = [eff + 48, eff + 48];
  // 展开态 = 气泡（132 高）+ 底距 24 + 主体 + 间隔 12
  EXPANDED_SIZE = [264, 168 + eff];
  // 区域只能变大不能变小的判断交给 resizeNow：它按传入尺寸直接下发
  if (!expanded && !anyPanelOpen() && !ctxOpen) {
    resizeNow(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
  } else {
    resizeNow(
      Math.max(lastRegion.w, COLLAPSED_SIZE[0]),
      Math.max(lastRegion.h, COLLAPSED_SIZE[1])
    );
  }
}

// 当前窗口「可见且可点击」的区域（CSS 像素）。后端是用 SetWindowRgn 在窗口右下角
// 挖一个 w×h 的矩形，所以气泡一旦比这个矩形宽，左侧就会被硬裁掉一截。
// 记下来给 bubbleShow 兜底比对：新气泡忘了把「右侧贴边 + 阴影」算进宽度时自动补。
let lastRegion = { w: COLLAPSED_SIZE[0], h: COLLAPSED_SIZE[1] };

// 主窗口的设计尺寸（CSS 像素，与 tauri.conf.json、lib.rs 的 MAIN_W / MAIN_H 一致）。
// 所有气泡都是按这个视口宽度排的固定 px 宽度，视口被压小就会溢出被裁，
// 所以启动时要用它把窗口物理尺寸校准回来（见文件末尾 fitWindowToDesign）。
const DESIGN_W = 500;
const DESIGN_H = 620;

// 提示气泡按文字长度自适应宽度：短消息（如“临时文件夹已清理”）不再撑成一条长条。
const MSG_PAD_X = 28;        // bubble 左右内边距 14 + 14
const MSG_MIN_W = 96;        // 再短也不窄于这个宽度
const MSG_MAX_W = 224;       // 与 .bubble 一致，超过就换行
const MSG_LINE_H = 34;       // 单行气泡高度（.msg-bubble min-height）
let msgMeasureCtx = null;

function measureMsg(msg) {
  if (!msgMeasureCtx) msgMeasureCtx = document.createElement('canvas').getContext('2d');
  // 用字号 + 字体族拼 canvas font（整条 font 简写里带行高时 canvas 可能解析失败）
  const style = getComputedStyle(msgBubble);
  msgMeasureCtx.font = `${style.fontSize} ${style.fontFamily}`;
  const textWidth = msgMeasureCtx.measureText(msg).width;
  // 换行按内容宽度算（border-box 的 224 里还含左右各 14 的内边距）
  const lines = Math.max(1, Math.ceil(textWidth / (MSG_MAX_W - MSG_PAD_X)));
  const width = Math.min(MSG_MAX_W, Math.max(MSG_MIN_W, Math.ceil(textWidth) + MSG_PAD_X + 2));
  return { width, lines, height: MSG_LINE_H + (lines - 1) * 16 };
}

// ===== 窗口可见区域（形状裁剪） =====
// 主窗口是一个 500×620 的透明矩形。这里把「屏幕上真的有东西」的元素按布局盒子
// 算成形状报给主进程，主进程用 SetWindowRgn 把这些形状并起来当窗口区域：
// 形状以外既不绘制、也不接收鼠标，所以球的留白、气泡之间的缝隙都不会再挡点击。
function layoutBox(el) {
  let x = 0;
  let y = 0;
  let node = el;
  while (node && node !== document.body && node !== document.documentElement) {
    x += node.offsetLeft;
    y += node.offsetTop;
    node = node.offsetParent;
  }
  return { x, y, w: el.offsetWidth, h: el.offsetHeight };
}

// 用 offset* 而不用 getBoundingClientRect：入场动画带 scale，
// 视觉矩形比真实布局小一圈，按它算会把气泡边缘误判成透明。
function rectShapeOf(el, radius, pad = 0) {
  if (!el || !el.isConnected) return null;
  const cs = getComputedStyle(el);
  if (cs.display === 'none' || cs.visibility === 'hidden') return null;
  const box = layoutBox(el);
  if (box.w < 2 || box.h < 2) return null;
  return {
    kind: 'rect',
    x: box.x - pad,
    y: box.y - pad,
    w: box.w + pad * 2,
    h: box.h + pad * 2,
    r: radius || 0,
  };
}

// 面板外扩：底部小箭头（.bubble::after 在框下 6px）必须留着，
// 顺带留一点点给投影，出入场动画也就不会被硬切。
const PANEL_PAD = 6;
// 气泡比菜单多留几像素：.bubble::after 那个 12×12 旋转 45° 的箭头，
// 最下沿在面板下方约 8.5px（-6px 定位 + 半对角线 8.5），只留 6px 会把箭尖削平。
const BUBBLE_PAD = 10;

function collectHitShapes() {
  const shapes = [];
  // 球本体：按球的方框 + 小圆角算，不额外放大。
  // 不用纯椭圆是因为睡眠的 zzz 粒子画在球的右上角，会被椭圆切掉；
  // hover 时球有 scale(1.06)，补 2px 免得放大后的边缘被裁。
  const ballBox = layoutBox(btn);
  if (ballBox.w >= 2 && ballBox.h >= 2) {
    const grow = ballHovered && petStyle !== 'pet' ? 2 : 0; // 宠物样式没有 hover 放大，不需要补边
    shapes.push({
      kind: 'rect',
      x: ballBox.x - grow,
      y: ballBox.y - grow,
      w: ballBox.w + grow * 2,
      h: ballBox.h + grow * 2,
      r: 10,
    });
  }
  // 右上角关闭按钮：不 hover 时是透明的（opacity:0），这时不该占位。
  // 位置用 getBoundingClientRect：hover 时球 scale(1.06)，这个 × 是球的子元素也跟着
  // 放大外移，按布局盒子算会切掉它外沿一条。
  // 外扩 3px：SetWindowRgn 的圆角区域是硬邦邦的多边形（不带抗锯齿），
  // 裁剪边正好压在 × 自己的平滑边缘上时，看起来就是被“削平”；多留一点余量避免削边。
  // 淡出期间（opacity 还在过渡）也要继续占位，否则 × 会一边变淡一边被裁。
  const closeOpacity = parseFloat(getComputedStyle(miniClose).opacity || '0');
  if (ballHovered || closeOpacity > 0.01) {
    const cr = miniClose.getBoundingClientRect();
    if (cr.width >= 2 && cr.height >= 2) {
      const pad = 3;
      const w = cr.width + pad * 2;
      shapes.push({
        kind: 'rect',
        x: cr.left - pad,
        y: cr.top - pad,
        w,
        h: cr.height + pad * 2,
        r: w / 2,
      });
    }
  }
  // 所有可见气泡：面板本体 + 箭头/投影那一点点
  document.querySelectorAll('.bubble').forEach((el) => {
    if (el.classList.contains('hidden')) return;
    const s = rectShapeOf(el, 12, BUBBLE_PAD);
    if (s) shapes.push(s);
  });
  // 右键菜单（含子菜单面板）
  document.querySelectorAll('#ctxMenu .ctx-panel').forEach((el) => {
    const s = rectShapeOf(el, 10, PANEL_PAD);
    if (s) shapes.push(s);
  });
  // 球体进度环 / 百分比胶囊：看得见就别让点击漏到后面。
  // 环是画到元素边缘上的（r=46 + 3.5 描边 ≈ 满框），区域取正框会把环的外沿
  // 平切出四道直角；胶囊的圆角同理。这里各留一点余量 + 圆角。
  ['ballProgress', 'ballPctPill'].forEach((id) => {
    const el = document.getElementById(id);
    if (!el || el.classList.contains('hidden')) return;
    const inner = el.querySelector('span');
    const s = inner && inner.offsetWidth > 0
      ? rectShapeOf(inner, inner.offsetHeight / 2, 2)
      : rectShapeOf(el, 10, 3);
    if (s) shapes.push(s);
  });
  return shapes;
}

// 立刻上报一次形状（调用处要 await 它再播入场动画，否则第一帧会被旧区域切掉）
function pushHitShapes() {
  try {
    return Promise.resolve(window.api.setHitShapes(collectHitShapes(), window.innerWidth))
      .catch((err) => console.error('上报窗口形状失败', err));
  } catch (err) {
    console.error('上报窗口形状失败', err);
    return Promise.resolve();
  }
}

let hitSyncTimer = 0;
// 合帧上报：同一轮里的多次布局变化只发一次
function syncHitShapes() {
  if (hitSyncTimer) return;
  hitSyncTimer = setTimeout(() => {
    hitSyncTimer = 0;
    pushHitShapes();
  }, 0);
}

// 面板内容异步变高（列表渲染、图片加载、状态行换行）时也要把新形状补上去，
// 否则多出来的部分会被窗口区域裁掉。
let shapeObserver = null;
function watchShapeSize(el) {
  if (!el) return;
  if (!shapeObserver && typeof ResizeObserver === 'function') {
    shapeObserver = new ResizeObserver(() => syncHitShapes());
  }
  if (shapeObserver) shapeObserver.observe(el);
}
document.querySelectorAll('.bubble').forEach(watchShapeSize);
// 悬浮球本体与关闭按钮同样纳入形状监听：尺寸/位置（球径、主题色切换、引擎重排）
// 变化后自动补报一次可见区域，避免边缘被旧的裁剪矩形/圆角裁掉。
watchShapeSize(btn);
watchShapeSize(miniClose);

// 窗口自身尺寸固定（DESIGN_W×DESIGN_H），可见范围完全由形状决定；
// 这个函数保留成「布局变了，重报一次形状」的语义，避免改动各处调用点。
async function resizeWindowSmooth(w, h) {
  lastRegion = { w: Math.min(w, DESIGN_W), h: Math.min(h, DESIGN_H) };
  await pushHitShapes();
}

// ===== 气泡显隐过渡动画（.entering 入场 / .closing 退场，时长与 styles.css 保持一致） =====
const BUBBLE_HIDE_MS = 200;   // 退场动画时长 ms（styles.css 中 .bubble.closing 的 transition-duration）
let pendingResize = null;     // 待执行的窗口尺寸调整（等气泡退场结束后再收缩）

// 先让浏览器确认透明的起始样式，再切到可见态，否则同一帧中
// 去掉 display:none 并设为 opacity:1 会跳过过渡，气泡瞬间出现。
function bubbleShow(el) {
  clearTimeout(el._hideTimer);
  el.classList.remove('closing');
  el.classList.remove('entering');
  el.classList.remove('hidden');
  void el.offsetWidth;
  el.classList.add('entering');
  // 气泡从透明进入可见：把它算进窗口可见区域（否则刚弹出的气泡不显示也点不动）
  syncHitShapes();
}

// 退场：先播插值到隐藏态，动画结束后（BUBBLE_HIDE_MS）再真正置为 display:none
function bubbleHide(el, force) {
  if (el.classList.contains('hidden')) return;
  // 兜底：固定中的气泡不接受任何隐式收起（直接调 bubbleHide 的地方也一样）；
  // 只有 force=true（点 × / 完成 等明确动作）才放行
  const panel = PANEL_OF_EL.get(el);
  if (panel && pinnedPanel === panel && !force) return;
  clearTimeout(el._hideTimer);
  el.classList.remove('entering');
  el.classList.add('closing');
  el._hideTimer = setTimeout(() => {
    el.classList.add('hidden');
    el.classList.remove('closing');
    // 已经看不见了，可点区域收回球
    syncHitShapes();
  }, BUBBLE_HIDE_MS);
}

// 立即调整窗口尺寸（取消可能待执行的延迟调整，避免旧的收起延迟误触发）
async function resizeNow(w, h) {
  clearTimeout(pendingResize);
  pendingResize = null;
  await resizeWindowSmooth(w, h);
}

// 延迟调整窗口尺寸：等气泡退场动画结束后再收缩，避免淡出过程中被窗口边缘裁切
function resizeLater(w, h, delay = BUBBLE_HIDE_MS) {
  clearTimeout(pendingResize);
  pendingResize = setTimeout(() => {
    pendingResize = null;
    resizeWindowSmooth(w, h);
  }, delay);
}

function setInputMode(mode) {
  inputMode = mode === 'license' ? 'license' : (mode === 'admin' ? 'admin' : 'url');
  const adminOn = inputMode === 'admin';
  if (bubbleTitle) {
    bubbleTitle.textContent = inputMode === 'admin'
      ? T('license.adminTitle')
      : (inputMode === 'license' ? T('license.inputTitle') : T('input.title'));
  }
  urlInput.placeholder = inputMode === 'license'
    ? 'DPT-XXXX-XXXX-XXXX-XXXX'
    : 'https://example.com/file.pdf';
  urlInput.value = '';
  // 管理员登录：链接输入框让位给账号/密码两个框
  urlInput.classList.toggle('hidden', adminOn);
  adminUser.classList.toggle('hidden', !adminOn);
  adminPass.classList.toggle('hidden', !adminOn);
  adminRow.classList.toggle('hidden', !adminOn);
  if (adminOn) {
    adminUser.value = '';
    adminPass.value = '';
  }
  setStatus('');
  progressWrap.classList.add('hidden');
}

async function expand(mode = 'url') {
  const want = mode === 'license' ? 'license' : (mode === 'admin' ? 'admin' : 'url');
  const focusTarget = () => (want === 'admin' ? adminUser : urlInput).focus();
  // 输入气泡（激活 / 管理员登录 / 链接下载）优先级最高：其它工具气泡固定着也让位
  if (pinnedPanel && pinnedPanel !== 'input') unpinPanel();
  // 同一个气泡已经开着就别再重置内容：否则重复的提示会把用户刚输入的激活码清掉
  if (expanded && inputMode === want) {
    setTimeout(focusTarget, 50);
    return;
  }
  setInputMode(want);
  if (expanded) {
    setTimeout(focusTarget, 50);
    fitInputBubbleSoon();
    return;
  }
  // 文档面板 / 人脸比对气泡与输入气泡互斥：先把面板收起再展开，否则两块气泡会叠在同一位置
  if (docs.open || dd.open || ip.open || face.open || wm.open || fs.open || shred.open || album.open || idcard.open || exState.open || rail.open || room.open || disp.open || trState.open || todo.open || db.open) {
    if (docs.open) hideDocsPanel();
    if (dd.open) hideDdPanel();
    if (ip.open) hideIpPanel();
    if (face.open) hideFacePanel();
    if (wm.open) hideWmPanel();
    if (fs.open) hideFsPanel();
    if (shred.open) hideShredPanel();
    if (album.open) hideAlbumPanel();
    if (idcard.open) hideIdcardPanel();
    if (exState.open) hideExPanel();
    if (rail.open) hideRailPanel();
    if (room.open) hideRoomPanel();
    if (disp.open) hideDispPanel();
    if (trState.open) hideTrPanel();
    if (todo.open) hideTodoPanel();   // 输入气泡要占这个位置，提醒气泡也得先让开
    if (chat.open) hideChatPanel();
    if (db.open) hideDoubaoPanel();
    // 等面板退场（200ms）再缩窗口，否则 320 宽的面板会在淡出途中被 264 的窗口裁掉左边一截
    await new Promise((r) => setTimeout(r, BUBBLE_HIDE_MS));
  }
  expanded = true;
  // 窗口先展开，等尺寸落屏后再播放入场，避免气泡被窗口边缘裁切/闪动
  await resizeNow(EXPANDED_SIZE[0], EXPANDED_SIZE[1]);
  requestAnimationFrame(() => {
    // 收起已先于入场发生（快速切换）时跳过，避免误弹气泡
    if (!expanded) return;
    bubbleShow(bubble);
    setTimeout(focusTarget, 50);
    // 管理员登录比链接输入多两个框，气泡更高：入场后按实际高度把窗口补齐
    fitInputBubbleSoon();
  });
}

async function collapse(force) {
  if (!expanded) return;
  // 输入气泡被固定时：点空白 / 点球 / Esc 都不收，只有点 × 或明确操作（force）才收
  if (!canHidePanel('input', force)) return;
  expanded = false;
  bubbleHide(bubble, true);
  urlInput.value = '';
  adminUser.value = '';
  adminPass.value = '';
  progressWrap.classList.add('hidden');
  statusText.textContent = '';
  statusText.className = 'status-text';
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]); // 退场动画结束后再收缩窗口
}

// ===== 窗口拖动（手动实现）与点击区分 =====
// 不使用 -webkit-app-region: drag（它会拦截鼠标事件），
// 由主进程轮询鼠标位置移动窗口；按下后移动距离小于阈值视为点击。
const DRAG_CLICK_THRESHOLD = 6; // 像素
let dragArmed = false;
let downPos = null;

// 可交互元素（输入框/按钮/气泡/右键菜单）不参与拖动
function isInteractive(el) {
  return !!el.closest('input, textarea, button, .mini-close, #bubble, #docsBubble, #ddBubble, #faceBubble, #wmBubble, #fsBubble, #shredBubble, #albumBubble, #idcardBubble, #exBubble, #railBubble, #dispBubble, #trBubble, #todoBubble, #chatBubble, #doubaoBubble, #msgBubble, #ctxMenu');
}

document.addEventListener('mousedown', (e) => {
  if (e.button !== 0) return;
  if (isInteractive(e.target)) return;
  // 仅记录按下位置并进入拖动预备，不唤醒睡眠（睡眠只能被"点击"取消，见 mouseup）
  downPos = { x: e.screenX, y: e.screenY };
  dragArmed = true;
  window.api.startDrag();
});

document.addEventListener('mouseup', (e) => {
  if (e.button !== 0 || !dragArmed) return;
  const moved = Math.hypot(e.screenX - downPos.x, e.screenY - downPos.y);
  dragArmed = false;
  window.api.stopDrag();
  // 未移动视为点击：点击主体切换展开/收起；点击窗口内其他非对话框区域则收起气泡
  if (moved < DRAG_CLICK_THRESHOLD) {
    // 右键菜单开着时，任何一次点击都先只当作「收起菜单」，不触发球的左键行为
    if (ctxOpen) { closeCtxMenu(); return; }
    if (e.target.closest('#ctxMenu')) return;
    if (e.target.closest('#floatButton')) {
      // 只有点击才唤醒睡眠（拖动不再唤醒），先进入“困”过渡
      wakeUp();
      // 点击自旋一圈：引擎达速后甩出一圈彩带（进行中的自旋不可打断，重复点击自动忽略）
      ball.spin(1);
      // 连续点击计数：先判断连击，再决定是否触发单击动作
      clickCount++;
      clearTimeout(clickTimer);
      clickTimer = setTimeout(() => { clickCount = 0; }, CLICK_WINDOW);
      resetIdleTimer();
      if (clickCount >= 3) {
        // 连点三下：取消还没播的打招呼，立即强制切到生气（清空队列，避免先打招呼再生气）
        clickCount = 0;
        clearTimeout(clickTimer);
        clearTimeout(greetTimer);
        showMood('21', false, undefined, { restart: true });
        return;
      }
      // 宠物样式：单击延迟一小段时间再打招呼，给三连击留出取消的窗口（睡眠刚被唤醒时不打断 wake 链）
      if (clickCount === 1 && petStyle === 'pet' && petEnabled && !waking) {
        clearTimeout(greetTimer);
        greetTimer = setTimeout(() => {
          greetTimer = null;
          if (petStyle === 'pet' && petEnabled && !waking) PetPlayer.play('greet');
        }, CLICK_GREET_DELAY);
      }
      // 左键点球：打开上次右键菜单里用过的工具（文档复制 / 文档工具）。
      // 还没用过任何工具时保持原行为——把已展开的气泡收起。
      // 有气泡固定时：点球只做互动，不收起也不切换工具（固定的气泡一直展示）
      if (pinnedPanel) return;
      const closePanels = () => {
        if (docs.open) hideDocsPanel();
        if (dd.open) hideDdPanel();
        if (face.open) hideFacePanel();
        if (wm.open) hideWmPanel();
        if (fs.open) hideFsPanel();
        if (shred.open) hideShredPanel();
        if (album.open) hideAlbumPanel();
        if (idcard.open) hideIdcardPanel();
        if (ip.open) hideIpPanel();
        if (exState.open) hideExPanel();
        if (rail.open) hideRailPanel();
        if (room.open) hideRoomPanel();
        if (disp.open) hideDispPanel();
        if (trState.open) hideTrPanel();
        if (todo.open) hideTodoPanel();
        if (chat.open) hideChatPanel();
        if (db.open) hideDoubaoPanel();
        if (expanded) collapse();
      };
      window.api.openLastTool()
        .then((opened) => { if (!opened) closePanels(); })
        .catch(closePanels);
    } else if (!e.target.closest('#bubble') && !e.target.closest('#docsBubble')
      && !e.target.closest('#ddBubble')
      && !e.target.closest('#faceBubble') && !e.target.closest('#wmBubble')
      && !e.target.closest('#fsBubble') && !e.target.closest('#shredBubble')
      && !e.target.closest('#albumBubble') && !e.target.closest('#idcardBubble')
      && !e.target.closest('#ipBubble')
      && !e.target.closest('#exBubble')
      && !e.target.closest('#railBubble')
      && !e.target.closest('#roomBubble')
      && !e.target.closest('#dispBubble')
      && !e.target.closest('#trBubble')
      && !e.target.closest('#todoBubble')
      && !e.target.closest('#chatBubble')
      && !e.target.closest('#doubaoBubble')
      && !e.target.closest('#msgBubble')) {
      // 点击窗口内空白（气泡以外）→ 收起气泡与文档面板
      if (expanded) collapse();
      if (docs.open) hideDocsPanel();
      if (dd.open) hideDdPanel();
      if (face.open) hideFacePanel();
      if (wm.open) hideWmPanel();
      if (fs.open) hideFsPanel();
      if (shred.open) hideShredPanel();
      if (album.open) hideAlbumPanel();
      if (idcard.open) hideIdcardPanel();
      if (ip.open) hideIpPanel();
      if (exState.open) hideExPanel();
      if (rail.open) hideRailPanel();
      if (room.open) hideRoomPanel();
      if (disp.open) hideDispPanel();
      if (trState.open) hideTrPanel();
      if (todo.open) hideTodoPanel();
      if (chat.open) hideChatPanel();
      if (db.open) hideDoubaoPanel();
    }
  }
});

// 兜底：鼠标快速甩出窗口导致 mouseup 丢失时，停止拖动
document.addEventListener('mouseleave', () => {
  if (dragArmed) {
    dragArmed = false;
    window.api.stopDrag();
  }
});

// 拖动结束（松手）后补报一次可见区域：窗口平移过程中裁剪区域若没跟着刷新，
// 球在新位置的边角/右上角关闭按钮可能被旧区域裁掉，这里强制重算一次兜底。
document.addEventListener('mouseup', () => {
  syncHitShapes();
});

// ===== 右键悬浮球：自定义菜单 =====
// 原生 Win32 菜单的字体、行高、间距、配色全由系统决定，右键球上又老又糙，也跟不上
// 应用里圆角气泡的风格。这里改成自绘菜单：条目数据由主进程给（context_menu_model），
// 点击回主进程执行（context_menu_action），样式照输入框右键菜单那种白面板 + 胶囊高亮。
const ctxLayer = document.getElementById('ctxMenu');
const ctxRoot = ctxLayer.querySelector('.ctx-root');
const ctxSub = ctxLayer.querySelector('.ctx-sub');
const CTX_PAD = 8;           // 菜单离窗口边缘的最小留白
const CTX_GAP = 4;           // 子菜单与主菜单的水平间距
const CTX_OPEN_DELAY = 80;   // 悬停多久展开子菜单
const CTX_CLOSE_DELAY = 240; // 离开后多久收起（留出斜着移进子菜单的时间）
let ctxOpen = false;
let ctxOpening = false;      // 正在等主进程返回菜单数据
let ctxSubRow = null;        // 当前展开子菜单对应的分组行
let ctxOpenTimer = null;
let ctxPendingRow = null;    // 等待展开的那一行（防止每次轮询都重置计时器）
let ctxCloseTimer = null;
let ctxSubSeq = 0;           // 收起动画的序号，防止旧定时器把新子菜单藏掉

// 线性小图标（20×20 viewBox，颜色交给 CSS 的 currentColor）
const CTX_ICONS = {
  system: '<rect x="5.5" y="5.5" width="9" height="9" rx="2"/><path d="M8 3.5v2M12 3.5v2M8 14.5v2M12 14.5v2M3.5 8h2M3.5 12h2M14.5 8h2M14.5 12h2"/>',
  daily: '<rect x="4.5" y="3.5" width="11" height="13" rx="2"/><path d="M7.5 7.5h5M7.5 10.5h5M7.5 13.5h3"/>',
  business: '<rect x="3.5" y="6.5" width="13" height="9" rx="2"/><path d="M7.5 6.5V5a1 1 0 0 1 1-1h3a1 1 0 0 1 1 1v1.5M3.5 10.5h13"/>',
  junk: '<path d="M4.5 6h11"/><path d="M8 6V4.5h4V6"/><path d="M6.3 6l.6 9.2a1.5 1.5 0 0 0 1.5 1.4h3.2a1.5 1.5 0 0 0 1.5-1.4L13.7 6"/>',
  large: '<path d="M3.5 6.5A1.5 1.5 0 0 1 5 5h3l1.5 2h5.5A1.5 1.5 0 0 1 16.5 8.5v5A1.5 1.5 0 0 1 15 15H5a1.5 1.5 0 0 1-1.5-1.5Z"/>',
  cdrive: '<rect x="3.5" y="5" width="13" height="10" rx="2"/><path d="M3.5 10.5h13"/><path d="M6.5 12.9h.01M9.5 12.9h.01"/>',
  display: '<circle cx="10" cy="10" r="3"/><path d="M10 2.8v1.4M10 15.8v1.4M2.8 10h1.4M15.8 10h1.4M5 5l1 1M14 14l1 1M15 5l-1 1M6 14l-1 1"/>',
  translate: '<circle cx="10" cy="10" r="6.4"/><path d="M3.6 10h12.8"/><path d="M10 3.6c2.1 1.9 3.3 4.1 3.3 6.4s-1.2 4.5-3.3 6.4c-2.1-1.9-3.3-4.1-3.3-6.4S7.9 5.5 10 3.6Z"/>',
  paste: '<rect x="7" y="3.5" width="6" height="2.6" rx="1"/><path d="M7 6.8H5.6A1.6 1.6 0 0 0 4 8.4v7.2a1.6 1.6 0 0 0 1.6 1.6h8.8a1.6 1.6 0 0 0 1.6-1.6V8.4a1.6 1.6 0 0 0-1.6-1.6H13"/><path d="M7.5 11.2h5M7.5 13.6h3"/>',
  docs: '<path d="M5.5 3.5h5.2l3.8 3.8v9.2a1 1 0 0 1-1 1H5.5a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1Z"/><path d="M10.5 3.5v4h4"/><path d="M7.5 11h5M7.5 13.5h3"/>',
  filefind: '<circle cx="9" cy="9" r="4.8"/><path d="M12.6 12.6 16.5 16.5"/>',
  watermark: '<path d="M10 3.2s4.6 4.3 4.6 7.6a4.6 4.6 0 0 1-9.2 0C5.4 7.5 10 3.2 10 3.2Z"/>',
  face: '<circle cx="10" cy="10" r="6.6"/><path d="M7.8 8.6h.01M12.2 8.6h.01"/><path d="M7.4 12.2a3 3 0 0 0 5.2 0"/>',
  album: '<rect x="3.8" y="3.8" width="5.4" height="5.4" rx="1.4"/><rect x="10.8" y="3.8" width="5.4" height="5.4" rx="1.4"/><rect x="3.8" y="10.8" width="5.4" height="5.4" rx="1.4"/><rect x="10.8" y="10.8" width="5.4" height="5.4" rx="1.4"/>',
  idcard: '<rect x="3" y="5.2" width="14" height="9.6" rx="2"/><circle cx="7.6" cy="9.4" r="1.5"/><path d="M5.4 12.7c.6-.9 1.3-1.4 2.2-1.4s1.6.5 2.2 1.4"/><path d="M11.6 9.4h3.2M11.6 12.2h3.2"/>',
  idphoto: '<rect x="3.6" y="3.6" width="12.8" height="12.8" rx="2"/><circle cx="10" cy="8.6" r="1.9"/><path d="M6.6 14.1c.7-1.7 1.9-2.6 3.4-2.6s2.7.9 3.4 2.6"/>',
  extract: '<path d="M3.5 6.5A1.5 1.5 0 0 1 5 5h3l1.5 2h5A1.5 1.5 0 0 1 16 8.5v5A1.5 1.5 0 0 1 14.5 15H5a1.5 1.5 0 0 1-1.5-1.5Z"/><path d="M10 9.2v3.6M8.3 11.2 10 12.9l1.7-1.7"/>',
  note: '<path d="M3.5 7.5V5.2a1.7 1.7 0 0 1 1.7-1.7h2.3M12.5 3.5h2.3a1.7 1.7 0 0 1 1.7 1.7v2.3M16.5 12.5v2.3a1.7 1.7 0 0 1-1.7 1.7h-2.3M7.5 16.5H5.2a1.7 1.7 0 0 1-1.7-1.7v-2.3"/><circle cx="10" cy="10" r="2.4"/>',
  todo: '<rect x="3.5" y="4.8" width="13" height="11.4" rx="2"/><path d="M3.5 8.2h13"/><path d="M6.9 3.4v2.6M13.1 3.4v2.6"/><path d="M7.3 11.6l1.4 1.4 3.1-3.1"/>',
  ai: '<path d="M9.4 3.4 10.9 7.6l4.2 1.5-4.2 1.5-1.5 4.2-1.5-4.2-4.2-1.5 4.2-1.5Z"/><path d="M15.2 13l.6 1.6 1.6.6-1.6.6-.6 1.6-.6-1.6-1.6-.6 1.6-.6Z"/>',
  chat: '<path d="M3.6 5.6A2.1 2.1 0 0 1 5.7 3.5h8.6a2.1 2.1 0 0 1 2.1 2.1v5.8a2.1 2.1 0 0 1-2.1 2.1H9.2l-3.6 2.9v-2.9h-.1a1.9 1.9 0 0 1-1.9-1.9Z"/><path d="M7 7.6h6M7 10.4h3.8"/>',
  doubao: '<rect x="3.8" y="6.3" width="12.4" height="9.6" rx="2.8"/><path d="M10 3.3v3"/><circle cx="10" cy="2.9" r="0.9"/><path d="M7.7 10.3h.01M12.3 10.3h.01"/><path d="M8.1 13h3.8"/>',
  rail: '<rect x="5" y="3.2" width="10" height="10.6" rx="2.6"/><path d="M5 9.6h10"/><path d="M7.6 6.2h4.8"/><path d="M7.2 13.8 5.6 16.6M12.8 13.8l1.6 2.8"/><circle cx="7.6" cy="11.6" r="0.9"/><circle cx="12.4" cy="11.6" r="0.9"/>',
  room: '<rect x="3.4" y="4.4" width="13.2" height="11.2" rx="1.8"/><path d="M3.4 8.2h13.2M8.4 8.2v7.4"/>',
  datefix: '<rect x="3.6" y="4.8" width="12.8" height="11.6" rx="2"/><path d="M3.6 8.4h12.8"/><path d="M7.2 3.3v2.7M12.8 3.3v2.7"/><path d="M6.9 11.3h2.2M6.9 13.7h4.6"/>',
  open: '<path d="M3.5 6.5A1.5 1.5 0 0 1 5 5h3l1.5 2h5A1.5 1.5 0 0 1 16 8.5V9"/><path d="M3.2 9.5h13.6l-1.5 5.4a1.6 1.6 0 0 1-1.55 1.2H5.9a1.6 1.6 0 0 1-1.55-1.2Z"/>',
  clean: '<path d="M14.5 4.5 9.2 9.8"/><path d="M8.8 8.9 5.6 12.1l2.9 2.9 3.2-3.2Z"/><path d="M5.6 12.1 3.5 16.5l4.4-2.1"/>',
  autostart: '<path d="M10 3.5v6.2"/><path d="M6.6 6.1a5.1 5.1 0 1 0 6.8 0"/>',
  update: '<circle cx="10" cy="10" r="6.6"/><path d="M10 13.4V6.8"/><path d="M7.3 9.5 10 6.8l2.7 2.7"/>',
  validity: '<circle cx="10" cy="10" r="6.5"/><path d="M10 6.2V10l2.6 1.6"/>',
  settings: '<path d="M3.5 7h13M3.5 13h13"/><circle cx="7.5" cy="7" r="1.9"/><circle cx="12.5" cy="13" r="1.9"/>',
  quit: '<path d="M12.4 6.4V5.2A1.7 1.7 0 0 0 10.7 3.5H5.2A1.7 1.7 0 0 0 3.5 5.2v9.6a1.7 1.7 0 0 0 1.7 1.7h5.5a1.7 1.7 0 0 0 1.7-1.7v-1.2"/><path d="M9.6 10h7.1M14.2 7.4 16.8 10l-2.6 2.6"/>',
  admin: '<path d="M10 3.2 4.7 5.3v4.4c0 3.3 2.2 5.9 5.3 7.1 3.1-1.2 5.3-3.8 5.3-7.1V5.3Z"/><path d="M7.7 9.9l1.7 1.7 3-3"/>',
  codes: '<circle cx="7.2" cy="12.4" r="3.1"/><path d="M9.4 10.2 15.8 3.8M13.2 6.4l1.8 1.8M11.4 8.2l1.8 1.8"/>'
};

// 下一帧执行。WebView2 在窗口被遮挡时会节流 rAF，这里配一个超时兜底，
// 免得菜单因为「一直没等到下一帧」而卡在全透明状态不出现。
function ctxNextFrame(fn) {
  let done = false;
  const run = () => {
    if (done) return;
    done = true;
    fn();
  };
  requestAnimationFrame(run);
  setTimeout(run, 60);
}

function ctxIcon(name) {
  const paths = CTX_ICONS[name];
  if (!paths) return '';
  return '<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" '
    + `stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths}</svg>`;
}

// 按后端给的条目建一行（普通条目 / 分组行 / 分隔线）
function ctxBuildRow(entry) {
  if (entry.kind === 'sep') {
    const sep = document.createElement('div');
    sep.className = 'ctx-sep';
    return sep;
  }
  const row = document.createElement('div');
  row.className = 'ctx-item';
  row.dataset.id = entry.id || '';
  row.dataset.kind = entry.kind || 'item';
  row._entry = entry;

  if (entry.checked) row.classList.add('checked');
  if (entry.danger) row.classList.add('danger');
  if (entry.disabled) row.classList.add('disabled');
  row.innerHTML = `<span class="ctx-icon">${ctxIcon(entry.icon)}</span>`
    + '<span class="ctx-label"></span>'
    + (entry.kind === 'group'
      // 子菜单默认向左展开，所以箭头也朝左；翻到右边时由 CSS 转 180°
      ? '<span class="ctx-arrow"><svg viewBox="0 0 10 10" fill="none" stroke="currentColor" '
        + 'stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">'
        + '<path d="M6.2 2.4 3.8 5l2.4 2.6"/></svg></span>'
      : (entry.checked
        ? '<span class="ctx-check"><svg viewBox="0 0 10 10" fill="none" stroke="currentColor" '
          + 'stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">'
          + '<path d="M1.8 5.2 4 7.4 8.2 3.2"/></svg></span>'
        : '<span class="ctx-check"></span>'));
  // 文案用 textContent 落进去，避免菜单文案里的字符被当成 HTML
  row.querySelector('.ctx-label').textContent = entry.label || '';

  row.addEventListener('mouseenter', () => {
    if (entry.kind === 'group') {
      ctxScheduleSub(row, entry);
    } else {
      // 滑过普通行不能立刻收子菜单：手从分组行往左移进子菜单时，上下抖一点就会碰到
      // 相邻行，立刻收起就再也够不到子菜单了。这里只排队收起，进到子菜单里会取消。
      ctxScheduleSubClose();
    }
  });
  row.addEventListener('click', (e) => {
    e.stopPropagation();
    // 纯展示条目（如「有效期」）不触发任何动作
    if (entry.disabled) return;
    if (entry.kind === 'group') {
      ctxShowSub(row, entry);
      return;
    }
    ctxRun(entry.id);
  });
  return row;
}

function ctxClearSub() {
  ctxCancelSub();
  if (ctxSubRow) ctxSubRow.classList.remove('active');
  ctxSubRow = null;
  ctxSubSeq++;
  ctxSub.classList.add('hidden');
  ctxSub.classList.remove('entering', 'closing');
  ctxSub.innerHTML = '';
  ctxRoot.classList.remove('ctx-sub-right');
}

function ctxCancelOpen() {
  clearTimeout(ctxOpenTimer);
  ctxOpenTimer = null;
  ctxPendingRow = null;
}

function ctxCancelClose() {
  clearTimeout(ctxCloseTimer);
  ctxCloseTimer = null;
}

function ctxScheduleSub(row, entry) {
  ctxCancelClose();
  // 已经是展开的这一组：不用再排队
  if (ctxSubRow === row) { ctxCancelOpen(); return; }
  // 已经在等这一组展开：保持原来的计时，别每帧都把它顶回起点（否则永远到不了 80ms）
  if (ctxPendingRow === row) return;
  ctxCancelOpen();
  ctxPendingRow = row;
  ctxOpenTimer = setTimeout(() => {
    ctxOpenTimer = null;
    ctxPendingRow = null;
    ctxShowSub(row, entry);
  }, CTX_OPEN_DELAY);
}

function ctxCancelSub() {
  ctxCancelOpen();
  ctxCancelClose();
}

function ctxScheduleSubClose() {
  ctxCancelOpen();
  // 子菜单没开着就没什么可收的；已经在倒计时也不要重置（否则鼠标停在普通行上永不触发）
  if (ctxCloseTimer || !ctxSubRow) return;
  ctxCloseTimer = setTimeout(() => {
    ctxCloseTimer = null;
    ctxHideSub();
  }, CTX_CLOSE_DELAY);
}

// 子菜单的展开 / 收起只认「全局光标位置」，不认 WebView 的 hover 事件。
// 两个原因：窗口的可见可点击区域是 SetWindowRgn 裁出来的，光标跨过裁剪边界时浏览器
// 可能收不到 mouseleave / mouseenter，靠 hover 判断会把刚展开的子菜单误收；
// 另外分组行只有 32px 高，横向移向左侧子菜单时手一抖滑进相邻行就会被顶掉。
// 主进程每 33ms 轮询一次全屏光标位置，用元素命中测试判断光标在哪个行/面板里。
function ctxPointerTick(x, y) {
  if (!ctxOpen) return;
  const el = document.elementFromPoint(x, y);
  if (el && el.closest('.ctx-sub')) { ctxCancelSub(); return; }
  const row = el && el.closest('.ctx-panel .ctx-item');
  if (row && row.dataset.kind === 'group' && row._entry) {
    ctxScheduleSub(row, row._entry);
    return;
  }
  // 普通行、面板留白、分割线、以及窗口外：都只是排队收起，进到子菜单里会取消
  ctxScheduleSubClose();
}

async function ctxShowSub(row, entry) {
  ctxCancelSub();
  if (!ctxOpen || !entry.children || !entry.children.length) return;

  // 切换分组时把上一组的高亮摘掉，当前分组保持高亮（子菜单开着时它一直是「当前项」）
  if (ctxSubRow && ctxSubRow !== row) ctxSubRow.classList.remove('active');
  row.classList.add('active');

  ctxSubSeq++;
  ctxSubRow = row;
  ctxSub.innerHTML = '';
  entry.children.forEach((child) => ctxSub.appendChild(ctxBuildRow(child)));
  ctxSub.classList.remove('hidden', 'closing');
  watchShapeSize(ctxSub);

  // 同样直接量：读尺寸会强制同步布局，量完再落位（不用等帧，理由见 openCtxMenu）
  // 球永远贴在屏幕右下角，子菜单默认向左展开；左边放不下才翻到右
  const rootRect = ctxRoot.getBoundingClientRect();
  const rowRect = row.getBoundingClientRect();
  const subW = ctxSub.offsetWidth;
  const subH = ctxSub.offsetHeight;
  let left = rootRect.left - CTX_GAP - subW;
  const toRight = left < CTX_PAD;
  if (toRight) left = rootRect.right + CTX_GAP;
  left = Math.max(CTX_PAD, Math.min(left, window.innerWidth - CTX_PAD - subW));
  // 子菜单顶边对齐分组行，超出窗口时整块上移
  let top = rowRect.top - 6;
  top = Math.max(CTX_PAD, Math.min(top, window.innerHeight - CTX_PAD - subH));

  ctxSub.style.left = Math.round(left) + 'px';
  ctxSub.style.top = Math.round(top) + 'px';
  ctxSub.style.transformOrigin = `${toRight ? 'left' : 'right'} top`;
  // 箭头方向跟着展开方向走
  ctxRoot.classList.toggle('ctx-sub-right', toRight);
  // 子菜单同样要先把可点击区域补到它左边，再播入场，否则左侧会被裁掉一条
  await ctxSyncRegion();
  syncHitShapes();
  ctxNextFrame(() => {
    if (ctxOpen && ctxSubRow === row) ctxSub.classList.add('entering');
  });
}

function ctxHideSub() {
  if (!ctxSubRow) return;
  ctxCancelSub();
  ctxSubRow.classList.remove('active');
  ctxSubRow = null;
  const seq = ++ctxSubSeq;
  ctxSub.classList.remove('entering');
  ctxSub.classList.add('closing');
  setTimeout(() => {
    if (seq !== ctxSubSeq) return;
    ctxSub.classList.add('hidden');
    ctxSub.classList.remove('closing');
    ctxSub.innerHTML = '';
    ctxRoot.classList.remove('ctx-sub-right');
    syncHitShapes();
  }, 120);
}

// 菜单出现/收起前把新的形状立刻落下去。
// 调用处要 await 它再播入场动画，否则第一帧菜单会被旧的裁剪区域切掉一块。
async function ctxSyncRegion() {
  if (!ctxOpen) return;
  await pushHitShapes();
}

async function ctxRun(id) {
  if (!id) return;
  closeCtxMenu();
  try {
    await window.api.menuAction(id);
  } catch (err) {
    console.error('菜单动作执行失败', err);
  }
}

async function openCtxMenu(x, y) {
  if (ctxOpen) { closeCtxMenu(); return; }
  if (ctxOpening) return;
  ctxOpening = true;
  let model;
  try {
    model = await window.api.menuModel();
  } catch (err) {
    console.error('读取右键菜单失败', err);
    model = null;
  } finally {
    ctxOpening = false;
  }
  // 未激活：主进程已经弹了「请输入激活码」气泡，这里什么都不做
  if (!model || !model.licensed || !Array.isArray(model.items) || !model.items.length) return;

  ctxClearSub();
  ctxRoot.innerHTML = '';
  model.items.forEach((entry) => ctxRoot.appendChild(ctxBuildRow(entry)));
  ctxRoot.classList.remove('hidden', 'entering', 'closing');
  ctxLayer.classList.remove('hidden');
  watchShapeSize(ctxRoot);
  ctxOpen = true;
  document.body.classList.add('menu-open');
  setBallHovered(false);

  // 先按左上角量出尺寸，再按光标位置摆好：全程 opacity 为 0，不会闪一下再跳。
  // 读 offsetWidth/offsetHeight 会强制同步布局，量到的就是最终尺寸（图标是内联 SVG，
  // 尺寸由 CSS 固定，不存在「稍后再变高」的情况，所以不用等帧——等帧在窗口被遮挡时
  // 会被 WebView2 节流，反而让菜单迟迟不出现）。
  ctxRoot.style.left = '0px';
  ctxRoot.style.top = '0px';
  const w = ctxRoot.offsetWidth;
  const h = ctxRoot.offsetHeight;
  const W = window.innerWidth;
  const H = window.innerHeight;
  // 默认在光标右下展开；贴边时翻到左上，和系统菜单一致
  const flipX = x + w > W - CTX_PAD;
  const flipY = y + h > H - CTX_PAD;
  let left = flipX ? x - w : x;
  let top = flipY ? y - h : y;
  left = Math.max(CTX_PAD, Math.min(left, W - CTX_PAD - w));
  top = Math.max(CTX_PAD, Math.min(top, H - CTX_PAD - h));
  ctxRoot.style.left = Math.round(left) + 'px';
  ctxRoot.style.top = Math.round(top) + 'px';
  // 缩放原点落在光标那一角：从鼠标处「弹」出来，而不是原地放大
  ctxRoot.style.transformOrigin = `${flipX ? 'right' : 'left'} ${flipY ? 'bottom' : 'top'}`;
  // 先把可点击区域撑到菜单大小，再播入场：否则菜单会先被旧的裁剪矩形切掉一块
  await ctxSyncRegion();
  syncHitShapes();
  ctxNextFrame(() => {
    if (ctxOpen) ctxRoot.classList.add('entering');
  });
}

function closeCtxMenu() {
  if (!ctxOpen) return;
  ctxOpen = false;
  ctxCancelSub();
  ctxHideSub();
  document.body.classList.remove('menu-open');
  ctxRoot.classList.remove('entering');
  ctxRoot.classList.add('closing');
  ctxRoot.classList.remove('ctx-sub-right');
  setTimeout(() => {
    if (ctxOpen) return;
    ctxRoot.classList.add('hidden');
    ctxRoot.classList.remove('closing');
    ctxRoot.innerHTML = '';
    ctxLayer.classList.add('hidden');
    // 菜单已经不在屏上：窗口区域里把菜单那几块去掉
    syncHitShapes();
  }, 130);
}

// 子菜单内部也吃鼠标事件：从分组行斜着移进子菜单时不能被判成「离开」
ctxSub.addEventListener('mouseenter', ctxCancelSub);
ctxSub.addEventListener('mouseleave', ctxScheduleSubClose);

// ===== 事件绑定 =====
btn.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  openCtxMenu(e.clientX, e.clientY);
});

// 整个主窗口屏蔽 WebView2 浏览器默认右键菜单（返回/刷新/另存为/打印/更多工具/检查等）；
// 小球主体的右键由上面的 btn 监听单独打开自定义工具菜单，气泡内右键也一并吞掉。
document.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  if (ctxOpen && !e.target.closest('#ctxMenu')) closeCtxMenu();
});

// 点窗口内菜单以外的位置：收起菜单（点窗口外由主进程的 mouse-outside-click 负责）
document.addEventListener('mousedown', (e) => {
  if (!ctxOpen) return;
  if (e.target.closest('#ctxMenu') || e.target.closest('#floatButton')) return;
  closeCtxMenu();
});

// 右上角关闭按钮：退出或最小化到托盘（由设置决定）
miniClose.addEventListener('click', (e) => {
  e.stopPropagation();
  window.api.requestClose();
});

// 对话弹窗右上角关闭按钮：仅收起气泡
bubbleClose.addEventListener('click', (e) => {
  e.stopPropagation();
  collapse(true);
});

// 「请输入激活码」常驻气泡：点气泡本体打开激活窗口，并清掉常驻态
msgBubble.addEventListener('click', (e) => {
  // 到点提醒气泡：点它就看今天的待办明细
  if (remindPromptOpen) {
    e.stopPropagation();
    remindPromptOpen = false;
    clearTimeout(msgTimer);
    bubbleHide(msgBubble);
    todo.picked = false;
    openTodoPanel();
    return;
  }
  if (!licensePromptOpen) return;
  e.stopPropagation();
  licensePromptOpen = false;
  clearTimeout(msgTimer);
  bubbleHide(msgBubble);
  window.api.openLicense();
});

// Esc 收起输入气泡 / 文档面板 / 人脸比对气泡 / 右键菜单
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  if (ctxOpen) { closeCtxMenu(); return; }
  if (expanded) collapse();
  if (docs.open) hideDocsPanel();
  if (dd.open) hideDdPanel();
  if (face.open) hideFacePanel();
  if (wm.open) hideWmPanel();
  if (fs.open) hideFsPanel();
  if (shred.open) hideShredPanel();
  if (album.open) hideAlbumPanel();
  if (idcard.open) hideIdcardPanel();
  if (ip.open) hideIpPanel();
  if (exState.open) hideExPanel();
  if (rail.open) hideRailPanel();
  if (room.open) hideRoomPanel();
  if (disp.open) hideDispPanel();
  if (db.open) hideDoubaoPanel();
});

// ===== 随机表情池 =====
// 从 32 个表情中剔除固定触发的 5 个（00 睡眠 / 10 开心 / 12 失落 / 15 疲惫 / 21 生气），
// 其余 27 个全部进入随机池，随机间隔展示后回落“待机放空 02”
const RANDOM_EMOTIONS = [
  '01', '02', '03', '04', '05', '06', '07', // 生命周期：唤醒/待机/好奇/发呆/加载苏醒/休眠/抖动唤醒
  '11', '13', '14', '16', '17', '18', '19', '20', // 情绪：疑惑/惊讶/害羞/专注/慌张/无奈/满意/困惑
  '30', '31', '32', '33', '34', '35', '36', '37', '38', '39', '40', '41' // 代理状态：思考中/接收任务/忙碌/完成/出错/等待输入/联网加载/回忆/拒绝/回复/检索/停止
];
let eyeTimer = null;

// 连续点击三下触发：生气
let clickCount = 0;
let clickTimer = null;
let greetTimer = null;
const CLICK_WINDOW = 800; // 连续点击判定窗口 ms（相邻两次点击间隔）
const CLICK_GREET_DELAY = 180; // 单击打招呼延迟：三连击在窗口内可取消，不先闪一下 greet

function randomOf(arr) { return arr[Math.floor(Math.random() * arr.length)]; }

function scheduleEyeAnim() {
  // 随机间隔 1.2s ~ 4.2s 触发一次动画
  const delay = 1200 + Math.random() * 3000;
  eyeTimer = setTimeout(() => playEyeAnim(), delay);
}

function playEyeAnim() {
  // 表情展示期间（含睡觉）跳过随机动画，避免互相干扰；
  // 宠物样式没有随机表情对应的动作片段，随机表情只会打断正在播的动画，直接跳过
  if (moodActive || (petStyle === 'pet' && petEnabled)) { scheduleEyeAnim(); return; }
  showMood(randomOf(RANDOM_EMOTIONS), false, 1600 + Math.random() * 400);
  scheduleEyeAnim();
}

// 页面加载后启动随机表情循环
// （空闲睡觉计时 resetIdleTimer 在文件末尾启动，避免 let 变量 TDZ 问题）
scheduleEyeAnim();

// ===== 表情状态：由 emotion-ball 引擎渲染，执行时机不变 =====
let moodTimer = null;
let moodActive = false;
// 睡觉持续状态：2 分钟无点击触发，点击主体唤醒
let sleeping = false;
// 唤醒过渡：刚醒来先进入“困”状态，结束后再回到随机表情
let waking = false;
let idleTimer = null;
let drowsyTimer = null;
const IDLE_DROWSY_MS = 110000; // 1 分 50 秒：先犯困（持续 10 秒）
const IDLE_SLEEP_MS = 120000; // 2 分钟：进入睡眠
// 各表情展示时长（犯困默认 5 秒，空闲犯困由调用方显式传 10 秒覆盖）
const MOOD_DURATION = {
  '10': 2000, // 开心
  '12': 2000, // 失落（复制失败）
  '15': 5000, // 疲惫（困，唤醒后 5 秒）
  '21': 3000  // 生气
};

// 回落目标：待机放空
const IDLE_EMOTION = '02';

function clearMood() {
  ball.setEmotion(IDLE_EMOTION);
  currentMood = IDLE_EMOTION;
  moodActive = false;
  clearTimeout(moodTimer);
  syncPetIdle();
}

function showMood(id, persistent = false, duration, petOpts) {
  // 不经过 clearMood 回落：避免宠物先闪回待机再切到目标动作
  clearTimeout(moodTimer);
  ball.setEmotion(IDLE_EMOTION);
  ball.setEmotion(id);
  currentMood = id;
  moodActive = true;
  // 宠物样式：只有映射表里有对应动作的表情才驱动宠物；
  // 未知表情（随机池/忙碌 32/检索 40 等）不做任何事，避免打断正在播的动画；
  // waking 期间由 wakeUp 自己播「醒来」链，这里不覆盖
  if (petStyle === 'pet' && petEnabled && !waking) {
    const act = EMOTION_TO_PET[id];
    if (act) PetPlayer.play(act, petOpts);
  }
  if (persistent) return; // 持续表情（睡觉）不自动退出，等待点击唤醒
  moodTimer = setTimeout(clearMood, duration || MOOD_DURATION[id] || 2000);
}

// 空闲犯困：1 分 50 秒先播放“困”10 秒，120 秒由 enterSleep 覆盖进入睡眠
function enterDrowsy() {
  if (sleeping) return;
  showMood('15', false, 10000); // 疲惫（困）
  // 收尾加守卫：若期间已进入睡眠，则不清场，避免把睡眠表情清掉
  clearTimeout(moodTimer);
  moodTimer = setTimeout(() => { if (!sleeping) clearMood(); }, 10000);
}

// 空闲睡觉：超过 2 分钟没有点击主体 → 进入持续睡觉状态
function enterSleep() {
  sleeping = true;
  waking = false;
  showMood('00', true); // 睡眠
}

// 睡眠被唤醒：宠物样式播「醒来」链（蜷睡→坐起→哈欠→待机，约 9.2 秒）；
// 球样式仍维持「困 5 秒」。
function wakeUp() {
  if (!sleeping && !waking) return;
  const wasSleeping = sleeping;
  sleeping = false;
  waking = true;
  const petWake = wasSleeping && petStyle === 'pet' && petEnabled;
  const wakeMs = petWake ? 9200 : MOOD_DURATION['15'];
  clearMood();
  showMood('15', false, wakeMs); // 疲惫（困）
  if (petWake) PetPlayer.play('wake', { restart: true });
  setTimeout(() => { waking = false; }, wakeMs);
}

function resetIdleTimer() {
  clearTimeout(idleTimer);
  clearTimeout(drowsyTimer);
  drowsyTimer = setTimeout(enterDrowsy, IDLE_DROWSY_MS);
  idleTimer = setTimeout(enterSleep, IDLE_SLEEP_MS);
}

// ===== 眼睛：跟随鼠标（整个屏幕范围，主进程每 33ms 轮询全局鼠标位置） =====
window.api.onGlobalMouse(({ mx, my, wx, wy }) => {
  updateBallHover(mx, my, wx, wy);
  syncPanelCursor();
  // 右键菜单开着时，用全局光标位置判断子菜单该不该展开/收起（不依赖 WebView 的 hover）
  if (ctxOpen) {
    const dpr = window.devicePixelRatio || 1;
    ctxPointerTick((mx - wx) / dpr, (my - wy) / dpr);
  }
  // 宠物样式不做鼠标跟随：视频是完整动作片段，逐帧位移会打断/干扰正在播的动画
  if (petStyle === 'pet') return;
  // 生气表情时取消瞳孔跟随（愤怒的眼神固定）
  if (ball.emotionId === '21') { ball.clearGaze(); return; }
  const rect = btn.getBoundingClientRect();
  // 主体中心在屏幕上的坐标 = 窗口位置 + 主体在窗口内的位置
  const cx = wx + rect.left + rect.width / 2;
  const cy = wy + rect.top + rect.height / 2;
  // 归一化到 [-1, 1]，交给引擎做眼神跟随
  let dx = (mx - cx) / (rect.width / 2);
  let dy = (my - cy) / (rect.height / 2);
  dx = Math.max(-1, Math.min(1, dx));
  dy = Math.max(-1, Math.min(1, dy));
  ball.setGaze(dx, dy);
});

// 输入框回车：激活码模式走激活，其它走下载
urlInput.addEventListener('keydown', async (e) => {
  if (e.key !== 'Enter') return;
  if (inputMode === 'license') {
    if (activating) return;
    const code = urlInput.value.trim();
    if (!code) {
      setStatus(T('license.needCode'), 'err');
      return;
    }
    await doActivateInBubble(code);
    return;
  }
  if (downloading) return;
  const url = urlInput.value.trim();
  if (!url) {
    setStatus(T('input.needUrl'), 'err');
    return;
  }
  if (!/^https?:\/\//i.test(url)) {
    setStatus(T('input.badScheme'), 'err');
    return;
  }
  await doDownload(url);
});

// ===== 管理员登录（同一个气泡，风格与激活码输入完全一致） =====
adminUser.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); adminPass.focus(); }
});
adminPass.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); doAdminLoginInBubble(); }
});
adminGo.addEventListener('click', () => doAdminLoginInBubble());

async function doAdminLoginInBubble() {
  if (adminLogining) return;
  const user = adminUser.value.trim();
  // 口令只去首尾空白；中间的空格/全角字符属于输入事故，先在本地拦下来，
  // 不要拿去撞服务端 —— 白烧一次失败次数，5 分钟内错满 3 次就锁 10 分钟。
  const pass = adminPass.value.trim();
  if (!user || !pass) {
    setStatus(T('license.adminNeed'), 'err');
    return;
  }
  if (/[^\x21-\x7E]/.test(pass)) {
    setStatus(T('license.adminBadChars'), 'err');
    return;
  }
  adminLogining = true;
  adminGo.disabled = true;
  setStatus(T('license.adminDoing'));
  try {
    const name = await window.api.adminLogin(user, pass);
    setStatus(T('license.adminOk', { name }), 'ok');
    showMood('10');
    setTimeout(() => {
      if (expanded && inputMode === 'admin') collapse();
    }, 1400);
  } catch (err) {
    setStatus('✗ ' + String(err), 'err');
    showMood('12');
    adminPass.focus();
    adminPass.select();
  } finally {
    adminLogining = false;
    adminGo.disabled = false;
  }
}

// ===== 下载 =====
function setStatus(text, type = '') {
  statusText.textContent = text;
  statusText.className = 'status-text' + (type ? ' ' + type : '');
  // 状态文字会换行（错误提示可能两三行），气泡变高后要同步把窗口放高，
  // 否则顶部的标题会被窗口可见区裁掉（气泡是底部锚定的，窗口不够高就往上溢出）
  fitInputBubbleSoon();
}

let fitBubbleTimer = null;
function fitInputBubbleSoon() {
  clearTimeout(fitBubbleTimer);
  fitBubbleTimer = setTimeout(fitInputBubble, 60);
}

async function fitInputBubble() {
  if (!expanded) return;
  // 窗口尺寸固定，气泡高度变化只需把新形状重报一次
  syncHitShapes();
}

// 进度监听器只注册一次
window.api.onProgress(({ received, total, filename }) => {
  if (total > 0) {
    const pct = Math.min(100, Math.round((received / total) * 100));
    progressFill.style.width = pct + '%';
    const mb = (received / 1024 / 1024).toFixed(1);
    const totalMb = (total / 1024 / 1024).toFixed(1);
    progressText.textContent = T('input.downloading', { pct, mb, total: totalMb });
  } else {
    progressFill.style.width = '80%';
    const mb = (received / 1024 / 1024).toFixed(1);
    progressText.textContent = T('input.downloaded', { mb, name: filename });
  }
});

async function doDownload(url) {
  downloading = true;
  petTaskStart();
  progressWrap.classList.remove('hidden');
  progressFill.style.width = '0%';
  progressText.textContent = T('input.connecting');
  setStatus('');

  const result = await window.api.startDownload(url);
  downloading = false;
  petTaskEnd(!!(result && result.ok));

  if (result.ok) {
    progressFill.style.width = '100%';
    progressText.textContent = T('input.done');
    if (result.copiedToClipboard) {
      setStatus('', 'ok');
      showMood('10'); // 开心
      // 稍作停留后收起输入气泡，改用消息气泡提示
      setTimeout(() => {
        if (!downloading) {
          canHidePanel('input', true); // 下载完成是明确收尾：即使固定着也解除固定并收起
          bubbleHide(bubble, true);
          expanded = false;
          urlInput.value = '';
          progressWrap.classList.add('hidden');
          statusText.textContent = '';
          statusText.className = 'status-text';
          showMsg(T('input.okCopied'));
        }
      }, 1000);
    } else {
      setStatus(T('input.okNoClip'), 'ok');
      showMood('10'); // 开心
      setTimeout(() => {
        if (!downloading) {
          canHidePanel('input', true); // 下载完成是明确收尾：即使固定着也解除固定并收起
          bubbleHide(bubble, true);
          expanded = false;
          urlInput.value = '';
          progressWrap.classList.add('hidden');
          statusText.textContent = '';
          statusText.className = 'status-text';
          showMsg(T('input.okPathText'));
        }
      }, 1000);
    }
  } else {
    progressWrap.classList.add('hidden');
    setStatus('✗ ' + result.error, 'err');
    showMood('12'); // 失落（复制失败）
  }
}

// 气泡内直接激活：输入框回车 → 校验签名 → 落盘 → 就地解锁，不打开任何窗口
async function doActivateInBubble(code) {
  activating = true;
  setStatus(T('license.activating'));
  try {
    await window.api.activate(code);
    setStatus(T('license.activated'), 'ok');
    showMood('10');
    setTimeout(() => {
      if (!expanded) return;
      collapse();
    }, 1200);
  } catch (err) {
    setStatus('✗ ' + String(err), 'err');
    showMood('12');
  } finally {
    activating = false;
  }
}

// ===== 主进程触发的事件 =====
window.api.onActivateInput((payload) => {
  // 三种用途：license（激活码）、admin（管理员登录）、其余按链接输入处理
  const raw = payload && payload.mode;
  const mode = raw === 'license' ? 'license' : (raw === 'admin' ? 'admin' : 'url');
  expand(mode);
  // 每日复核发现激活码被作废/解绑时，主进程会带一句原因进来，直接写在气泡状态行
  if (mode === 'license' && payload && payload.reason) {
    setStatus('✗ ' + payload.reason, 'err');
    showMood('12');
  }
});
// 启动补取一次：只在"事件发得比监听还早"时才补弹，用户主动关掉后不会再冒出来
window.api.promptTake().then((pending) => {
  if (pending == null || pending === false) return;
  expand('license');
  if (typeof pending === 'string' && pending) {
    setStatus('✗ ' + pending, 'err');
    showMood('12');
  }
}).catch(() => {});
window.api.onToast((msg) => showMsg(msg));
// 更新下载进度：文字由 Rust 侧按语言拼好，这里只负责「同一口气泡不断刷新」。
// 30s 的兜底时长足够覆盖整个下载过程，每条进度都会重置计时器。
window.__TAURI__.event.listen('update-progress', (e) => showMsg(e.payload, 30000));
// 点击主窗口以外的屏幕任意位置（气泡以外）→ 收起输入气泡与文档面板
window.api.onOutsideClick(() => {
  // 点到窗口外的桌面/其它程序：立即清掉悬浮态，不等下一次鼠标轮询
  setBallHovered(false);
  // 右键菜单开着：点到菜单外面就先收起菜单（它也是「点空白消失」的一员）
  if (ctxOpen) { closeCtxMenu(); return; }
  // 正在系统文件选择框里操作：那不是「点空白收起」，不能收面板
  if (docsPickerOpen || Date.now() < docsSuppressUntil) return;
  if (facePickerOpen || Date.now() < faceSuppressUntil) return;
  if (wmPickerOpen || Date.now() < wmSuppressUntil) return;
  if (fsPickerOpen || Date.now() < fsSuppressUntil) return;
  if (albumPickerOpen || Date.now() < albumSuppressUntil) return;
  if (idcardPickerOpen || Date.now() < idcardSuppressUntil) return;
  if (exPickerOpen || Date.now() < exSuppressUntil) return;
  if (railPickerOpen || Date.now() < railSuppressUntil) return;
  if (roomPickerOpen || Date.now() < roomSuppressUntil) return;
  if (trPickerOpen || Date.now() < trSuppressUntil) return;
  if (chatPickerOpen || Date.now() < chatSuppressUntil) return;
  if (ddPickerOpen || Date.now() < ddSuppressUntil) return;
  if (ipPickerOpen || Date.now() < ipSuppressUntil) return;
  if (expanded) collapse();
  if (docs.open) hideDocsPanel();
  if (dd.open) hideDdPanel();
  if (face.open) hideFacePanel();
  if (wm.open) hideWmPanel();
  if (fs.open) hideFsPanel();
  if (shred.open) hideShredPanel();
  if (album.open) hideAlbumPanel();
  if (idcard.open) hideIdcardPanel();
  if (ip.open) hideIpPanel();
  if (exState.open) hideExPanel();
  if (rail.open) hideRailPanel();
  if (room.open) hideRoomPanel();
  if (disp.open) hideDispPanel();
  if (trState.open) hideTrPanel();
  if (todo.open) hideTodoPanel();
  if (chat.open) hideChatPanel();
  if (db.open) hideDoubaoPanel();
});

// 所有声明就绪后启动空闲睡觉计时（2 分钟无点击触发睡觉）
resetIdleTimer();

// ===== 文档工具：完全在悬浮球内完成（拖入 → 转换/压缩 → 进度 → 完成） =====
// 不再打开独立窗口：后端只把文件入队并发 docs-staged，气泡与按钮都在球边。

const invoke = window.__TAURI__.core.invoke;

// ===== 语言（默认中文，设置页切换后立即推送） =====
const T = (key, vars) => window.I18N.t(key, vars);

// 固定按钮：点一下固定当前气泡（一直展示），再点取消固定；状态同步见 syncPinButtons
document.querySelectorAll('.bubble-pin').forEach((pinBtn) => {
  pinBtn.addEventListener('click', (e) => {
    e.stopPropagation();
    togglePin(pinBtn.dataset.pin);
  });
});
syncPinButtons();

function applyLang(lang) {
  const next = lang === 'en' ? 'en' : 'zh';
  if (window.I18N.lang === next) return;
  window.I18N.setLang(next);
  syncPinButtons();
  if (docs.open) { renderDocs(); docsLayout(); }
  if (dd.open) { renderDd(); ddLayout(); }
  if (face.open) { renderFace(); faceLayout(); }
  if (wm.open) { renderWm(); wmLayout(); }
  if (album.open) { renderAlbum(); albumLayout(); }
  if (idcard.open) { renderIdcard(); idcardLayout(); }
  if (room.open) { renderRoom(); roomLayout(); }
  if (fs.open) { renderFs(); fsLayout(); }
  if (shred.open) { renderShred(); shredLayout(); }
  if (disp.open) { renderDisp(); dispLayout(); }
  if (todo.open) { todoRender(); todoLayout(); }
}

async function loadUiConfig() {
  let lang = 'zh';
  let cfg = null;
  try {
    cfg = await invoke('config_get');
    if (cfg && cfg.lang) lang = cfg.lang;
  } catch (err) {
    console.error('读取语言配置失败', err);
  }
  window.I18N.setLang(lang);
  syncPinButtons();
  applyBallAppearance(cfg);
  if (docs.open) { renderDocs(); docsLayout(); }
  if (dd.open) { renderDd(); ddLayout(); }
  if (face.open) { renderFace(); faceLayout(); }
  if (wm.open) { renderWm(); wmLayout(); }
  if (album.open) { renderAlbum(); albumLayout(); }
  if (idcard.open) { renderIdcard(); idcardLayout(); }
  if (rail.open) { renderRail(); railLayout(); }
  if (room.open) { renderRoom(); roomLayout(); }
  if (fs.open) { renderFs(); fsLayout(); }
  if (shred.open) { renderShred(); shredLayout(); }
  if (disp.open) { renderDisp(); dispLayout(); }
  if (todo.open) { todoRender(); todoLayout(); }
}

try {
  window.__TAURI__.event.listen('config-changed', (e) => {
    const cfg = e.payload || {};
    applyLang(cfg.lang);
    applyBallAppearance(cfg);
  });
} catch (err) {
  console.error('配置变更监听注册失败', err);
}

const docsBubble = document.getElementById('docsBubble');
const docsTitle = document.getElementById('docsTitle');
const docsClose = document.getElementById('docsClose');
const docsFiles = document.getElementById('docsFiles');
const docsModes = document.getElementById('docsModes');
const docsModeConvert = document.getElementById('docsModeConvert');
const docsModeCompress = document.getElementById('docsModeCompress');
const docsTargets = document.getElementById('docsTargets');
const docsLevels = document.getElementById('docsLevels');
const docsHint = document.getElementById('docsHint');
const docsActions = document.getElementById('docsActions');
const docsPick = document.getElementById('docsPick');
const docsStart = document.getElementById('docsStart');
const docsRun = document.getElementById('docsRun');
const docsRunName = document.getElementById('docsRunName');
const docsRunFill = document.getElementById('docsRunFill');
const docsRunLabel = document.getElementById('docsRunLabel');
const docsRunPct = document.getElementById('docsRunPct');
const docsCancel = document.getElementById('docsCancel');
const docsDone = document.getElementById('docsDone');
const docsDoneMsg = document.getElementById('docsDoneMsg');
const docsResults = document.getElementById('docsResults');
const docsOpenDir = document.getElementById('docsOpenDir');
const docsAgain = document.getElementById('docsAgain');
const docsBack = document.getElementById('docsBack');
const ballProgress = document.getElementById('ballProgress');
const ringArc = document.getElementById('ringArc');
const ballPctPill = document.getElementById('ballPctPill');
const ballPct = document.getElementById('ballPct');

const DOCS_W = 360;
const DOCS_MAX_H = 508;      // 主窗口 620，扣掉气泡 100px 底部偏移与顶部留白
const RING_LEN = 289;        // 2πr，r=46

const KIND_LABEL = {
  image: 'kind.image',
  word: 'kind.word',
  sheet: 'kind.sheet',
  slides: 'kind.slides',
  pdf: 'kind.pdf',
  text: 'kind.text',
  markdown: 'kind.markdown',
  html: 'kind.html',
  csv: 'kind.csv',
  rtf: 'kind.rtf',
  odf: 'kind.odf',
  epub: 'kind.epub',
  other: 'kind.other',
};

function kindLabel(kind) {
  const key = KIND_LABEL[kind];
  if (!key) return kind || '';
  const label = T(key);
  return label === key ? kind : label;
}

const docs = {
  open: false,
  stage: 'choose',   // choose | options | running | done
  files: [],
  mode: null,        // convert | compress
  level: 'normal',
  target: null,
  outputs: [],
  running: false,
  batch: [],         // 正在处理的那一批，跑完后从中摘掉、清出列表
};

let docsEntering = false;    // 连续拖入时避免重复播放入场
let docsQuietTimer = 0;      // 进度静默计时器：超时就把进度条切成「不确定进度」

// ---------- 面板尺寸：按内容高度自适应 ----------
async function docsLayout() {
  clearTimeout(docsBubble._hideTimer);
  docsBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(DOCS_MAX_H), Math.max(160, docsBubble.offsetHeight));
  await resizeNow(DOCS_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (docs.open) bubbleShow(docsBubble);
  });
}

/// 工具气泡互斥：打开新的工具前，先把其它还开着的气泡收起来，避免在同一位置叠住
async function hideOtherToolBubbles(except) {
  let any = false;
  // 用户主动打开/切换其它工具：原来固定的面板解除固定并让位（各气泡共用同一位置，不能同时展示两块）
  if (pinnedPanel && pinnedPanel !== except) unpinPanel();
  // 粘贴链接输入气泡同样占这个位置，先收起
  if (expanded) { collapse(); any = true; }
  if (except !== 'docs' && docs.open) { hideDocsPanel(); any = true; }
  if (except !== 'dd' && dd.open) { hideDdPanel(); any = true; }
  if (except !== 'face' && face.open) { hideFacePanel(); any = true; }
  if (except !== 'wm' && wm.open) { hideWmPanel(); any = true; }
  if (except !== 'album' && album.open) { hideAlbumPanel(); any = true; }
  if (except !== 'idcard' && idcard.open) { hideIdcardPanel(); any = true; }
  if (except !== 'ip' && ip.open) { hideIpPanel(); any = true; }
  if (except !== 'ex' && exState.open) { hideExPanel(); any = true; }
  if (except !== 'rail' && rail.open) { hideRailPanel(); any = true; }
  if (except !== 'room' && room.open) { hideRoomPanel(); any = true; }
  if (except !== 'fs' && fs.open) { hideFsPanel(); any = true; }
  if (except !== 'shred' && shred.open) { hideShredPanel(); any = true; }
  if (except !== 'disp' && disp.open) { hideDispPanel(); any = true; }
  if (except !== 'tr' && trState.open) { hideTrPanel(); any = true; }
  if (except !== 'todo' && todo.open) { hideTodoPanel(); any = true; }
  if (except !== 'chat' && chat.open) { hideChatPanel(); any = true; }
  if (except !== 'doubao' && db.open) { hideDoubaoPanel(); any = true; }
  // 消息提示气泡也占同一个位置，一并退场
  if (!msgBubble.classList.contains('hidden')) {
    bubbleHide(msgBubble);
    remindPromptOpen = false;
    any = true;
  }
  // 等淡出动画走完再让新面板入场，否则两块气泡会短暂压在一起
  if (any) await new Promise((r) => setTimeout(r, BUBBLE_HIDE_MS));
}

// 连续切换工具时只让最后一次打开生效，避免上一个 async 打开流程在等待后重新弹出
let toolOpenSeq = 0;

async function openDocsPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('docs');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  docs.open = true;
  // 完成页 / 运行中的进度页再打开时保持原页面：面板因失焦收起后，
  // 再点悬浮球应该回到刚才看到的那一页，而不是退回首页。
  if (docs.stage !== 'done' && docs.stage !== 'running') {
    docs.stage = 'choose';
    docs.mode = null;
    docs.target = null;
  }
  renderDocs();
  // 面板里有待处理文件时保持「检索资料」，收起面板或开跑后由其他表情接手
  if (docs.files.length && !docs.running) {
    showMood('40', true);
    clearTimeout(idleTimer);
    clearTimeout(drowsyTimer);
  }
  await docsLayout();
}

function hideDocsPanel(force) {
  if (!docs.open) return;
  if (!canHidePanel('docs', force)) return;
  docs.open = false;
  bubbleHide(docsBubble, true);
  // 任务仍在跑时保留球上的进度环，所以窗口不能缩到比进度环更小，
  // 进度环+百分比胶囊都在 112×112 的收起区域里，可直接收起。
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
  if (!docs.running) {
    clearMood();
    resetIdleTimer();
  }
}

// ---------- 文件 ----------
function mergeDocs(files) {
  files.forEach((f) => {
    if (!docs.files.some((x) => x.path === f.path)) docs.files.push(f);
  });
}

function renderDocsFiles() {
  docsFiles.innerHTML = '';
  if (!docs.files.length) {
    const empty = document.createElement('div');
    empty.className = 'docs-empty';
    empty.textContent = T('docs.empty');
    docsFiles.appendChild(empty);
    return;
  }
  docs.files.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';

    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = `${f.path} · ${kindLabel(f.kind) || f.kind}`;

    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel;

    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (docs.running) return;
      docs.files.splice(idx, 1);
      docs.target = null;
      renderDocs();
      docsLayout();
    });

    row.append(name, size, remove);
    docsFiles.appendChild(row);
  });
}

// 多文件时取目标格式交集；没有交集退回并集（逐文件提示）
function docsTargetsFor(files) {
  const per = files.filter((f) => f.targets && f.targets.length).map((f) => f.targets);
  if (!per.length) return [];
  const inter = per.reduce((acc, list) => acc.filter((t) => list.includes(t)));
  if (inter.length) return inter;
  return Array.from(new Set(per.flat()));
}

function docsCompressible() {
  return docs.files.filter((f) => f.canCompress);
}

function renderDocsTargets() {
  docsTargets.innerHTML = '';
  const targets = docsTargetsFor(docs.files);
  if (!targets.length) {
    docs.target = null;
    return;
  }
  targets.forEach((t) => {
    const chip = document.createElement('button');
    chip.className = 'chip' + (docs.target === t ? ' active' : '');
    chip.textContent = t.toUpperCase();
    chip.addEventListener('click', (e) => {
      e.stopPropagation();
      docs.target = t;
      Array.from(docsTargets.children).forEach((c) => c.classList.remove('active'));
      chip.classList.add('active');
      syncDocsControls();
    });
    docsTargets.appendChild(chip);
  });
}

function syncDocsControls() {
  const hasFiles = docs.files.length > 0;
  docsPick.textContent = hasFiles ? T('docs.pickMore') : T('docs.pick');

  // 提示行在 index.html 里是可选元素（当前被注释掉了）：没有它也要照常工作
  const setDocsHint = (text) => { if (docsHint) docsHint.textContent = text; };

  if (docs.stage === 'options' && docs.mode === 'convert') {
    const targets = docsTargetsFor(docs.files);
    docsStart.disabled = !(hasFiles && targets.length && docs.target);
    if (!hasFiles) {
      setDocsHint(T('docs.hintAddFirst'));
    } else if (!targets.length) {
      const first = docs.files.find((f) => !f.targets || !f.targets.length);
      setDocsHint(first
        ? T('docs.hintNoTargetOne', { name: first.name })
        : T('docs.hintNoTarget'));
    } else {
      setDocsHint(docs.target
        ? T('docs.hintWillConvert', { fmt: docs.target.toUpperCase() })
        : T('docs.hintPickTarget'));
    }
  } else if (docs.stage === 'options' && docs.mode === 'compress') {
    const ok = docsCompressible();
    docsStart.disabled = !(hasFiles && ok.length);
    if (!hasFiles) {
      setDocsHint(T('docs.hintAddFirst'));
    } else if (!ok.length) {
      const first = docs.files[0];
      setDocsHint(first ? first.compressHint : T('docs.hintNoCompress'));
    } else {
      const skip = docs.files.length - ok.length;
      const levelName = docs.level === 'small'
        ? T('docs.levelSmall')
        : docs.level === 'high' ? T('docs.levelHigh') : T('docs.levelNormal');
      setDocsHint(skip > 0
        ? T('docs.hintCompressSkip', { ok: ok.length, skip })
        : T('docs.hintCompressLevel', { level: levelName }));
    }
  } else {
    // 还没选「转换 / 压缩」时不能开跑：光有文件不足以确定要做什么
    docsStart.disabled = !hasFiles || !docs.mode;
    setDocsHint(hasFiles ? T('docs.hintPickMode') : T('docs.empty'));
  }
}

function renderDocs() {
  renderDocsFiles();

  // 面板是两级的：首页（选动作 / 选文件 / 进度）和完成页。完成页只留结果，
  // 首页元素全部收起，靠标题栏的返回按钮回到首页。
  const onDonePage = docs.stage === 'done';
  const showChoices = docs.stage === 'choose' || docs.stage === 'options';
  // 运行中只保留进度面板（文件名由 docsRunName 展示），避免文件列表与进度区重复显示文件名
  docsFiles.classList.toggle('hidden', docs.stage === 'running' || onDonePage);
  docsBack.classList.toggle('hidden', !onDonePage);
  docsModes.classList.toggle('hidden', !showChoices);
  docsTargets.classList.toggle('hidden', !(docs.stage === 'options' && docs.mode === 'convert'));
  docsLevels.classList.toggle('hidden', !(docs.stage === 'options' && docs.mode === 'compress'));
  if (docsHint) docsHint.classList.toggle('hidden', !showChoices);
  docsActions.classList.toggle('hidden', !showChoices);
  docsRun.classList.toggle('hidden', docs.stage !== 'running');
  docsDone.classList.toggle('hidden', docs.stage !== 'done');

  docsModeConvert.classList.toggle('active', docs.mode === 'convert');
  docsModeCompress.classList.toggle('active', docs.mode === 'compress');

  if (docs.stage === 'options' && docs.mode === 'convert') renderDocsTargets();

  if (showChoices) syncDocsControls();

  docsTitle.textContent = docs.files.length
    ? T(docs.files.length === 1 ? 'docs.titleCountOne' : 'docs.titleCount', { n: docs.files.length })
    : T('docs.title');
}

// 完成页 → 首页：丢掉这一批的结果与动作选择，回到「选转换 / 选压缩」
function docsBackToHome() {
  if (docs.running) return;
  docs.stage = 'choose';
  docs.outputs = [];
  docs.batch = [];
  docs.mode = null;
  docs.target = null;
  docs.level = 'normal';
  Array.from(docsLevels.children).forEach((c) => {
    c.classList.toggle('active', c.dataset.level === 'normal');
  });
  renderDocs();
  docsLayout();
}

// ---------- 交互 ----------
function selectDocsMode(mode) {
  if (docs.running) return;
  docs.mode = mode;
  if (mode === 'convert') {
    const targets = docsTargetsFor(docs.files);
    docs.target = targets.length ? (docs.target && targets.includes(docs.target) ? docs.target : null) : null;
  }
  docs.stage = 'options';
  renderDocs();
  docsLayout();
}

docsModeConvert.addEventListener('click', (e) => { e.stopPropagation(); selectDocsMode('convert'); });
docsModeCompress.addEventListener('click', (e) => { e.stopPropagation(); selectDocsMode('compress'); });

docsLevels.addEventListener('click', (e) => {
  const chip = e.target.closest('.chip');
  if (!chip) return;
  docs.level = chip.dataset.level;
  Array.from(docsLevels.children).forEach((c) => c.classList.remove('active'));
  chip.classList.add('active');
  syncDocsControls();
});

async function loadPendingDocs() {
  try {
    const paths = await invoke('docs_take_pending');
    if (!Array.isArray(paths) || !paths.length) return 0;
    const info = await invoke('docs_inspect', { paths });
    const added = (info || []).filter((f) => !docs.files.some((x) => x.path === f.path)).length;
    mergeDocs(info || []);
    return added;
  } catch (err) {
    console.error('读取待处理文件失败', err);
    return 0;
  }
}

async function pickDocs() {
  // 选择框是独立窗口：期间所有点击都不该被当作「点空白收起」
  docsPickerOpen = true;
  try {
    const paths = await invoke('docs_pick_files');
    if (!Array.isArray(paths) || !paths.length) {
      // 取消了也要保证面板还在（极端情况下可能已被别的路径收起）
      await hideOtherToolBubbles('docs');
      docs.open = true;
      renderDocs();
      await docsLayout();
      return;
    }
    await invoke('docs_stage', { paths });
    await loadPendingDocs();
    await hideOtherToolBubbles('docs');
    docs.open = true;
    docs.stage = docs.mode ? 'options' : 'choose';
    renderDocs();
    await docsLayout();
  } catch (err) {
    if (docsHint) docsHint.textContent = T('docs.pickFailed', { err });
    await hideOtherToolBubbles('docs');
    docs.open = true;
    renderDocs();
    await docsLayout();
  } finally {
    docsPickerOpen = false;
  }
}

function showRing(percent) {
  ballProgress.classList.remove('hidden');
  ballPctPill.classList.remove('hidden');
  updateRing(percent);
  // 所有带进度环的任务都进宠物队列播 work（不打断上一个动作，也不被睡觉/表情吞掉）
  petTaskStart();
}

function updateRing(percent) {
  const pct = Math.max(0, Math.min(100, Number(percent) || 0));
  const offset = RING_LEN * (1 - pct / 100);
  ringArc.style.strokeDashoffset = String(offset);
  ballPct.textContent = `${Math.round(pct)}%`;
}

// result: true=成功、false=失败、null=取消/中止（不播 happy/sad，只回待机）
// 不传参数（如 catch 里先收环、随后统一走 onXDone）时不动宠物状态，避免重复结算
function hideRing(result) {
  ballProgress.classList.add('hidden');
  ballPctPill.classList.add('hidden');
  updateRing(0);
  if (arguments.length > 0) petTaskEnd(result);
}

// 某些链路没有中间进度（PDF→DOCX 在 sidecar 里一次跑完，只在结束时出结果），
// 静默超过 1.2s 就把进度条改成不确定动画，不要一直停在 0% 让人以为卡死。
function armDocsQuiet() {
  clearTimeout(docsQuietTimer);
  docsQuietTimer = setTimeout(() => {
    if (!docs.running) return;
    docsRunFill.classList.add('is-indeterminate');
    docsRunPct.textContent = T('docs.working');
  }, 1200);
}

function disarmDocsQuiet() {
  clearTimeout(docsQuietTimer);
  docsQuietTimer = 0;
  docsRunFill.classList.remove('is-indeterminate');
}

async function startDocsJob() {
  if (!docs.files.length || docs.running || !docs.mode) return;
  if (docs.mode === 'convert' && !docs.target) return;
  docs.running = true;
  docs.stage = 'running';
  docs.outputs = [];
  // 记下这一批的文件，跑完后只把它们从列表里摘掉——
  // 跑的过程中新拖进来的文件要留在面板里，等下一批处理。
  docs.batch = docs.files.map((f) => f.path);
  docsRunName.textContent = docs.files[0] ? docs.files[0].name : '';
  docsRunLabel.textContent = T('docs.fileCount', { n: docs.files.length });
  docsRunPct.textContent = '0%';
  docsRunFill.style.width = '0%';
  disarmDocsQuiet();
  armDocsQuiet();
  renderDocs();
  await docsLayout();
  showRing(0);

  try {
    await invoke('docs_start', {
      job: {
        paths: docs.files.map((f) => f.path),
        mode: docs.mode,
        target: docs.target,
        level: docs.level,
      },
    });
  } catch (err) {
    docs.running = false;
    hideRing();
    onDocsDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onDocsProgress(payload) {
  if (!payload || !docs.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  disarmDocsQuiet();
  docsRunFill.style.width = `${pct}%`;
  docsRunPct.textContent = `${Math.round(pct)}%`;
  armDocsQuiet();
  if (payload.name) docsRunName.textContent = payload.name;
  if (payload.label) {
    docsRunLabel.textContent = payload.total
      ? `${payload.index + 1}/${payload.total} · ${payload.label}`
      : payload.label;
  }
  updateRing(pct);
}

function onDocsDone(payload) {
  const ok = !!(payload && payload.ok);
  docs.running = false;
  disarmDocsQuiet();
  docs.outputs = (payload && payload.outputs) || [];
  hideRing(ok);
  // 这一批已经结束：把它们从已上传列表里摘掉，再次打开面板从「选择文件」开始，
  // 不会把上一批文件带回来。结果仍留在 docs.outputs 里给完成页展示。
  docs.files = docs.files.filter((f) => !(docs.batch || []).includes(f.path));
  docs.batch = [];

  // 先把完成页内容准备好：即使此刻面板是收起的，下次打开也应该直接是完成页，
  // 而不是空壳或还停在进度页。
  docs.stage = 'done';
  docsDoneMsg.textContent = T(payload && payload.ok ? 'docs.successStatus' : 'docs.failedToast');
  docsDoneMsg.className = 'docs-done-msg' + (payload && payload.ok ? '' : ' err');
  docsResults.innerHTML = '';
  docs.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';

    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;

    const delta = document.createElement('span');
    delta.className = 'delta';
    delta.textContent = T('docs.successStatus');

    row.append(name, delta);
    docsResults.appendChild(row);
  });
  docsOpenDir.disabled = !(payload && payload.ok);

  // 用户中途收了气泡：只在球边提示一句，不强行弹回面板
  if (!docs.open) {
    if (payload && payload.ok) {
      showMsg(T('docs.doneToast', { n: docs.outputs.length }), 2600);
    } else {
      showMsg(T('docs.failedToast'), 2600);
    }
    return;
  }

  renderDocs();
  docsLayout();
}

docsPick.addEventListener('click', (e) => { e.stopPropagation(); pickDocs(); });
docsStart.addEventListener('click', (e) => { e.stopPropagation(); startDocsJob(); });
docsCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('docs_cancel').catch(() => {});
  docsRunLabel.textContent = T('docs.canceling');
});
docsOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  // 资源管理器是独立窗口，点进去的瞬间别把面板收掉
  docsSuppressUntil = Date.now() + 1500;
  invoke('docs_open_outdir', { paths: (docs.outputs || []).map((o) => o.path) }).catch(() => {});
});
docsBack.addEventListener('click', (e) => {
  e.stopPropagation();
  docsBackToHome();
});
docsAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  // 这一批已经清空，再打开应该是首页重新选文件
  docs.stage = 'choose';
  docs.files = [];
  docs.outputs = [];
  docs.mode = null;
  docs.target = null;
  docs.level = 'normal';
  Array.from(docsLevels.children).forEach((c) => {
    c.classList.toggle('active', c.dataset.level === 'normal');
  });
  hideDocsPanel(true);
});
docsClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (docs.running) {
    invoke('docs_cancel').catch(() => {});
  }
  hideDocsPanel(true);
});

// 后端事件：拖入 / 进度 / 完成
try {
  if (!window.__TAURI__ || !window.__TAURI__.event) throw new Error('__TAURI__.event 不存在');
  const ev = window.__TAURI__.event;
  ev.listen('tauri://drag-enter', () => { enterAccept(); });
  ev.listen('tauri://drag-over', () => { enterAccept(); });
  ev.listen('tauri://drag-leave', () => { leaveAccept(); });
  ev.listen('tauri://drag-drop', (e) => {
    // 入队与事件通知由后端（drop_target）完成，这里只结束拖入态。
    // 真有文件落下时保持「检索资料」，交给紧接着弹出的文档气泡继续显示。
    const paths = (e.payload && e.payload.paths) || [];
    leaveAccept(paths.length > 0);
  });
  ev.listen('docs-staged', async () => {
    // 这个事件既用于「拖入文件」也用于「重新打开面板」，只有真的带进来新文件时才重置页面：
    // 否则从菜单/左键再打开时会从完成页被踢回首页。
    const staged = await loadPendingDocs();
    if (!docs.running && staged > 0) {
      if (docs.stage === 'done') {
        // 停在完成页时又拖进来文件：按「回首页」处理，重新选动作
        docs.stage = 'choose';
        docs.mode = null;
        docs.target = null;
        docs.outputs = [];
      } else {
        // 已经选过动作就留在选项页，只把新文件补进列表
        docs.stage = docs.mode ? 'options' : 'choose';
        if (docs.mode !== 'convert') docs.target = null;
      }
    }
    renderDocs();
    if (!docs.open) {
      openDocsPanel();
    } else {
      docsLayout();
    }
  });
  ev.listen('docs-progress', (e) => onDocsProgress(e.payload));
  ev.listen('docs-done', (e) => onDocsDone(e.payload));
} catch (err) {
  console.error('拖拽/文档事件监听注册失败', err);
}

// ===== 人脸比对：两组照片（证件照 / 自拍）跨组一一对应 → Word（每页一对） =====
// 与文档工具同一套气泡范式：选图 → 运行进度 → 完成，全程在球边完成。
// 推理放在随包 Python sidecar（模型首次使用才下载），这里只管交互与进度。

const faceBubble = document.getElementById('faceBubble');
const faceTitle = document.getElementById('faceTitle');
const faceBack = document.getElementById('faceBack');
const faceClose = document.getElementById('faceClose');
const faceGroups = document.getElementById('faceGroups');
const faceListA = document.getElementById('faceListA');
const faceListB = document.getElementById('faceListB');
const faceCountA = document.getElementById('faceCountA');
const faceCountB = document.getElementById('faceCountB');
const facePickA = document.getElementById('facePickA');
const facePickB = document.getElementById('facePickB');
const faceHint = document.getElementById('faceHint');
const faceActions = document.getElementById('faceActions');
const faceStart = document.getElementById('faceStart');
const faceRun = document.getElementById('faceRun');
const faceRunName = document.getElementById('faceRunName');
const faceRunFill = document.getElementById('faceRunFill');
const faceRunLabel = document.getElementById('faceRunLabel');
const faceRunPct = document.getElementById('faceRunPct');
const faceCancel = document.getElementById('faceCancel');
const faceDone = document.getElementById('faceDone');
const faceDoneMsg = document.getElementById('faceDoneMsg');
const faceResults = document.getElementById('faceResults');
const faceOpenDir = document.getElementById('faceOpenDir');
const faceAgain = document.getElementById('faceAgain');

const FACE_W = 380;              // 气泡 340 + 左右各 20，与文档面板同一套边距
const FACE_MAX_H = 508;          // 主窗口 620，扣掉气泡 100px 底部偏移与顶部留白

const face = {
  open: false,
  stage: 'choose',   // choose | running | done
  a: [],             // 第一组（签证照）：[{ path, name, sizeLabel }]
  b: [],             // 第二组（自拍照）
  running: false,
  outputs: [],
  lastPct: 0,
  needModel: false,  // 本地还没缓存模型：面板上提前说明会下载
  pasteTarget: 'a',  // Ctrl+V 粘贴到哪一组：a / b
};

let facePickerOpen = false;      // 系统选图框开着：期间任何点击都不是「点空白收起」
let faceSuppressUntil = 0;       // 资源管理器等独立窗口刚打开，短暂屏蔽外部点击
let faceQuietTimer = 0;

async function faceLayout() {
  clearTimeout(faceBubble._hideTimer);
  faceBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(FACE_MAX_H), Math.max(160, faceBubble.offsetHeight));
  await resizeNow(FACE_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (face.open) bubbleShow(faceBubble);
  });
}

async function refreshFaceModelState() {
  try {
    const info = await invoke('face_status');
    // [ready, cacheRoot]
    face.needModel = !(Array.isArray(info) ? info[0] : info);
  } catch (err) {
    face.needModel = false;
  }
}

async function openFacePanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  // 与文档工具 / 文件查找 / 水印气泡互斥：同一位置只能有一块气泡
  await hideOtherToolBubbles('face');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  face.open = true;
  if (face.stage !== 'done' && face.stage !== 'running') face.stage = 'choose';
  await refreshFaceModelState();
  renderFace();
  await faceLayout();
}

function hideFacePanel(force) {
  if (!face.open) return;
  if (!canHidePanel('face', force)) return;
  face.open = false;
  bubbleHide(faceBubble, true);
  // 任务仍在跑时球上还挂着进度环，收起到 112×112 刚好装得下
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function renderFaceList(el, items, which) {
  el.innerHTML = '';
  if (!items.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('face.groupEmpty');
    el.appendChild(empty);
    return;
  }
  items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';

    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;

    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel;

    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (face.running) return;
      items.splice(idx, 1);
      renderFace();
      faceLayout();
    });

    row.append(name, size, remove);
    el.appendChild(row);
  });
}

function renderFace() {
  const onDonePage = face.stage === 'done';
  const showChoices = face.stage === 'choose';

  renderFaceList(faceListA, face.a, 'a');
  renderFaceList(faceListB, face.b, 'b');
  faceCountA.textContent = String(face.a.length);
  faceCountB.textContent = String(face.b.length);

  faceGroups.classList.toggle('hidden', !showChoices);
  faceHint.classList.toggle('hidden', !showChoices);
  faceActions.classList.toggle('hidden', !showChoices);
  faceRun.classList.toggle('hidden', face.stage !== 'running');
  faceDone.classList.toggle('hidden', !onDonePage);
  faceBack.classList.toggle('hidden', !onDonePage);

  faceStart.disabled = face.running || !face.a.length || !face.b.length;
  faceTitle.textContent = T('face.title');
  Array.from(faceGroups.querySelectorAll('.face-group')).forEach((group) => {
    group.classList.toggle('active', group.dataset.group === face.pasteTarget);
  });

  if (showChoices) {
    if (face.needModel) {
      faceHint.textContent = T('face.hintNeedModel');
    } else if (!face.a.length && !face.b.length) {
      faceHint.textContent = T('face.hintEmpty');
    } else if (!face.a.length || !face.b.length) {
      faceHint.textContent = T('face.hintOneGroup');
    } else {
      faceHint.textContent = T('face.hintReady', { a: face.a.length, b: face.b.length });
    }
  }
}

async function pickFaceGroup(which) {
  face.pasteTarget = which;
  facePickerOpen = true;
  try {
    const picked = await invoke('face_pick_group');
    if (!Array.isArray(picked) || !picked.length) {
      // 取消选择也要保证面板还在
      await hideOtherToolBubbles('face');
      face.open = true;
      renderFace();
      await faceLayout();
      return;
    }
    const list = which === 'a' ? face.a : face.b;
    let added = 0;
    picked.forEach((f) => {
      if (!f || !f.ok) return;                 // 选了非图片：静默忽略
      if (list.some((x) => x.path === f.path)) return;
      list.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('face');
    face.open = true;
    face.stage = 'choose';
    renderFace();
    if (!added && picked.length) {
      faceHint.textContent = T('face.notImage');
    }
    await faceLayout();
  } catch (err) {
    await hideOtherToolBubbles('face');
    face.open = true;
    faceHint.textContent = T('face.pickFailed', { err });
    faceHint.classList.remove('hidden');
    renderFace();
    await faceLayout();
  } finally {
    facePickerOpen = false;
  }
}

// 点击第一组 / 第二组盒子，决定下一次 Ctrl+V 粘贴到哪一组。
Array.from(faceGroups.querySelectorAll('.face-group')).forEach((group) => {
  group.addEventListener('click', () => {
    const which = group.dataset.group === 'b' ? 'b' : 'a';
    if (face.pasteTarget === which) return;
    face.pasteTarget = which;
    renderFace();
  });
});

function armFaceQuiet() {
  clearTimeout(faceQuietTimer);
  // 3s 才切不确定态：每张照片的上报间隔不长，1.2s 会和正常进度来回抖。
  faceQuietTimer = setTimeout(() => {
    if (!face.running) return;
    faceRunFill.classList.add('is-indeterminate');
    faceRunPct.textContent = T('docs.working');
  }, 3000);
}

function disarmFaceQuiet() {
  clearTimeout(faceQuietTimer);
  faceQuietTimer = 0;
  faceRunFill.classList.remove('is-indeterminate');
}

async function startFaceJob() {
  if (face.running || !face.a.length || !face.b.length) return;
  face.running = true;
  face.stage = 'running';
  face.outputs = [];
  faceRunName.textContent = '';
  faceRunLabel.textContent = T('face.runStart');
  faceRunPct.textContent = '0%';
  faceRunFill.style.width = '0%';
  face.lastPct = 0;
  disarmFaceQuiet();
  armFaceQuiet();
  renderFace();
  await faceLayout();
  showRing(0);

  try {
    await invoke('face_start', {
      job: {
        groupA: face.a.map((f) => f.path),
        groupB: face.b.map((f) => f.path),
      },
    });
  } catch (err) {
    face.running = false;
    hideRing();
    onFaceDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onFaceProgress(payload) {
  if (!payload || !face.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 单调守卫：回退的进度不画，避免进度条倒着走
  if (pct < face.lastPct) {
    disarmFaceQuiet();
    armFaceQuiet();
    return;
  }
  face.lastPct = pct;
  disarmFaceQuiet();
  faceRunFill.style.width = `${pct}%`;
  faceRunPct.textContent = `${Math.round(pct)}%`;
  armFaceQuiet();
  if (payload.name) faceRunName.textContent = payload.name;
  if (payload.label) faceRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onFaceDone(payload) {
  const ok = !!(payload && payload.ok);
  face.running = false;
  disarmFaceQuiet();
  hideRing(ok);
  face.outputs = (payload && payload.outputs) || [];
  face.stage = 'done';

  faceDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'face.failed');
  faceDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  faceResults.innerHTML = '';
  face.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';

    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;

    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';

    row.append(name, note);
    faceResults.appendChild(row);
  });
  faceOpenDir.disabled = !ok;

  // 成功：这批照片已经用掉，下一位客户从空列表开始；失败保留列表，方便原地重试
  if (ok) {
    face.a = [];
    face.b = [];
    refreshFaceModelState();
  }

  // 用户中途把气泡收了：只在球边提示一句，不强行弹回面板
  if (!face.open) {
    const pairs = (payload && payload.summary && payload.summary.pairs) || 0;
    showMsg(ok ? T('face.doneToast', { n: pairs }) : T('face.failedToast'), 2600);
    return;
  }
  renderFace();
  faceLayout();
}

facePickA.addEventListener('click', (e) => { e.stopPropagation(); pickFaceGroup('a'); });
facePickB.addEventListener('click', (e) => { e.stopPropagation(); pickFaceGroup('b'); });
faceStart.addEventListener('click', (e) => { e.stopPropagation(); startFaceJob(); });
faceCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('face_cancel').catch(() => {});
  faceRunLabel.textContent = T('face.canceling');
});
faceOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  // 资源管理器是独立窗口，点进去的瞬间别把面板收掉
  faceSuppressUntil = Date.now() + 1500;
  invoke('face_open_outdir', { paths: (face.outputs || []).map((o) => o.path) }).catch(() => {});
});
faceBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (face.running) return;
  face.stage = 'choose';
  face.outputs = [];
  refreshFaceModelState();
  renderFace();
  faceLayout();
});
faceAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  face.stage = 'choose';
  face.a = [];
  face.b = [];
  face.outputs = [];
  hideFacePanel(true);
});
faceClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (face.running) invoke('face_cancel').catch(() => {});
  hideFacePanel(true);
});

try {
  window.__TAURI__.event.listen('face-open', () => { openFacePanel(); });
  window.__TAURI__.event.listen('face-progress', (e) => onFaceProgress(e.payload));
  window.__TAURI__.event.listen('face-done', (e) => onFaceDone(e.payload));
} catch (err) {
  console.error('人脸比对事件监听注册失败', err);
}

// ===== 图片排版：批量图片 → R×C 网格排版 docx =====
const albumBubble = document.getElementById('albumBubble');
const albumTitle = document.getElementById('albumTitle');
const albumBack = document.getElementById('albumBack');
const albumClose = document.getElementById('albumClose');
const albumList = document.getElementById('albumList');
const albumCount = document.getElementById('albumCount');
const albumPick = document.getElementById('albumPick');
const albumOptions = document.getElementById('albumOptions');
const albumGrid = document.getElementById('albumGrid');
const albumGridInfo = document.getElementById('albumGridInfo');
const albumDirH = document.getElementById('albumDirH');
const albumDirV = document.getElementById('albumDirV');
const albumHint = document.getElementById('albumHint');
const albumActions = document.getElementById('albumActions');
const albumStart = document.getElementById('albumStart');
const albumRun = document.getElementById('albumRun');
const albumRunName = document.getElementById('albumRunName');
const albumRunFill = document.getElementById('albumRunFill');
const albumRunLabel = document.getElementById('albumRunLabel');
const albumRunPct = document.getElementById('albumRunPct');
const albumCancel = document.getElementById('albumCancel');
const albumDone = document.getElementById('albumDone');
const albumDoneMsg = document.getElementById('albumDoneMsg');
const albumResults = document.getElementById('albumResults');
const albumOpenDir = document.getElementById('albumOpenDir');
const albumAgain = document.getElementById('albumAgain');

const ALBUM_W = 380;
const ALBUM_MAX_H = 508;
const GRID_MAX = 10;

const album = {
  open: false,
  stage: 'choose', // choose | running | done
  items: [],
  running: false,
  outputs: [],
  cols: 2,
  rows: 2,
  dir: 'horizontal',
  locked: false,
};

let albumPickerOpen = false;
let albumSuppressUntil = 0;
let albumQuietTimer = 0;

async function albumLayout() {
  clearTimeout(albumBubble._hideTimer);
  albumBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(ALBUM_MAX_H), Math.max(160, albumBubble.offsetHeight));
  await resizeNow(ALBUM_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (album.open) bubbleShow(albumBubble);
  });
}

async function openAlbumPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('album');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  album.open = true;
  if (album.stage !== 'done' && album.stage !== 'running') album.stage = 'choose';
  await loadAlbumLayout();
  renderAlbum();
  await albumLayout();
}

function hideAlbumPanel(force) {
  if (!album.open) return;
  if (!canHidePanel('album', force)) return;
  album.open = false;
  bubbleHide(albumBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

async function loadAlbumLayout() {
  try {
    const cfg = await invoke('config_get');
    if (cfg) {
      album.cols = Math.min(GRID_MAX, Math.max(1, Number(cfg.albumCols) || 2));
      album.rows = Math.min(GRID_MAX, Math.max(1, Number(cfg.albumRows) || 2));
      album.dir = cfg.albumDir === 'vertical' ? 'vertical' : 'horizontal';
    }
  } catch (err) {
    /* 沿用默认 */
  }
}

function buildAlbumGrid() {
  albumGrid.innerHTML = '';
  for (let r = 0; r < GRID_MAX; r += 1) {
    for (let c = 0; c < GRID_MAX; c += 1) {
      const cell = document.createElement('button');
      cell.className = 'album-grid-cell';
      cell.dataset.r = String(r);
      cell.dataset.c = String(c);
      cell.addEventListener('mouseenter', () => {
        // 已点击锁定后，hover 不再改变当前行列
        if (album.locked) return;
        paintAlbumGrid(r, c);
      });
      cell.addEventListener('click', () => {
        album.rows = r + 1;
        album.cols = c + 1;
        album.locked = true;
        paintAlbumGrid(album.rows - 1, album.cols - 1);
        renderAlbum();
      });
      albumGrid.appendChild(cell);
    }
  }
  paintAlbumGrid(album.rows - 1, album.cols - 1);
}

function paintAlbumGrid(r, c) {
  Array.from(albumGrid.children).forEach((cell) => {
    const cr = Number(cell.dataset.r);
    const cc = Number(cell.dataset.c);
    cell.classList.toggle('active', cr <= r && cc <= c);
  });
  albumGridInfo.textContent = T('album.gridInfo', { rows: r + 1, cols: c + 1 });
}

function renderAlbumList() {
  albumList.innerHTML = '';
  if (!album.items.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('album.listEmpty');
    albumList.appendChild(empty);
    return;
  }
  album.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel;
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (album.running) return;
      album.items.splice(idx, 1);
      renderAlbum();
      albumLayout();
    });
    row.append(name, size, remove);
    albumList.appendChild(row);
  });
}

function renderAlbum() {
  const onDone = album.stage === 'done';
  const showChoose = album.stage === 'choose';
  renderAlbumList();
  albumCount.textContent = String(album.items.length);

  albumOptions.classList.toggle('hidden', !showChoose);
  albumHint.classList.toggle('hidden', !showChoose);
  albumActions.classList.toggle('hidden', !showChoose);
  albumRun.classList.toggle('hidden', album.stage !== 'running');
  albumDone.classList.toggle('hidden', !onDone);
  albumBack.classList.toggle('hidden', !onDone);

  albumDirH.classList.toggle('active', album.dir === 'horizontal');
  albumDirV.classList.toggle('active', album.dir === 'vertical');
  albumStart.disabled = album.running || !album.items.length;

  if (showChoose) {
    if (!album.items.length) {
      albumHint.textContent = T('album.hintEmpty');
    } else {
      albumHint.textContent = T('album.hintReady', {
        n: album.items.length,
        rows: album.rows,
        cols: album.cols,
      });
    }
  }
}

async function pickAlbum() {
  albumPickerOpen = true;
  try {
    const picked = await invoke('album_pick');
    if (!Array.isArray(picked) || !picked.length) {
      await hideOtherToolBubbles('album');
      album.open = true;
      renderAlbum();
      await albumLayout();
      return;
    }
    let added = 0;
    picked.forEach((f) => {
      if (!f || !f.ok) return;
      if (album.items.some((x) => x.path === f.path)) return;
      album.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('album');
    album.open = true;
    album.stage = 'choose';
    renderAlbum();
    if (!added && picked.length) albumHint.textContent = T('album.notImage');
    await albumLayout();
  } catch (err) {
    await hideOtherToolBubbles('album');
    album.open = true;
    albumHint.textContent = T('album.pickFailed', { err });
    albumHint.classList.remove('hidden');
    renderAlbum();
    await albumLayout();
  } finally {
    albumPickerOpen = false;
  }
}

function armAlbumQuiet() {
  clearTimeout(albumQuietTimer);
  albumQuietTimer = setTimeout(() => {
    if (!album.running) return;
    albumRunFill.classList.add('is-indeterminate');
    albumRunPct.textContent = T('docs.working');
  }, 1200);
}

function disarmAlbumQuiet() {
  clearTimeout(albumQuietTimer);
  albumQuietTimer = 0;
  albumRunFill.classList.remove('is-indeterminate');
}

async function startAlbum() {
  if (album.running || !album.items.length) return;
  // 记忆本次布局，下次打开沿用
  try {
    await invoke('config_set', {
      newCfg: {
        albumCols: album.cols,
        albumRows: album.rows,
        albumDir: album.dir,
      },
    });
  } catch (e) {
    /* 布局记忆失败不影响排版 */
  }
  album.running = true;
  album.stage = 'running';
  album.outputs = [];
  albumRunName.textContent = '';
  albumRunLabel.textContent = T('album.runStart');
  albumRunPct.textContent = '0%';
  albumRunFill.style.width = '0%';
  disarmAlbumQuiet();
  armAlbumQuiet();
  renderAlbum();
  await albumLayout();
  showRing(0);

  try {
    await invoke('album_start', {
      job: {
        paths: album.items.map((f) => f.path),
        cols: album.cols,
        rows: album.rows,
        direction: album.dir,
      },
    });
  } catch (err) {
    album.running = false;
    hideRing();
    onAlbumDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onAlbumProgress(payload) {
  if (!payload || !album.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  disarmAlbumQuiet();
  albumRunFill.style.width = `${pct}%`;
  albumRunPct.textContent = `${Math.round(pct)}%`;
  armAlbumQuiet();
  if (payload.name) albumRunName.textContent = payload.name;
  if (payload.label) albumRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onAlbumDone(payload) {
  const ok = !!(payload && payload.ok);
  album.running = false;
  disarmAlbumQuiet();
  hideRing(ok);
  album.outputs = (payload && payload.outputs) || [];
  album.stage = 'done';

  albumDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'album.failed');
  albumDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  albumResults.innerHTML = '';
  album.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    albumResults.appendChild(row);
  });
  albumOpenDir.disabled = !ok;

  if (ok) album.items = [];

  if (!album.open) {
    showMsg(ok ? T('album.doneToast') : T('album.failedToast'), 2600);
    return;
  }
  renderAlbum();
  albumLayout();
}

albumPick.addEventListener('click', (e) => { e.stopPropagation(); pickAlbum(); });
albumStart.addEventListener('click', (e) => { e.stopPropagation(); startAlbum(); });
albumCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('album_cancel').catch(() => {});
  albumRunLabel.textContent = T('album.canceling');
});
albumOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  albumSuppressUntil = Date.now() + 1500;
  invoke('album_open_outdir', { paths: album.outputs.map((o) => o.path) }).catch(() => {});
});
albumBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (album.running) return;
  album.stage = 'choose';
  album.outputs = [];
  renderAlbum();
  albumLayout();
});
albumAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  album.stage = 'choose';
  album.items = [];
  album.outputs = [];
  hideAlbumPanel(true);
});
albumClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (album.running) invoke('album_cancel').catch(() => {});
  hideAlbumPanel(true);
});
albumDirH.addEventListener('click', (e) => {
  e.stopPropagation();
  album.dir = 'horizontal';
  renderAlbum();
});
albumDirV.addEventListener('click', (e) => {
  e.stopPropagation();
  album.dir = 'vertical';
  renderAlbum();
});

buildAlbumGrid();

try {
  window.__TAURI__.event.listen('album-open', () => openAlbumPanel());
  window.__TAURI__.event.listen('album-progress', (e) => onAlbumProgress(e.payload));
  window.__TAURI__.event.listen('album-done', (e) => onAlbumDone(e.payload));
} catch (err) {
  console.error('图片排版事件监听注册失败', err);
}

// ===== 证件信息提取：图片 / PDF / Word → 本机 OCR → Excel =====
const idcardBubble = document.getElementById('idcardBubble');
const idcardBack = document.getElementById('idcardBack');
const idcardClose = document.getElementById('idcardClose');
const idcardList = document.getElementById('idcardList');
const idcardCount = document.getElementById('idcardCount');
const idcardPick = document.getElementById('idcardPick');
const idcardHint = document.getElementById('idcardHint');
const idcardActions = document.getElementById('idcardActions');
const idcardStart = document.getElementById('idcardStart');
const idcardRun = document.getElementById('idcardRun');
const idcardRunName = document.getElementById('idcardRunName');
const idcardRunFill = document.getElementById('idcardRunFill');
const idcardRunLabel = document.getElementById('idcardRunLabel');
const idcardRunPct = document.getElementById('idcardRunPct');
const idcardCancel = document.getElementById('idcardCancel');
const idcardDone = document.getElementById('idcardDone');
const idcardDoneMsg = document.getElementById('idcardDoneMsg');
const idcardResults = document.getElementById('idcardResults');
const idcardOpenDir = document.getElementById('idcardOpenDir');
const idcardAgain = document.getElementById('idcardAgain');

const IDCARD_W = 380;
const IDCARD_MAX_H = 508;

const idcard = {
  open: false,
  running: false,
  stage: 'choose',
  items: [],
  outputs: [],
  lastPct: 0,
};
let idcardPickerOpen = false;
let idcardSuppressUntil = 0;
let idcardQuietTimer = 0;

async function idcardLayout() {
  clearTimeout(idcardBubble._hideTimer);
  idcardBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(IDCARD_MAX_H), Math.max(160, idcardBubble.offsetHeight));
  await resizeNow(IDCARD_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (idcard.open) bubbleShow(idcardBubble);
  });
}

async function openIdcardPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('idcard');
  if (seq !== toolOpenSeq) return;
  idcard.open = true;
  if (idcard.stage !== 'done' && idcard.stage !== 'running') idcard.stage = 'choose';
  renderIdcard();
  await idcardLayout();
}

function hideIdcardPanel(force) {
  if (!idcard.open) return;
  if (!canHidePanel('idcard', force)) return;
  idcard.open = false;
  bubbleHide(idcardBubble, true);
}

function renderIdcardList() {
  idcardList.innerHTML = '';
  if (!idcard.items.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('idcard.listEmpty');
    idcardList.appendChild(empty);
    return;
  }
  idcard.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel || '';
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (idcard.running) return;
      idcard.items.splice(idx, 1);
      renderIdcard();
      idcardLayout();
    });
    row.append(name, size, remove);
    idcardList.appendChild(row);
  });
}

function renderIdcard() {
  const onDone = idcard.stage === 'done';
  const showChoose = idcard.stage === 'choose';
  renderIdcardList();
  idcardCount.textContent = String(idcard.items.length);
  idcardActions.classList.toggle('hidden', !showChoose);
  idcardHint.classList.toggle('hidden', !showChoose);
  idcardRun.classList.toggle('hidden', idcard.stage !== 'running');
  idcardDone.classList.toggle('hidden', !onDone);
  idcardBack.classList.toggle('hidden', !onDone);
  idcardStart.disabled = idcard.running || !idcard.items.length;

  if (showChoose) {
    if (!idcard.items.length) {
      idcardHint.textContent = T('idcard.hintEmpty');
    } else {
      idcardHint.textContent = T('idcard.hintReady', { n: idcard.items.length });
    }
  }
}

async function pickIdcard() {
  idcardPickerOpen = true;
  try {
    const picked = await invoke('id_pick');
    let added = 0;
    picked.forEach((f) => {
      if (!f.ok) return;
      if (idcard.items.some((x) => x.path === f.path)) return;
      idcard.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('idcard');
    idcard.open = true;
    idcard.stage = 'choose';
    renderIdcard();
    if (!added && picked.length) idcardHint.textContent = T('idcard.notSupported');
    await idcardLayout();
  } catch (err) {
    await hideOtherToolBubbles('idcard');
    idcard.open = true;
    idcardHint.textContent = T('idcard.pickFailed', { err });
    idcardHint.classList.remove('hidden');
    renderIdcard();
    await idcardLayout();
  } finally {
    idcardPickerOpen = false;
  }
}

function armIdcardQuiet() {
  clearTimeout(idcardQuietTimer);
  // 3s 才切成不确定态：sidecar 现在按页/按文本框上报（约 100ms 一次），
  // 只有真的断流（比如大 PDF 在渲染某一页）才需要「正在处理」兜底，
  // 1200ms 会和正常进度之间来回抖。
  idcardQuietTimer = setTimeout(() => {
    if (!idcard.running) return;
    idcardRunFill.classList.add('is-indeterminate');
    idcardRunPct.textContent = T('docs.working');
  }, 3000);
}

function disarmIdcardQuiet() {
  clearTimeout(idcardQuietTimer);
  idcardQuietTimer = 0;
  idcardRunFill.classList.remove('is-indeterminate');
}

async function startIdcard() {
  if (idcard.running || !idcard.items.length) return;
  idcard.running = true;
  idcard.stage = 'running';
  idcard.outputs = [];
  idcardRunName.textContent = '';
  idcardRunLabel.textContent = T('idcard.runStart');
  idcardRunPct.textContent = '0%';
  idcardRunFill.style.width = '0%';
  idcard.lastPct = 0;
  disarmIdcardQuiet();
  armIdcardQuiet();
  renderIdcard();
  await idcardLayout();
  showRing(0);

  try {
    await invoke('id_start', {
      job: { files: idcard.items.map((f) => f.path) },
    });
  } catch (err) {
    idcard.running = false;
    hideRing();
    onIdcardDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onIdcardProgress(payload) {
  if (!payload || !idcard.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 单调守卫：sidecar 的进度是按单元重算的，异常时可能回退；回退不画，
  // 否则进度条会倒着走。
  if (pct < idcard.lastPct) {
    disarmIdcardQuiet();
    armIdcardQuiet();
    return;
  }
  idcard.lastPct = pct;
  disarmIdcardQuiet();
  idcardRunFill.style.width = `${pct}%`;
  idcardRunPct.textContent = `${Math.round(pct)}%`;
  armIdcardQuiet();
  if (payload.name) idcardRunName.textContent = payload.name;
  if (payload.label) idcardRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onIdcardDone(payload) {
  const ok = !!(payload && payload.ok);
  idcard.running = false;
  disarmIdcardQuiet();
  hideRing(ok);
  idcard.outputs = (payload && payload.outputs) || [];
  idcard.stage = 'done';

  idcardDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'idcard.failed');
  idcardDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  idcardResults.innerHTML = '';
  idcard.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    idcardResults.appendChild(row);
  });
  idcardOpenDir.disabled = !ok;

  if (ok) idcard.items = [];

  if (!idcard.open) {
    showMsg(ok ? T('idcard.doneToast') : T('idcard.failedToast'), 2600);
    return;
  }
  renderIdcard();
  idcardLayout();
}

idcardPick.addEventListener('click', (e) => { e.stopPropagation(); pickIdcard(); });
idcardStart.addEventListener('click', (e) => { e.stopPropagation(); startIdcard(); });
idcardCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('id_cancel').catch(() => {});
  idcardRunLabel.textContent = T('idcard.canceling');
});
idcardOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  idcardSuppressUntil = Date.now() + 1500;
  invoke('id_open_outdir', { paths: idcard.outputs.map((o) => o.path) }).catch(() => {});
});
idcardBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (idcard.running) return;
  idcard.stage = 'choose';
  idcard.outputs = [];
  renderIdcard();
  idcardLayout();
});
idcardAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  idcard.stage = 'choose';
  idcard.items = [];
  idcard.outputs = [];
  hideIdcardPanel(true);
});
idcardClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (idcard.running) invoke('id_cancel').catch(() => {});
  hideIdcardPanel(true);
});

try {
  window.__TAURI__.event.listen('idcard-open', () => openIdcardPanel());
  window.__TAURI__.event.listen('idcard-progress', (e) => onIdcardProgress(e.payload));
  window.__TAURI__.event.listen('idcard-done', (e) => onIdcardDone(e.payload));
} catch (err) {
  console.error('证件信息提取事件监听注册失败', err);
}

// ===== 铁路订车单信息提取：行程信息提示 PDF/图片 → 本机 OCR → 按旅客透视的座位表 =====
const railBubble = document.getElementById('railBubble');
const railBack = document.getElementById('railBack');
const railClose = document.getElementById('railClose');
const railList = document.getElementById('railList');
const railCount = document.getElementById('railCount');
const railPick = document.getElementById('railPick');
const railHint = document.getElementById('railHint');
const railActions = document.getElementById('railActions');
const railStart = document.getElementById('railStart');
const railRun = document.getElementById('railRun');
const railRunName = document.getElementById('railRunName');
const railRunFill = document.getElementById('railRunFill');
const railRunLabel = document.getElementById('railRunLabel');
const railRunPct = document.getElementById('railRunPct');
const railCancel = document.getElementById('railCancel');
const railDone = document.getElementById('railDone');
const railDoneMsg = document.getElementById('railDoneMsg');
const railResults = document.getElementById('railResults');
const railOpenDir = document.getElementById('railOpenDir');
const railAgain = document.getElementById('railAgain');

const RAIL_W = 380;
const RAIL_MAX_H = 508;

const rail = {
  open: false,
  running: false,
  stage: 'choose',
  items: [],
  outputs: [],
  lastPct: 0,
};
let railPickerOpen = false;
let railSuppressUntil = 0;
let railQuietTimer = 0;

async function railLayout() {
  clearTimeout(railBubble._hideTimer);
  railBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(RAIL_MAX_H), Math.max(160, railBubble.offsetHeight));
  await resizeNow(RAIL_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (rail.open) bubbleShow(railBubble);
  });
}

async function openRailPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('rail');
  if (seq !== toolOpenSeq) return;
  rail.open = true;
  if (rail.stage !== 'done' && rail.stage !== 'running') rail.stage = 'choose';
  renderRail();
  await railLayout();
}

function hideRailPanel(force) {
  if (!rail.open) return;
  if (!canHidePanel('rail', force)) return;
  rail.open = false;
  bubbleHide(railBubble, true);
}

function renderRailList() {
  railList.innerHTML = '';
  if (!rail.items.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('rail.listEmpty');
    railList.appendChild(empty);
    return;
  }
  rail.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel || '';
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (rail.running) return;
      rail.items.splice(idx, 1);
      renderRail();
      railLayout();
    });
    row.append(name, size, remove);
    railList.appendChild(row);
  });
}

function renderRail() {
  const onDone = rail.stage === 'done';
  const showChoose = rail.stage === 'choose';
  renderRailList();
  railCount.textContent = String(rail.items.length);
  railActions.classList.toggle('hidden', !showChoose);
  railHint.classList.toggle('hidden', !showChoose);
  railRun.classList.toggle('hidden', rail.stage !== 'running');
  railDone.classList.toggle('hidden', !onDone);
  railBack.classList.toggle('hidden', !onDone);
  railStart.disabled = rail.running || !rail.items.length;

  if (showChoose) {
    if (!rail.items.length) {
      railHint.textContent = T('rail.hintEmpty');
    } else {
      railHint.textContent = T('rail.hintReady', { n: rail.items.length });
    }
  }
}

async function pickRail() {
  railPickerOpen = true;
  try {
    const picked = await invoke('rail_pick');
    let added = 0;
    picked.forEach((f) => {
      if (!f.ok) return;
      if (rail.items.some((x) => x.path === f.path)) return;
      rail.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('rail');
    rail.open = true;
    rail.stage = 'choose';
    renderRail();
    if (!added && picked.length) railHint.textContent = T('rail.notSupported');
    await railLayout();
  } catch (err) {
    await hideOtherToolBubbles('rail');
    rail.open = true;
    railHint.textContent = T('rail.pickFailed', { err });
    railHint.classList.remove('hidden');
    renderRail();
    await railLayout();
  } finally {
    railPickerOpen = false;
  }
}

function armRailQuiet() {
  clearTimeout(railQuietTimer);
  // 整份 6 页约 30s，单张票 0.5s；3s 没进度才切成不确定态，免得正常识别来回抖。
  railQuietTimer = setTimeout(() => {
    if (!rail.running) return;
    railRunFill.classList.add('is-indeterminate');
    railRunPct.textContent = T('docs.working');
  }, 3000);
}

function disarmRailQuiet() {
  clearTimeout(railQuietTimer);
  railQuietTimer = 0;
  railRunFill.classList.remove('is-indeterminate');
}

async function startRail() {
  if (rail.running || !rail.items.length) return;
  rail.running = true;
  rail.stage = 'running';
  rail.outputs = [];
  railRunName.textContent = '';
  railRunLabel.textContent = T('rail.runStart');
  railRunPct.textContent = '0%';
  railRunFill.style.width = '0%';
  rail.lastPct = 0;
  disarmRailQuiet();
  armRailQuiet();
  renderRail();
  await railLayout();
  showRing(0);

  try {
    await invoke('rail_start', {
      job: { files: rail.items.map((f) => f.path) },
    });
  } catch (err) {
    rail.running = false;
    hideRing();
    onRailDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onRailProgress(payload) {
  if (!payload || !rail.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 单调守卫：进度按单元重算，异常时会回退，回退不画。
  if (pct < rail.lastPct) {
    disarmRailQuiet();
    armRailQuiet();
    return;
  }
  rail.lastPct = pct;
  disarmRailQuiet();
  railRunFill.style.width = `${pct}%`;
  railRunPct.textContent = `${Math.round(pct)}%`;
  armRailQuiet();
  if (payload.name) railRunName.textContent = payload.name;
  if (payload.label) railRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onRailDone(payload) {
  const ok = !!(payload && payload.ok);
  rail.running = false;
  disarmRailQuiet();
  hideRing(ok);
  rail.outputs = (payload && payload.outputs) || [];
  rail.stage = 'done';

  railDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'rail.failed');
  railDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  railResults.innerHTML = '';
  rail.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    railResults.appendChild(row);
  });
  railOpenDir.disabled = !ok;

  if (ok) rail.items = [];

  if (!rail.open) {
    showMsg(ok ? T('rail.doneToast') : T('rail.failedToast'), 2600);
    return;
  }
  renderRail();
  railLayout();
}

railPick.addEventListener('click', (e) => { e.stopPropagation(); pickRail(); });
railStart.addEventListener('click', (e) => { e.stopPropagation(); startRail(); });
railCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('rail_cancel').catch(() => {});
  railRunLabel.textContent = T('rail.canceling');
});
railOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  railSuppressUntil = Date.now() + 1500;
  invoke('rail_open_outdir', { paths: rail.outputs.map((o) => o.path) }).catch(() => {});
});
railBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (rail.running) return;
  rail.stage = 'choose';
  rail.outputs = [];
  renderRail();
  railLayout();
});
railAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  rail.stage = 'choose';
  rail.items = [];
  rail.outputs = [];
  hideRailPanel(true);
});
railClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (rail.running) invoke('rail_cancel').catch(() => {});
  hideRailPanel(true);
});

try {
  window.__TAURI__.event.listen('rail-open', () => openRailPanel());
  window.__TAURI__.event.listen('rail-progress', (e) => onRailProgress(e.payload));
  window.__TAURI__.event.listen('rail-done', (e) => onRailDone(e.payload));
} catch (err) {
  console.error('铁路订车单信息提取事件监听注册失败', err);
}

// ===== 文档日期格式调整（业务工具）：doc / docx / xls / xlsx → 统一日期写法 =====
// 后端只改日期文字与日期单元格的显示格式，其它内容原样保留。
// 这个入口属于「业务工具」，与「日常工具 → 文档工具」的转换 / 压缩互不相干。
const ddBubble = document.getElementById('ddBubble');
const ddBack = document.getElementById('ddBack');
const ddClose = document.getElementById('ddClose');
const ddList = document.getElementById('ddList');
const ddFormats = document.getElementById('ddFormats');
const ddHint = document.getElementById('ddHint');
const ddActions = document.getElementById('ddActions');
const ddPick = document.getElementById('ddPick');
const ddStart = document.getElementById('ddStart');
const ddRun = document.getElementById('ddRun');
const ddRunName = document.getElementById('ddRunName');
const ddRunFill = document.getElementById('ddRunFill');
const ddRunLabel = document.getElementById('ddRunLabel');
const ddRunPct = document.getElementById('ddRunPct');
const ddCancel = document.getElementById('ddCancel');
const ddDone = document.getElementById('ddDone');
const ddDoneMsg = document.getElementById('ddDoneMsg');
const ddResults = document.getElementById('ddResults');
const ddOpenDir = document.getElementById('ddOpenDir');
const ddAgain = document.getElementById('ddAgain');

// 气泡宽 320（.docs-bubble）+ 球右边距 22 + 边距，和文档工具保持同一套窗口尺寸
const DD_W = 360;
const DD_MAX_H = 520;

// 可选写法：id 原样传给后端（后端只认这五个），sample 直接当芯片文案
const DD_FORMATS = [
  { id: 'yyyy-MM-dd', sample: '2024-01-05' },
  { id: 'yyyy/MM/dd', sample: '2024/01/05' },
  { id: 'yyyy.MM.dd', sample: '2024.01.05' },
  { id: 'yyyy年M月d日', sample: '2024年1月5日' },
  { id: 'yyyy年MM月dd日', sample: '2024年01月05日' },
];

const dd = {
  open: false,
  running: false,
  stage: 'choose',   // choose | running | done
  items: [],
  outputs: [],
  fmt: 'yyyy-MM-dd',
  lastPct: 0,
};
let ddPickerOpen = false;
let ddSuppressUntil = 0;

async function ddLayout() {
  clearTimeout(ddBubble._hideTimer);
  ddBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(DD_MAX_H), Math.max(160, ddBubble.offsetHeight));
  await resizeNow(DD_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => { if (dd.open) bubbleShow(ddBubble); });
}

async function openDdPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('dd');
  if (seq !== toolOpenSeq) return;
  dd.open = true;
  // 完成页 / 进度页再打开时保持原页面，只有首页才重置
  if (dd.stage !== 'done' && dd.stage !== 'running') dd.stage = 'choose';
  renderDd();
  await ddLayout();
}

function hideDdPanel(force) {
  if (!dd.open) return;
  if (!canHidePanel('dd', force)) return;
  dd.open = false;
  bubbleHide(ddBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
  // 跑任务时球上还留着进度环，等结束再让球回到空闲状态
  if (!dd.running) resetIdleTimer();
}

function renderDdFormats() {
  if (!ddFormats.childElementCount) {
    DD_FORMATS.forEach((f) => {
      const chip = document.createElement('button');
      chip.className = 'chip';
      chip.dataset.fmt = f.id;
      chip.textContent = f.sample;
      chip.addEventListener('click', (e) => {
        e.stopPropagation();
        if (dd.running) return;
        dd.fmt = f.id;
        renderDd();
        ddLayout();
      });
      ddFormats.appendChild(chip);
    });
  }
  Array.from(ddFormats.children).forEach((c) => {
    c.classList.toggle('active', c.dataset.fmt === dd.fmt);
  });
}

function renderDdList() {
  ddList.innerHTML = '';
  if (!dd.items.length) {
    const empty = document.createElement('div');
    empty.className = 'docs-empty';
    empty.textContent = T('dd.listEmpty');
    ddList.appendChild(empty);
    return;
  }
  dd.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel || '';
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (dd.running) return;
      dd.items.splice(idx, 1);
      renderDd();
      ddLayout();
    });
    row.append(name, size, remove);
    ddList.appendChild(row);
  });
}

function renderDd() {
  const showChoose = dd.stage === 'choose';
  const onDone = dd.stage === 'done';
  renderDdList();
  ddFormats.classList.toggle('hidden', !showChoose);
  ddHint.classList.toggle('hidden', !showChoose);
  ddActions.classList.toggle('hidden', !showChoose);
  ddRun.classList.toggle('hidden', dd.stage !== 'running');
  ddDone.classList.toggle('hidden', !onDone);
  ddBack.classList.toggle('hidden', !onDone);
  ddPick.textContent = dd.items.length ? T('dd.pickMore') : T('dd.pick');
  ddStart.disabled = dd.running || !dd.items.length;

  if (showChoose) {
    renderDdFormats();
    ddHint.textContent = dd.items.length
      ? T('dd.hintReady', { n: dd.items.length, fmt: dd.fmt })
      : T('dd.hintEmpty');
  }
}

async function pickDd() {
  ddPickerOpen = true;
  try {
    const picked = await invoke('docdate_pick');
    const list = Array.isArray(picked) ? picked : [];
    let added = 0;
    let rejected = null;
    list.forEach((f) => {
      if (!f.ok) {
        if (!rejected) rejected = f;
        return;
      }
      if (dd.items.some((x) => x.path === f.path)) return;
      dd.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('dd');
    dd.open = true;
    dd.stage = 'choose';
    renderDd();
    if (!added && rejected) {
      ddHint.textContent = T('dd.unsupported', { name: rejected.name, reason: rejected.reason });
      ddHint.classList.remove('hidden');
    }
    await ddLayout();
  } catch (err) {
    await hideOtherToolBubbles('dd');
    dd.open = true;
    dd.stage = 'choose';
    renderDd();
    ddHint.textContent = T('dd.pickFailed', { err: String(err) });
    ddHint.classList.remove('hidden');
    await ddLayout();
  } finally {
    ddPickerOpen = false;
  }
}

async function startDd() {
  if (dd.running || !dd.items.length) return;
  dd.running = true;
  dd.stage = 'running';
  dd.outputs = [];
  ddRunName.textContent = dd.items[0] ? dd.items[0].name : '';
  ddRunLabel.textContent = T('dd.runStart');
  ddRunPct.textContent = '0%';
  ddRunFill.style.width = '0%';
  dd.lastPct = 0;
  renderDd();
  await ddLayout();
  showRing(0);

  try {
    await invoke('docdate_start', {
      files: dd.items.map((f) => f.path),
      format: dd.fmt,
    });
  } catch (err) {
    dd.running = false;
    hideRing();
    onDdDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onDdProgress(payload) {
  if (!payload || !dd.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 进度按「第几个文件 + 文件内百分比」重算，个别环节会回退，回退不画
  if (pct < dd.lastPct) return;
  dd.lastPct = pct;
  ddRunFill.style.width = `${pct}%`;
  ddRunPct.textContent = `${Math.round(pct)}%`;
  if (payload.name) ddRunName.textContent = payload.name;
  if (payload.label) ddRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onDdDone(payload) {
  const ok = !!(payload && payload.ok);
  dd.running = false;
  hideRing(ok);
  dd.outputs = (payload && payload.outputs) || [];
  dd.stage = 'done';

  ddDoneMsg.textContent = (payload && payload.message) || T(ok ? 'dd.success' : 'dd.failed');
  ddDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  ddResults.innerHTML = '';
  dd.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    ddResults.appendChild(row);
  });
  ddOpenDir.disabled = !ok;

  if (ok) dd.items = [];

  if (!dd.open) {
    showMsg(ok ? T('dd.doneToast') : T('dd.failedToast'), 2600);
    return;
  }
  renderDd();
  ddLayout();
}

ddPick.addEventListener('click', (e) => { e.stopPropagation(); pickDd(); });
ddStart.addEventListener('click', (e) => { e.stopPropagation(); startDd(); });
ddCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('docdate_cancel').catch(() => {});
  ddRunLabel.textContent = T('dd.canceling');
});
ddOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  ddSuppressUntil = Date.now() + 1500;
  invoke('docdate_open_outdir', { paths: dd.outputs.map((o) => o.path) }).catch(() => {});
});
ddBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (dd.running) return;
  dd.stage = 'choose';
  dd.outputs = [];
  renderDd();
  ddLayout();
});
ddAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  dd.stage = 'choose';
  dd.items = [];
  dd.outputs = [];
  hideDdPanel(true);
});
ddClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (dd.running) invoke('docdate_cancel').catch(() => {});
  hideDdPanel(true);
});

try {
  window.__TAURI__.event.listen('docdate-open', () => openDdPanel());
  window.__TAURI__.event.listen('docdate-progress', (e) => onDdProgress(e.payload));
  window.__TAURI__.event.listen('docdate-done', (e) => onDdDone(e.payload));
} catch (err) {
  console.error('文档日期格式调整事件监听注册失败', err);
}

// ===== 寸照压缩转换（业务工具）：照片 → 指定格式 + 指定体积上限 =====
// 和「日常工具 → 文档工具」里的图片压缩不是一回事：那边按档位估体积，
// 这边是硬上限——报名、政务、考试系统上传照片常常卡死「不超过 80KB 且必须是 jpg」。
// 后端做法是固定尺寸二分质量，质量到底还超就按体积反推缩小尺寸，直到落进上限。
const ipBubble = document.getElementById('ipBubble');
const ipBack = document.getElementById('ipBack');
const ipClose = document.getElementById('ipClose');
const ipList = document.getElementById('ipList');
const ipFormats = document.getElementById('ipFormats');
const ipSizes = document.getElementById('ipSizes');
const ipHint = document.getElementById('ipHint');
const ipActions = document.getElementById('ipActions');
const ipPick = document.getElementById('ipPick');
const ipStart = document.getElementById('ipStart');
const ipRun = document.getElementById('ipRun');
const ipRunName = document.getElementById('ipRunName');
const ipRunFill = document.getElementById('ipRunFill');
const ipRunLabel = document.getElementById('ipRunLabel');
const ipRunPct = document.getElementById('ipRunPct');
const ipCancel = document.getElementById('ipCancel');
const ipDone = document.getElementById('ipDone');
const ipDoneMsg = document.getElementById('ipDoneMsg');
const ipResults = document.getElementById('ipResults');
const ipOpenDir = document.getElementById('ipOpenDir');
const ipAgain = document.getElementById('ipAgain');

// 气泡宽 320（.docs-bubble）+ 球右边距 22 + 边距，和其它业务工具保持同一套窗口尺寸
const IP_W = 360;
const IP_MAX_H = 520;

// 输出格式：默认 JPEG（报名系统最常要的就是它），其余按常用顺序
const IP_FORMATS = ['jpeg', 'png', 'webp', 'bmp'];
const IP_FORMAT_LABELS = { jpeg: 'JPEG', png: 'PNG', webp: 'WEBP', bmp: 'BMP' };
const IP_DEFAULT_FORMAT = 'jpeg';
// 体积上限（KB）：默认 80K，最高到 2M
const IP_SIZES = [20, 40, 80, 100, 200, 500, 1024, 2048];
const IP_DEFAULT_KB = 80;

// 格式芯片文案
function ipFormatLabel(fmt) {
  return IP_FORMAT_LABELS[fmt] || String(fmt).toUpperCase();
}

// 体积芯片文案：1024 以上按 M 显示
function ipSizeLabel(kb) {
  return kb >= 1024 ? `${Math.round(kb / 1024)}M` : `${kb}K`;
}

const ip = {
  open: false,
  running: false,
  stage: 'choose',   // choose | running | done
  items: [],
  outputs: [],
  fmt: IP_DEFAULT_FORMAT,
  maxKb: IP_DEFAULT_KB,
  lastPct: 0,
};
let ipPickerOpen = false;
let ipSuppressUntil = 0;

async function ipLayout() {
  clearTimeout(ipBubble._hideTimer);
  ipBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(IP_MAX_H), Math.max(160, ipBubble.offsetHeight));
  await resizeNow(IP_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => { if (ip.open) bubbleShow(ipBubble); });
}

async function openIpPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('ip');
  if (seq !== toolOpenSeq) return;
  ip.open = true;
  // 完成页 / 进度页再打开时保持原页面，只有首页才重置
  if (ip.stage !== 'done' && ip.stage !== 'running') ip.stage = 'choose';
  renderIp();
  await ipLayout();
}

function hideIpPanel(force) {
  if (!ip.open) return;
  if (!canHidePanel('ip', force)) return;
  ip.open = false;
  bubbleHide(ipBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
  if (!ip.running) resetIdleTimer();
}

function renderIpFormats() {
  if (!ipFormats.childElementCount) {
    IP_FORMATS.forEach((f) => {
      const chip = document.createElement('button');
      chip.className = 'chip';
      chip.dataset.fmt = f;
      chip.textContent = ipFormatLabel(f);
      chip.addEventListener('click', (e) => {
        e.stopPropagation();
        if (ip.running) return;
        ip.fmt = f;
        renderIp();
        ipLayout();
      });
      ipFormats.appendChild(chip);
    });
  }
  Array.from(ipFormats.children).forEach((c) => {
    c.classList.toggle('active', c.dataset.fmt === ip.fmt);
  });
}

function renderIpSizes() {
  if (!ipSizes.childElementCount) {
    IP_SIZES.forEach((kb) => {
      const chip = document.createElement('button');
      chip.className = 'chip';
      chip.dataset.kb = String(kb);
      chip.textContent = ipSizeLabel(kb);
      chip.addEventListener('click', (e) => {
        e.stopPropagation();
        if (ip.running) return;
        ip.maxKb = kb;
        renderIp();
        ipLayout();
      });
      ipSizes.appendChild(chip);
    });
  }
  Array.from(ipSizes.children).forEach((c) => {
    c.classList.toggle('active', Number(c.dataset.kb) === ip.maxKb);
  });
}

function renderIpList() {
  ipList.innerHTML = '';
  if (!ip.items.length) {
    const empty = document.createElement('div');
    empty.className = 'docs-empty';
    empty.textContent = T('ip.listEmpty');
    ipList.appendChild(empty);
    return;
  }
  ip.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel || '';
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (ip.running) return;
      ip.items.splice(idx, 1);
      renderIp();
      ipLayout();
    });
    row.append(name, size, remove);
    ipList.appendChild(row);
  });
}

function renderIp() {
  const showChoose = ip.stage === 'choose';
  const onDone = ip.stage === 'done';
  renderIpList();
  ipFormats.classList.toggle('hidden', !showChoose);
  ipSizes.classList.toggle('hidden', !showChoose);
  ipHint.classList.toggle('hidden', !showChoose);
  ipActions.classList.toggle('hidden', !showChoose);
  ipRun.classList.toggle('hidden', ip.stage !== 'running');
  ipDone.classList.toggle('hidden', !onDone);
  ipBack.classList.toggle('hidden', !onDone);
  ipPick.textContent = ip.items.length ? T('ip.pickMore') : T('ip.pick');
  ipStart.disabled = ip.running || !ip.items.length;

  if (showChoose) {
    renderIpFormats();
    renderIpSizes();
    ipHint.textContent = ip.items.length
      ? T('ip.hintReady', { n: ip.items.length, fmt: ipFormatLabel(ip.fmt), kb: ipSizeLabel(ip.maxKb) })
      : T('ip.hintEmpty');
  }
}

async function pickIp() {
  ipPickerOpen = true;
  try {
    const picked = await invoke('idphoto_pick');
    const list = Array.isArray(picked) ? picked : [];
    let added = 0;
    let rejected = null;
    list.forEach((f) => {
      if (!f.ok) {
        if (!rejected) rejected = f;
        return;
      }
      if (ip.items.some((x) => x.path === f.path)) return;
      ip.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('ip');
    ip.open = true;
    ip.stage = 'choose';
    renderIp();
    if (!added && rejected) {
      ipHint.textContent = T('ip.unsupported', { name: rejected.name, reason: rejected.reason });
      ipHint.classList.remove('hidden');
    }
    await ipLayout();
  } catch (err) {
    await hideOtherToolBubbles('ip');
    ip.open = true;
    ip.stage = 'choose';
    renderIp();
    ipHint.textContent = T('ip.pickFailed', { err: String(err) });
    ipHint.classList.remove('hidden');
    await ipLayout();
  } finally {
    ipPickerOpen = false;
  }
}

async function startIp() {
  if (ip.running || !ip.items.length) return;
  ip.running = true;
  ip.stage = 'running';
  ip.outputs = [];
  ipRunName.textContent = ip.items[0].name;
  ipRunLabel.textContent = T('ip.runStart');
  ipRunPct.textContent = '0%';
  ipRunFill.style.width = '0%';
  ip.lastPct = 0;
  renderIp();
  await ipLayout();
  showRing(0);

  try {
    await invoke('idphoto_start', {
      files: ip.items.map((f) => f.path),
      format: ip.fmt,
      maxKb: ip.maxKb,
    });
  } catch (err) {
    ip.running = false;
    hideRing();
    onIpDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onIpProgress(payload) {
  if (!payload || !ip.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 压缩会分几档试，个别环节百分比会回退，回退不画
  if (pct < ip.lastPct) return;
  ip.lastPct = pct;
  ipRunFill.style.width = `${pct}%`;
  ipRunPct.textContent = `${Math.round(pct)}%`;
  if (payload.name) ipRunName.textContent = payload.name;
  if (payload.label) ipRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onIpDone(payload) {
  const ok = !!(payload && payload.ok);
  ip.running = false;
  hideRing(ok);
  ip.outputs = (payload && payload.outputs) || [];
  ip.stage = 'done';

  ipDoneMsg.textContent = (payload && payload.message) || T(ok ? 'ip.success' : 'ip.failed');
  ipDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  ipResults.innerHTML = '';
  ip.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    ipResults.appendChild(row);
  });
  ipOpenDir.disabled = !ok;

  if (ok) ip.items = [];

  if (!ip.open) {
    showMsg(ok ? T('ip.doneToast') : T('ip.failedToast'), 2600);
    return;
  }
  renderIp();
  ipLayout();
}

ipPick.addEventListener('click', (e) => { e.stopPropagation(); pickIp(); });
ipStart.addEventListener('click', (e) => { e.stopPropagation(); startIp(); });
ipCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('idphoto_cancel').catch(() => {});
  ipRunLabel.textContent = T('ip.canceling');
});
ipOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  ipSuppressUntil = Date.now() + 1500;
  invoke('idphoto_open_outdir', { paths: ip.outputs.map((o) => o.path) }).catch(() => {});
});
ipBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (ip.running) return;
  ip.stage = 'choose';
  ip.outputs = [];
  renderIp();
  ipLayout();
});
ipAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  ip.stage = 'choose';
  ip.items = [];
  ip.outputs = [];
  hideIpPanel(true);
});
ipClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (ip.running) invoke('idphoto_cancel').catch(() => {});
  hideIpPanel(true);
});

try {
  window.__TAURI__.event.listen('idphoto-open', () => openIpPanel());
  window.__TAURI__.event.listen('idphoto-progress', (e) => onIpProgress(e.payload));
  window.__TAURI__.event.listen('idphoto-done', (e) => onIpDone(e.payload));
} catch (err) {
  console.error('寸照压缩转换事件监听注册失败', err);
}

// ===== 台湾分房表信息提取：分房表 docx/xlsx/pdf → 客人信息 xlsx（纯规则解析，不联网） =====
const roomBubble = document.getElementById('roomBubble');
const roomBack = document.getElementById('roomBack');
const roomClose = document.getElementById('roomClose');
const roomList = document.getElementById('roomList');
const roomCount = document.getElementById('roomCount');
const roomPick = document.getElementById('roomPick');
const roomHint = document.getElementById('roomHint');
const roomActions = document.getElementById('roomActions');
const roomStart = document.getElementById('roomStart');
const roomRun = document.getElementById('roomRun');
const roomRunName = document.getElementById('roomRunName');
const roomRunFill = document.getElementById('roomRunFill');
const roomRunLabel = document.getElementById('roomRunLabel');
const roomRunPct = document.getElementById('roomRunPct');
const roomCancel = document.getElementById('roomCancel');
const roomDone = document.getElementById('roomDone');
const roomDoneMsg = document.getElementById('roomDoneMsg');
const roomResults = document.getElementById('roomResults');
const roomOpenDir = document.getElementById('roomOpenDir');
const roomAgain = document.getElementById('roomAgain');

const ROOM_W = 380;
const ROOM_MAX_H = 508;

const room = {
  open: false,
  running: false,
  stage: 'choose',
  items: [],
  outputs: [],
  lastPct: 0,
};
let roomPickerOpen = false;
let roomSuppressUntil = 0;

async function roomLayout() {
  clearTimeout(roomBubble._hideTimer);
  roomBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(ROOM_MAX_H), Math.max(160, roomBubble.offsetHeight));
  await resizeNow(ROOM_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (room.open) bubbleShow(roomBubble);
  });
}

async function openRoomPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('room');
  if (seq !== toolOpenSeq) return;
  room.open = true;
  if (room.stage !== 'done' && room.stage !== 'running') room.stage = 'choose';
  renderRoom();
  await roomLayout();
}

function hideRoomPanel(force) {
  if (!room.open) return;
  if (!canHidePanel('room', force)) return;
  room.open = false;
  bubbleHide(roomBubble, true);
}

function renderRoomList() {
  roomList.innerHTML = '';
  if (!room.items.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('room.listEmpty');
    roomList.appendChild(empty);
    return;
  }
  room.items.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    name.title = f.path;
    const size = document.createElement('span');
    size.className = 'size';
    size.textContent = f.sizeLabel || '';
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (room.running) return;
      room.items.splice(idx, 1);
      renderRoom();
      roomLayout();
    });
    row.append(name, size, remove);
    roomList.appendChild(row);
  });
}

function renderRoom() {
  const onDone = room.stage === 'done';
  const showChoose = room.stage === 'choose';
  renderRoomList();
  roomCount.textContent = String(room.items.length);
  roomActions.classList.toggle('hidden', !showChoose);
  roomHint.classList.toggle('hidden', !showChoose);
  roomRun.classList.toggle('hidden', room.stage !== 'running');
  roomDone.classList.toggle('hidden', !onDone);
  roomBack.classList.toggle('hidden', !onDone);
  roomStart.disabled = room.running || !room.items.length;

  if (showChoose) {
    roomHint.classList.remove('err');
    if (!room.items.length) {
      roomHint.textContent = T('room.hintEmpty');
    } else {
      roomHint.textContent = T('room.hintReady', { n: room.items.length });
    }
  }
}

async function pickRoom() {
  roomPickerOpen = true;
  try {
    const picked = await invoke('room_pick');
    let added = 0;
    let hasDoc = false;
    picked.forEach((f) => {
      if (!f.ok) {
        if (/\.(doc|xls)$/i.test(f.name || '')) hasDoc = true;
        return;
      }
      if (room.items.some((x) => x.path === f.path)) return;
      room.items.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
      added += 1;
    });
    await hideOtherToolBubbles('room');
    room.open = true;
    room.stage = 'choose';
    renderRoom();
    if (hasDoc) {
      roomHint.textContent = T('room.docNotSupported');
      roomHint.classList.add('err');
    } else if (!added && picked.length) {
      roomHint.textContent = T('room.notSupported');
      roomHint.classList.add('err');
    }
    await roomLayout();
  } catch (err) {
    await hideOtherToolBubbles('room');
    room.open = true;
    room.stage = 'choose';
    renderRoom();
    roomHint.textContent = T('room.pickFailed', { err });
    roomHint.classList.add('err');
    roomHint.classList.remove('hidden');
    await roomLayout();
  } finally {
    roomPickerOpen = false;
  }
}

async function startRoom() {
  if (room.running || !room.items.length) return;
  room.running = true;
  room.stage = 'running';
  room.outputs = [];
  roomRunName.textContent = '';
  roomRunLabel.textContent = T('room.runStart');
  roomRunPct.textContent = '0%';
  roomRunFill.style.width = '0%';
  room.lastPct = 0;
  renderRoom();
  await roomLayout();
  showRing(0);

  try {
    await invoke('room_start', {
      job: { files: room.items.map((f) => f.path) },
    });
  } catch (err) {
    room.running = false;
    hideRing();
    onRoomDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onRoomProgress(payload) {
  if (!payload || !room.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  if (pct < room.lastPct) return;
  room.lastPct = pct;
  roomRunFill.style.width = `${pct}%`;
  roomRunPct.textContent = `${Math.round(pct)}%`;
  if (payload.name) roomRunName.textContent = payload.name;
  if (payload.label) roomRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onRoomDone(payload) {
  const ok = !!(payload && payload.ok);
  room.running = false;
  hideRing(ok);
  room.outputs = (payload && payload.outputs) || [];
  room.stage = 'done';

  roomDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'room.failed');
  roomDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  roomResults.innerHTML = '';
  room.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    roomResults.appendChild(row);
  });
  roomOpenDir.disabled = !ok;

  if (ok) room.items = [];

  if (!room.open) {
    showMsg(ok ? T('room.doneToast') : T('room.failedToast'), 2600);
    return;
  }
  renderRoom();
  roomLayout();
}

roomPick.addEventListener('click', (e) => { e.stopPropagation(); pickRoom(); });
roomStart.addEventListener('click', (e) => { e.stopPropagation(); startRoom(); });
roomCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('room_cancel').catch(() => {});
  roomRunLabel.textContent = T('room.canceling');
});
roomOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  roomSuppressUntil = Date.now() + 1500;
  invoke('room_open_outdir', { paths: room.outputs.map((o) => o.path) }).catch(() => {});
});
roomBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (room.running) return;
  room.stage = 'choose';
  room.outputs = [];
  renderRoom();
  roomLayout();
});
roomAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  room.stage = 'choose';
  room.items = [];
  room.outputs = [];
  hideRoomPanel(true);
});
roomClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (room.running) invoke('room_cancel').catch(() => {});
  hideRoomPanel(true);
});

try {
  window.__TAURI__.event.listen('room-open', () => openRoomPanel());
  window.__TAURI__.event.listen('room-progress', (e) => onRoomProgress(e.payload));
  window.__TAURI__.event.listen('room-done', (e) => onRoomDone(e.payload));
} catch (err) {
  console.error('分房表提取事件监听注册失败', err);
}

// ===== 文件提取：选多个文件夹 → 递归挖出全部文件 → 平铺到一个目标文件夹 =====
const exBubble = document.getElementById('exBubble');
const exBack = document.getElementById('exBack');
const exClose = document.getElementById('exClose');
const exList = document.getElementById('exList');
const exCount = document.getElementById('exCount');
const exPick = document.getElementById('exPick');
const exOptions = document.getElementById('exOptions');
const exMove = document.getElementById('exMove');
const exExts = document.getElementById('exExts');
const exHint = document.getElementById('exHint');
const exActions = document.getElementById('exActions');
const exStart = document.getElementById('exStart');
const exRun = document.getElementById('exRun');
const exRunName = document.getElementById('exRunName');
const exRunFill = document.getElementById('exRunFill');
const exRunLabel = document.getElementById('exRunLabel');
const exRunPct = document.getElementById('exRunPct');
const exCancel = document.getElementById('exCancel');
const exDone = document.getElementById('exDone');
const exDoneMsg = document.getElementById('exDoneMsg');
const exResults = document.getElementById('exResults');
const exOpenDir = document.getElementById('exOpenDir');
const exAgain = document.getElementById('exAgain');

const EX_W = 340;
const EX_MAX_H = 500;

const exState = {
  open: false,
  running: false,
  stage: 'choose',
  folders: [],
  zip: '',
  dir: '',
  lastPct: 0,
};
let exPickerOpen = false;
let exSuppressUntil = 0;

function exFolderName(path) {
  const parts = String(path || '').split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : String(path || '');
}

function exHumanSize(bytes) {
  const n = Number(bytes) || 0;
  if (n >= 1024 * 1024 * 1024) return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
  if (n >= 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  if (n >= 1024) return `${Math.round(n / 1024)} KB`;
  return `${n} B`;
}

async function exLayout() {
  clearTimeout(exBubble._hideTimer);
  exBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(EX_MAX_H), Math.max(160, exBubble.offsetHeight));
  await resizeNow(EX_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (exState.open) bubbleShow(exBubble);
  });
}

async function openExPanel() {
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('ex');
  if (seq !== toolOpenSeq) return;
  exState.open = true;
  if (exState.stage !== 'done' && exState.stage !== 'running') exState.stage = 'choose';
  renderEx();
  await exLayout();
}

function hideExPanel(force) {
  if (!exState.open) return;
  if (!canHidePanel('ex', force)) return;
  exState.open = false;
  bubbleHide(exBubble, true);
}

function renderExList() {
  exList.innerHTML = '';
  if (!exState.folders.length) {
    const empty = document.createElement('div');
    empty.className = 'face-list-empty';
    empty.textContent = T('ex.listEmpty');
    exList.appendChild(empty);
    return;
  }
  exState.folders.forEach((f, idx) => {
    const row = document.createElement('div');
    row.className = 'docs-file-row ex-folder-row';
    const text = document.createElement('span');
    text.className = 'ex-folder-text';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = f.name;
    const sub = document.createElement('span');
    sub.className = 'ex-sub';
    sub.textContent = f.path;
    text.append(name, sub);
    const remove = document.createElement('button');
    remove.className = 'remove';
    remove.textContent = '×';
    remove.title = T('docs.remove');
    remove.addEventListener('click', (e) => {
      e.stopPropagation();
      if (exState.running) return;
      exState.folders.splice(idx, 1);
      renderEx();
      exLayout();
    });
    row.append(text, remove);
    exList.appendChild(row);
  });
}

function renderEx() {
  const onDone = exState.stage === 'done';
  const showChoose = exState.stage === 'choose';
  renderExList();
  exCount.textContent = String(exState.folders.length);
  exOptions.classList.toggle('hidden', !showChoose);
  exActions.classList.toggle('hidden', !showChoose);
  exHint.classList.toggle('hidden', !showChoose);
  exRun.classList.toggle('hidden', exState.stage !== 'running');
  exDone.classList.toggle('hidden', !onDone);
  exBack.classList.toggle('hidden', !onDone);
  exStart.disabled = exState.running || !exState.folders.length;

  if (showChoose) {
    if (!exState.folders.length) {
      exHint.textContent = T('ex.hintEmpty');
    } else {
      exHint.textContent = T('ex.hintReady', { n: exState.folders.length });
    }
  }
}

async function pickExFolders() {
  exPickerOpen = true;
  try {
    const picked = await invoke('ex_pick_folders');
    picked.forEach((p) => {
      const key = String(p).toLowerCase();
      if (exState.folders.some((f) => f.path.toLowerCase() === key)) return;
      exState.folders.push({ path: p, name: exFolderName(p) });
    });
    await hideOtherToolBubbles('ex');
    exState.open = true;
    exState.stage = 'choose';
    renderEx();
    await exLayout();
  } catch (err) {
    await hideOtherToolBubbles('ex');
    exState.open = true;
    exState.stage = 'choose';
    renderEx();
    exHint.textContent = T('ex.pickFailed', { err });
    exHint.classList.remove('hidden');
    await exLayout();
  } finally {
    exPickerOpen = false;
  }
}

async function startEx() {
  if (exState.running || !exState.folders.length) return;
  exState.running = true;
  exState.stage = 'running';
  exState.lastPct = 0;
  exState.zip = '';
  exRunName.textContent = '';
  exRunLabel.textContent = T('ex.runStart');
  exRunPct.textContent = '0%';
  exRunFill.style.width = '0%';
  exRunFill.classList.remove('is-indeterminate');
  renderEx();
  await exLayout();
  showRing(0);

  try {
    await invoke('ex_start', {
      job: {
        folders: exState.folders.map((f) => f.path),
        exts: exExts.value.trim(),
        moveFiles: !!exMove.checked,
      },
    });
  } catch (err) {
    exState.running = false;
    hideRing();
    onExDone({ ok: false, message: String(err), dir: exState.dir });
  }
}

function onExProgress(payload) {
  if (!payload || !exState.running) return;
  if (payload.phase === 'scan') {
    // 还没数完文件，进度条走不确定态
    exRunFill.classList.add('is-indeterminate');
    exRunPct.textContent = T('docs.working');
    exRunLabel.textContent = T('ex.scanning', { n: payload.found || 0 });
    if (payload.name) exRunName.textContent = payload.name;
    return;
  }
  exRunFill.classList.remove('is-indeterminate');
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 单调守卫：进度回退不画
  if (pct < exState.lastPct) return;
  exState.lastPct = pct;
  exRunFill.style.width = `${pct}%`;
  exRunPct.textContent = `${Math.round(pct)}%`;
  exRunLabel.textContent = T('ex.packing', { done: payload.done || 0, total: payload.total || 0 });
  if (payload.name) exRunName.textContent = payload.name;
  updateRing(pct);
}

function onExDone(payload) {
  const ok = !!(payload && payload.ok);
  const p = payload || {};
  exState.running = false;
  hideRing(ok ? (p.canceled ? null : true) : false);
  exState.stage = 'done';
  if (p.zip) exState.zip = p.zip;
  if (p.dir) exState.dir = p.dir;

  const files = Number(p.files) || 0;
  const zipName = String(p.zip || '').split(/[\\/]/).pop() || '';
  let msg;
  if (!ok) msg = p.message || T('ex.failed');
  else if (p.canceled) msg = T('ex.doneCanceled');
  else if (!files || !zipName) msg = T('ex.doneNone');
  else msg = T('ex.doneOk', { files, name: zipName, size: exHumanSize(p.zipBytes) });

  exDoneMsg.textContent = msg;
  exDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  exResults.innerHTML = '';
  const notes = [];
  if (!p.canceled) {
    if (p.dirs) notes.push(T('ex.statDirs', { n: p.dirs }));
    if (p.renamed) notes.push(T('ex.statRenamed', { n: p.renamed }));
    if (p.filtered) notes.push(T('ex.statFiltered', { n: p.filtered }));
    if (p.failed) notes.push(T('ex.statFailed', { n: p.failed }));
    if (p.truncated) notes.push(T('ex.statTruncated'));
  }
  notes.forEach((text) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = text;
    row.append(name);
    exResults.appendChild(row);
  });

  const errors = Array.isArray(p.errors) ? p.errors : [];
  errors.slice(0, 4).forEach((text) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = text;
    name.title = text;
    row.append(name);
    exResults.appendChild(row);
  });

  if (!exState.open) {
    showMsg(
      ok ? (p.canceled ? T('ex.doneCanceled') : T('ex.doneToast')) : T('ex.failedToast'),
      2600,
    );
    return;
  }
  renderEx();
  exLayout();
}

exPick.addEventListener('click', (e) => { e.stopPropagation(); pickExFolders(); });
exStart.addEventListener('click', (e) => { e.stopPropagation(); startEx(); });
exCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('ex_cancel').catch(() => {});
  exRunLabel.textContent = T('ex.canceling');
});
exOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  exSuppressUntil = Date.now() + 1500;
  invoke('ex_open_result', { zip: exState.zip || null }).catch(() => {});
});
exBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (exState.running) return;
  exState.stage = 'choose';
  renderEx();
  exLayout();
});
exAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  exState.stage = 'choose';
  exState.folders = [];
  exState.zip = '';
  exState.dir = '';
  exExts.value = '';
  exMove.checked = false;
  hideExPanel(true);
});
exClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (exState.running) invoke('ex_cancel').catch(() => {});
  hideExPanel(true);
});

try {
  window.__TAURI__.event.listen('ex-open', () => openExPanel());
  window.__TAURI__.event.listen('ex-progress', (e) => onExProgress(e.payload));
  window.__TAURI__.event.listen('ex-done', (e) => onExDone(e.payload));
} catch (err) {
  console.error('文件提取事件监听注册失败', err);
}

// ===== 图片水印去除：选图 → 画笔 / 框选 mask → 模型修复 =====
const wmBubble = document.getElementById('wmBubble');
const wmTitle = document.getElementById('wmTitle');
const wmBack = document.getElementById('wmBack');
const wmClose = document.getElementById('wmClose');
const wmPickRow = document.getElementById('wmPickRow');
const wmFile = document.getElementById('wmFile');
const wmEditor = document.getElementById('wmEditor');
const wmBrush = document.getElementById('wmBrush');
const wmRect = document.getElementById('wmRect');
const wmRadius = document.getElementById('wmRadius');
const wmUndo = document.getElementById('wmUndo');
const wmClear = document.getElementById('wmClear');
const wmCanvasWrap = document.getElementById('wmCanvasWrap');
const wmImgCanvas = document.getElementById('wmImgCanvas');
const wmMarkCanvas = document.getElementById('wmMarkCanvas');
const wmHint = document.getElementById('wmHint');
const wmActions = document.getElementById('wmActions');
const wmStart = document.getElementById('wmStart');
const wmRun = document.getElementById('wmRun');
const wmRunName = document.getElementById('wmRunName');
const wmRunFill = document.getElementById('wmRunFill');
const wmRunLabel = document.getElementById('wmRunLabel');
const wmRunPct = document.getElementById('wmRunPct');
const wmCancel = document.getElementById('wmCancel');
const wmDone = document.getElementById('wmDone');
const wmDoneMsg = document.getElementById('wmDoneMsg');
const wmResults = document.getElementById('wmResults');
const wmOpenDir = document.getElementById('wmOpenDir');
const wmAgain = document.getElementById('wmAgain');

const WM_W = 500;  // 窗口宽；气泡 460 + 左右边距 40
const WM_MAX_H = 560;

const wm = {
  open: false,
  stage: 'choose', // choose | running | done
  image: null,     // { path, name, sizeLabel, dataUrl, origW, origH, w, h }
  strokes: [],     // 缩略图坐标：[{ kind, points, radius, rect }]
  running: false,
  outputs: [],
  lastPct: 0,
  needModel: false,
  tool: null,       // null = 拖图；'brush' / 'rect' = 标记
  brushRadius: 12,
  drawing: false,
  current: null,    // 正在画的一笔 / 框选预览
  panning: false,
  panStart: null,
  panX: 0,          // 图片相对容器的平移（CSS px）
  panY: 0,
  zoom: 1,          // 相对基准尺寸的缩放倍数
  baseW: 0,         // contain 适配容器后的基准显示宽（CSS px）
  baseH: 0,         // 基准显示高（CSS px）
};

let wmPickerOpen = false;
let wmSuppressUntil = 0;
let wmQuietTimer = 0;

async function wmLayout() {
  clearTimeout(wmBubble._hideTimer);
  wmBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(WM_MAX_H), Math.max(160, wmBubble.offsetHeight));
  await resizeNow(WM_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (wm.open) bubbleShow(wmBubble);
  });
}

async function refreshWmModelState() {
  try {
    const info = await invoke('wm_status');
    wm.needModel = !(Array.isArray(info) ? info[0] : info);
  } catch (err) {
    wm.needModel = false;
  }
}

async function openWmPanel(paths) {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  // 与文档工具 / 文件查找 / 人脸比对气泡互斥
  await hideOtherToolBubbles('wm');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  wm.open = true;
  if (wm.stage !== 'done' && wm.stage !== 'running') wm.stage = 'choose';
  await refreshWmModelState();
  renderWm();
  await wmLayout();
  // 拖放图片打开：路径随事件带过来，气泡布置完成后再载入，避免首帧尺寸算错。
  if (Array.isArray(paths) && paths.length) {
    await loadWmPaths(paths);
    renderWm();
    await wmLayout();
  }
}

function hideWmPanel(force) {
  if (!wm.open) return;
  if (!canHidePanel('wm', force)) return;
  wm.open = false;
  bubbleHide(wmBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function wmCanvasPoint(e) {
  const rect = wmMarkCanvas.getBoundingClientRect();
  const x = ((e.clientX - rect.left) / rect.width) * wmMarkCanvas.width;
  const y = ((e.clientY - rect.top) / rect.height) * wmMarkCanvas.height;
  return [Math.round(x), Math.round(y)];
}

function clampWmPan() {
  const cw = Math.max(1, wmCanvasWrap.clientWidth);
  const ch = Math.max(1, wmCanvasWrap.clientHeight);
  const dw = wm.baseW * wm.zoom;
  const dh = wm.baseH * wm.zoom;
  const maxX = Math.max(0, (dw - cw) / 2);
  const maxY = Math.max(0, (dh - ch) / 2);
  wm.panX = Math.max(-maxX, Math.min(maxX, wm.panX));
  wm.panY = Math.max(-maxY, Math.min(maxY, wm.panY));
}

function applyWmZoom() {
  if (!wm.baseW || !wm.baseH) return;
  clampWmPan();
  const w = wm.baseW * wm.zoom;
  const h = wm.baseH * wm.zoom;
  const transform = `translate(-50%, -50%) translate(${wm.panX}px, ${wm.panY}px)`;
  wmImgCanvas.style.width = w + 'px';
  wmImgCanvas.style.height = h + 'px';
  wmImgCanvas.style.transform = transform;
  wmMarkCanvas.style.width = w + 'px';
  wmMarkCanvas.style.height = h + 'px';
  wmMarkCanvas.style.transform = transform;
  updateWmCursor();
}

function updateWmCursor() {
  if (wm.panning) {
    wmMarkCanvas.style.cursor = 'grabbing';
  } else if (!wm.tool) {
    wmMarkCanvas.style.cursor = wm.zoom > 1 ? 'grab' : 'default';
  } else {
    wmMarkCanvas.style.cursor = 'crosshair';
  }
}

// 光标停留在画布区域内：滚轮放大 / 缩小图片，范围 0.4 ~ 4 倍
wmCanvasWrap.addEventListener('wheel', (e) => {
  if (!wm.image) return;
  e.preventDefault();
  const next = wm.zoom * (e.deltaY < 0 ? 1.12 : 1 / 1.12);
  wm.zoom = Math.min(4, Math.max(0.4, next));
  applyWmZoom();
}, { passive: false });

function redrawMark() {
  const ctx = wmMarkCanvas.getContext('2d');
  ctx.clearRect(0, 0, wmMarkCanvas.width, wmMarkCanvas.height);
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
  const drawStroke = (s) => {
    if (s.kind === 'brush') {
      ctx.strokeStyle = 'rgba(217, 83, 79, 0.55)';
      ctx.fillStyle = 'rgba(217, 83, 79, 0.55)';
      ctx.lineWidth = s.radius;
      const pts = s.points;
      if (pts.length === 1) {
        ctx.beginPath();
        ctx.arc(pts[0][0], pts[0][1], s.radius / 2, 0, Math.PI * 2);
        ctx.fill();
      } else {
        ctx.beginPath();
        ctx.moveTo(pts[0][0], pts[0][1]);
        for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i][0], pts[i][1]);
        ctx.stroke();
      }
    } else if (s.kind === 'rect' && s.rect.length === 4) {
      const [x1, y1, x2, y2] = s.rect;
      ctx.fillStyle = 'rgba(217, 83, 79, 0.30)';
      ctx.strokeStyle = 'rgba(217, 83, 79, 0.85)';
      ctx.lineWidth = 1.5;
      ctx.fillRect(x1, y1, x2 - x1, y2 - y1);
      ctx.strokeRect(x1, y1, x2 - x1, y2 - y1);
    }
  };
  wm.strokes.forEach(drawStroke);
  if (wm.current) drawStroke(wm.current);
}

function loadWmImage(info) {
  wm.image = info;
  wm.strokes = [];
  wm.current = null;
  wm.tool = null;
  wm.drawing = false;
  wm.panning = false;
  wm.panStart = null;
  wm.panX = 0;
  wm.panY = 0;
  if (!info || !info.dataUrl || !info.w || !info.h) {
    console.error('wm thumbnail invalid', info);
    wmHint.textContent = T('wm.notImage');
    return;
  }
  const img = new Image();
  img.onload = () => {
    wmImgCanvas.width = info.w;
    wmImgCanvas.height = info.h;
    wmMarkCanvas.width = info.w;
    wmMarkCanvas.height = info.h;
    const ictx = wmImgCanvas.getContext('2d');
    ictx.drawImage(img, 0, 0, info.w, info.h);
    // 按容器可用空间 contain 出基准显示尺寸，再由缩放倍数叠加
    const availW = Math.max(80, wmCanvasWrap.clientWidth - 4);
    const availH = Math.max(80, wmCanvasWrap.clientHeight - 4);
    const factor = Math.min(availW / info.w, availH / info.h, 1);
    wm.baseW = info.w * factor;
    wm.baseH = info.h * factor;
    wm.zoom = 1;
    applyWmZoom();
    redrawMark();
  };
  img.onerror = () => {
    console.error('wm thumbnail decode failed');
    wmHint.textContent = T('wm.notImage');
  };
  img.src = info.dataUrl;
}

function renderWm() {
  const onDone = wm.stage === 'done';
  const showChoices = wm.stage === 'choose';

  wmPickRow.classList.toggle('hidden', !showChoices);
  wmEditor.classList.toggle('hidden', !showChoices || !wm.image);
  wmHint.classList.toggle('hidden', !showChoices);
  wmActions.classList.toggle('hidden', !showChoices);
  wmRun.classList.toggle('hidden', wm.stage !== 'running');
  wmDone.classList.toggle('hidden', !onDone);
  wmBack.classList.toggle('hidden', !onDone);

  wmBrush.classList.toggle('active', wm.tool === 'brush');
  wmRect.classList.toggle('active', wm.tool === 'rect');
  wmRadius.disabled = wm.tool !== 'brush';
  updateWmCursor();

  wmFile.textContent = wm.image ? wm.image.name : '';
  wmStart.disabled = wm.running || !wm.image || wm.strokes.length === 0;
  wmTitle.textContent = T('wm.title');

  if (showChoices) {
    if (wm.needModel) {
      wmHint.textContent = T('wm.hintNeedModel');
    } else if (!wm.image) {
      wmHint.textContent = T('wm.hintEmpty');
    } else if (!wm.tool) {
      wmHint.textContent = T('wm.hintDrag');
    } else {
      wmHint.textContent = T('wm.hintReady');
    }
  }
}

async function pickWmImage() {
  wmPickerOpen = true;
  try {
    const picked = await invoke('wm_pick');
    if (!Array.isArray(picked) || !picked.length) {
      await hideOtherToolBubbles('wm');
      wm.open = true;
      renderWm();
      await wmLayout();
      return;
    }
    const item = picked.find((f) => f && f.ok);
    if (!item) {
      wmHint.textContent = T('wm.notImage');
      return;
    }
    await useWmItem(item);
    await hideOtherToolBubbles('wm');
    wm.open = true;
    renderWm();
    await wmLayout();
  } catch (err) {
    await hideOtherToolBubbles('wm');
    wm.open = true;
    wmHint.textContent = T('wm.pickFailed', { err });
    renderWm();
    await wmLayout();
  } finally {
    wmPickerOpen = false;
  }
}

// 把一张已校验的图片装进编辑器：选图、Ctrl+V、拖放共用。
async function useWmItem(item) {
  const info = await invoke('wm_thumbnail', { path: item.path });
  wm.outputs = [];
  wm.image = {
    path: item.path,
    name: item.name,
    sizeLabel: item.sizeLabel,
    dataUrl: info.dataUrl,
    origW: info.origW,
    origH: info.origH,
    w: info.w,
    h: info.h,
  };
  loadWmImage(wm.image);
  wm.stage = 'choose';
}

// 从路径列表里挑第一张有效图片载入；走 wm_inspect 统一过滤不存在 / 非图片文件。
async function loadWmPaths(paths) {
  if (wm.running) return false;
  try {
    const info = await invoke('wm_inspect', { paths });
    const item = (info || []).find((f) => f && f.ok);
    if (!item) {
      wmHint.textContent = T('paste.noImage');
      return false;
    }
    await useWmItem(item);
    return true;
  } catch (err) {
    wmHint.textContent = T('wm.pickFailed', { err });
    return false;
  }
}

function armWmQuiet() {
  clearTimeout(wmQuietTimer);
  // 3s 才切不确定态：sidecar 按水印块上报（约 2s 一块），1.2s 会和正常进度来回抖。
  wmQuietTimer = setTimeout(() => {
    if (!wm.running) return;
    wmRunFill.classList.add('is-indeterminate');
    wmRunPct.textContent = T('docs.working');
  }, 3000);
}

function disarmWmQuiet() {
  clearTimeout(wmQuietTimer);
  wmQuietTimer = 0;
  wmRunFill.classList.remove('is-indeterminate');
}

function submitStrokes() {
  if (!wm.image) return [];
  const sx = wm.image.origW / wm.image.w;
  const sy = wm.image.origH / wm.image.h;
  return wm.strokes.map((s) => {
    if (s.kind === 'brush') {
      return {
        kind: 'brush',
        radius: Math.max(1, Math.round(s.radius * sx)),
        points: s.points.map((p) => [Math.round(p[0] * sx), Math.round(p[1] * sy)]),
      };
    }
    const [x1, y1, x2, y2] = s.rect;
    return {
      kind: 'rect',
      radius: 0,
      rect: [Math.round(x1 * sx), Math.round(y1 * sy), Math.round(x2 * sx), Math.round(y2 * sy)],
      points: [],
    };
  });
}

async function startWmJob() {
  if (wm.running || !wm.image || wm.strokes.length === 0) return;
  wm.running = true;
  wm.stage = 'running';
  wm.outputs = [];
  wmRunName.textContent = '';
  wmRunLabel.textContent = T('wm.runStart');
  wmRunPct.textContent = '0%';
  wmRunFill.style.width = '0%';
  wm.lastPct = 0;
  disarmWmQuiet();
  armWmQuiet();
  renderWm();
  await wmLayout();
  showRing(0);

  try {
    await invoke('wm_start', {
      job: { image: wm.image.path, strokes: submitStrokes() },
    });
  } catch (err) {
    wm.running = false;
    hideRing();
    onWmDone({ ok: false, message: String(err), outdir: '', outputs: [] });
  }
}

function onWmProgress(payload) {
  if (!payload || !wm.running) return;
  const pct = Math.max(0, Math.min(100, Number(payload.percent) || 0));
  // 单调守卫：回退的进度不画，避免进度条倒着走
  if (pct < wm.lastPct) {
    disarmWmQuiet();
    armWmQuiet();
    return;
  }
  wm.lastPct = pct;
  disarmWmQuiet();
  wmRunFill.style.width = `${pct}%`;
  wmRunPct.textContent = `${Math.round(pct)}%`;
  armWmQuiet();
  if (payload.name) wmRunName.textContent = payload.name;
  if (payload.label) wmRunLabel.textContent = payload.label;
  updateRing(pct);
}

function onWmDone(payload) {
  const ok = !!(payload && payload.ok);
  wm.running = false;
  disarmWmQuiet();
  hideRing(ok);
  wm.outputs = (payload && payload.outputs) || [];
  wm.stage = 'done';

  wmDoneMsg.textContent = (payload && payload.message) || T(ok ? 'docs.successStatus' : 'wm.failed');
  wmDoneMsg.className = 'docs-done-msg' + (ok ? '' : ' err');

  wmResults.innerHTML = '';
  wm.outputs.forEach((item) => {
    const row = document.createElement('div');
    row.className = 'docs-result-row';
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = item.name;
    name.title = item.path;
    const note = document.createElement('span');
    note.className = 'delta';
    note.textContent = item.note || '';
    row.append(name, note);
    wmResults.appendChild(row);
  });
  wmOpenDir.disabled = !ok;

  if (ok) {
    wm.image = null;
    wm.strokes = [];
    refreshWmModelState();
  }

  if (!wm.open) {
    showMsg(ok ? T('wm.doneToast') : T('wm.failedToast'), 2600);
    return;
  }
  renderWm();
  wmLayout();
}

// 画布指针交互：未选工具时拖图；选中画笔/框选后才开始标记
wmMarkCanvas.addEventListener('pointerdown', (e) => {
  if (!wm.image || wm.running) return;
  e.preventDefault();
  wmMarkCanvas.setPointerCapture(e.pointerId);
  if (!wm.tool) {
    wm.panning = true;
    wm.panStart = { x: e.clientX, y: e.clientY, panX: wm.panX, panY: wm.panY };
    updateWmCursor();
    return;
  }
  const [x, y] = wmCanvasPoint(e);
  if (wm.tool === 'brush') {
    wm.drawing = true;
    wm.current = { kind: 'brush', points: [[x, y]], radius: wm.brushRadius };
  } else {
    wm.drawing = true;
    wm.current = { kind: 'rect', points: [], radius: 0, rect: [x, y, x, y] };
  }
  redrawMark();
});

wmMarkCanvas.addEventListener('pointermove', (e) => {
  if (wm.panning && wm.panStart) {
    wm.panX = wm.panStart.panX + (e.clientX - wm.panStart.x);
    wm.panY = wm.panStart.panY + (e.clientY - wm.panStart.y);
    applyWmZoom();
    return;
  }
  if (!wm.drawing || !wm.current) return;
  const [x, y] = wmCanvasPoint(e);
  if (wm.current.kind === 'brush') {
    wm.current.points.push([x, y]);
  } else {
    wm.current.rect[2] = x;
    wm.current.rect[3] = y;
  }
  redrawMark();
});

function endWmStroke() {
  if (wm.panning) {
    wm.panning = false;
    wm.panStart = null;
    updateWmCursor();
    return;
  }
  if (!wm.drawing || !wm.current) return;
  if (wm.current.kind === 'brush') {
    if (wm.current.points.length > 0) wm.strokes.push(wm.current);
  } else {
    const [x1, y1, x2, y2] = wm.current.rect;
    if (Math.abs(x2 - x1) > 2 || Math.abs(y2 - y1) > 2) {
      wm.current.rect = [Math.min(x1, x2), Math.min(y1, y2), Math.max(x1, x2), Math.max(y1, y2)];
      wm.strokes.push(wm.current);
    }
  }
  wm.drawing = false;
  wm.current = null;
  redrawMark();
  renderWm();
}

wmMarkCanvas.addEventListener('pointerup', endWmStroke);
wmMarkCanvas.addEventListener('pointercancel', endWmStroke);

wmBrush.addEventListener('click', (e) => {
  e.stopPropagation();
  wm.tool = wm.tool === 'brush' ? null : 'brush';
  wm.drawing = false;
  wm.current = null;
  wm.panning = false;
  wm.panStart = null;
  redrawMark();
  renderWm();
});
wmRect.addEventListener('click', (e) => {
  e.stopPropagation();
  wm.tool = wm.tool === 'rect' ? null : 'rect';
  wm.drawing = false;
  wm.current = null;
  wm.panning = false;
  wm.panStart = null;
  redrawMark();
  renderWm();
});
wmRadius.addEventListener('input', () => {
  wm.brushRadius = Number(wmRadius.value) || 12;
});
wmUndo.addEventListener('click', (e) => {
  e.stopPropagation();
  if (wm.running) return;
  wm.strokes.pop();
  redrawMark();
  renderWm();
});
wmClear.addEventListener('click', (e) => {
  e.stopPropagation();
  if (wm.running) return;
  wm.strokes = [];
  redrawMark();
  renderWm();
});
wmPickRow.querySelector('#wmPick').addEventListener('click', (e) => {
  e.stopPropagation();
  pickWmImage();
});
wmStart.addEventListener('click', (e) => {
  e.stopPropagation();
  startWmJob();
});
wmCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('wm_cancel').catch(() => {});
  wmRunLabel.textContent = T('wm.canceling');
});
wmOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  wmSuppressUntil = Date.now() + 1500;
  invoke('wm_open_outdir', { paths: (wm.outputs || []).map((o) => o.path) }).catch(() => {});
});
wmBack.addEventListener('click', (e) => {
  e.stopPropagation();
  if (wm.running) return;
  wm.stage = 'choose';
  wm.outputs = [];
  refreshWmModelState();
  renderWm();
  wmLayout();
});
wmAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  wm.stage = 'choose';
  wm.image = null;
  wm.strokes = [];
  wm.outputs = [];
  hideWmPanel(true);
});
wmClose.addEventListener('click', (e) => {
  e.stopPropagation();
  if (wm.running) invoke('wm_cancel').catch(() => {});
  hideWmPanel(true);
});

try {
  window.__TAURI__.event.listen('wm-open', (e) => {
    openWmPanel(e && e.payload ? e.payload.paths : null);
  });
  window.__TAURI__.event.listen('wm-progress', (e) => onWmProgress(e.payload));
  window.__TAURI__.event.listen('wm-done', (e) => onWmDone(e.payload));
} catch (err) {
  console.error('水印去除事件监听注册失败', err);
}

// ===== 气泡内 Ctrl+V：文档 / 人脸 / 水印共用后端剪贴板读取 =====
let clipboardPasting = false;

function setPasteError(target, message) {
  if (target === 'docs') {
    if (docsHint) {
      docsHint.textContent = message;
      docsHint.classList.remove('hidden');
    }
  } else if (target === 'face') {
    faceHint.textContent = message;
    faceHint.classList.remove('hidden');
  } else if (target === 'wm') {
    wmHint.textContent = message;
    wmHint.classList.remove('hidden');
  }
}

async function pasteDocsPaths(paths) {
  const info = await invoke('docs_inspect', { paths });
  const valid = (info || []).filter((f) => f && f.path);
  const before = docs.files.length;
  mergeDocs(valid);
  const added = docs.files.length - before;
  if (!added) {
    setPasteError('docs', T('paste.noValid'));
    return;
  }
  if (!docs.running) {
    docs.outputs = [];
    docs.stage = docs.mode ? 'options' : 'choose';
  }
  renderDocs();
  await docsLayout();
}

async function pasteFacePaths(paths) {
  if (face.running) {
    setPasteError('face', T('paste.busy'));
    return;
  }
  const info = await invoke('face_inspect', { paths });
  const valid = (info || []).filter((f) => f && f.ok);
  const which = face.pasteTarget === 'b' ? 'b' : 'a';
  const list = which === 'b' ? face.b : face.a;
  let added = 0;
  valid.forEach((f) => {
    if (list.some((x) => x.path === f.path)) return;
    list.push({ path: f.path, name: f.name, sizeLabel: f.sizeLabel });
    added += 1;
  });
  face.outputs = [];
  face.stage = 'choose';
  renderFace();
  if (!added) {
    setPasteError('face', T('paste.noImage'));
  }
  await faceLayout();
}

async function pasteWmPaths(paths) {
  if (wm.running) {
    setPasteError('wm', T('paste.busy'));
    return;
  }
  const loaded = await loadWmPaths(paths);
  renderWm();
  if (!loaded) {
    setPasteError('wm', T('paste.noImage'));
  }
  await wmLayout();
}

async function pasteClipboard(target) {
  if (clipboardPasting) return;
  clipboardPasting = true;
  try {
    const payload = await invoke('clipboard_read');
    const paths = payload && Array.isArray(payload.files) ? payload.files : [];
    if (!paths.length) {
      setPasteError(target, T('paste.empty'));
      return;
    }
    if (target === 'docs') {
      await pasteDocsPaths(paths);
    } else if (target === 'face') {
      await pasteFacePaths(paths);
    } else if (target === 'wm') {
      await pasteWmPaths(paths);
    }
  } catch (err) {
    setPasteError(target, T('paste.failed', { err }));
  } finally {
    clipboardPasting = false;
  }
}

// 只在三个工具气泡之一打开时接管 Ctrl+V；不影响其它输入场景。
document.addEventListener('keydown', (e) => {
  if (!(e.ctrlKey || e.metaKey) || e.repeat) return;
  if (String(e.key || '').toLowerCase() !== 'v') return;
  const target = docs.open ? 'docs' : face.open ? 'face' : wm.open ? 'wm' : null;
  if (!target) return;
  e.preventDefault();
  e.stopPropagation();
  pasteClipboard(target);
});

// ===== 文件查找：按文件名模糊匹配；来源文件夹留空 = 只查本机 =====
// 扫描在 Rust 侧后台线程里跑，按批把结果推回来；这里负责输入、来源、结果与打开/定位。

const fsBubble = document.getElementById('fsBubble');
const fsClose = document.getElementById('fsClose');
const fsQuery = document.getElementById('fsQuery');
const fsNetPath = document.getElementById('fsNetPath');
const fsNetPick = document.getElementById('fsNetPick');
const fsHint = document.getElementById('fsHint');
const fsStat = document.getElementById('fsStat');
const fsStart = document.getElementById('fsStart');
const fsResults = document.getElementById('fsResults');

const FS_W = 400;         // 窗口宽：气泡 360 + 右侧箭头/边距
const FS_MAX_H = 508;     // 与其它面板一致：主窗口 620，扣掉 112 的底部偏移
const FS_SHOW_LIMIT = 300;

const fs = {
  open: false,
  running: false,
  done: false,
  canceled: false,
  truncated: false,
  results: [],      // [{ path, name, dir, sizeLabel, modified, score }]
  scanned: 0,
  hits: 0,
  elapsedMs: 0,
  errors: [],
  fail: '',          // 查找没能启动的原因（如共享盘不可达），直接显示原文
  lastH: 0,
};

let fsPickerOpen = false;      // 系统文件夹选择框开着：不要把它当成「点空白收起」
let fsSuppressUntil = 0;       // 刚打开的资源管理器窗口，短暂屏蔽外部点击
let fsRenderTimer = 0;

async function fsLayout() {
  clearTimeout(fsBubble._hideTimer);
  fsBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(FS_MAX_H), Math.max(160, fsBubble.offsetHeight));
  fs.lastH = h;
  await resizeNow(FS_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (fs.open) bubbleShow(fsBubble);
  });
}

async function openFsPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  // 与文档工具 / 人脸比对 / 水印气泡互斥
  await hideOtherToolBubbles('fs');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  fs.open = true;
  renderFs();
  await fsLayout();
  setTimeout(() => { if (fs.open) fsQuery.focus(); }, 80);
}

function hideFsPanel(force) {
  if (!fs.open) return;
  if (!canHidePanel('fs', force)) return;
  fs.open = false;
  bubbleHide(fsBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function fsElapsedSec() {
  return Math.max(0, Math.round(fs.elapsedMs / 1000));
}

function fsFormatTime(unixSec) {
  if (!unixSec) return '';
  try {
    const d = new Date(unixSec * 1000);
    const pad = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
  } catch (err) {
    return '';
  }
}

function fsNetworkPath() {
  return fsNetPath.value.trim();
}

/// 来源或关键词变了以后，旧结果不再对应，清掉避免误解
function fsResetResults() {
  fs.results = [];
  fs.done = false;
  fs.canceled = false;
  fs.truncated = false;
  fs.scanned = 0;
  fs.hits = 0;
  fs.elapsedMs = 0;
  fs.errors = [];
  fs.fail = '';
}

function fsHintText() {
  if (fs.fail) return fs.fail;
  const errNote = fs.errors.length ? ` · ${T('fs.errors', { n: fs.errors.length })}` : '';
  if (fs.running) return T('fs.searching');
  if (!fs.done) {
    if (fsNetworkPath()) return T('fs.hintNetwork');
    return T('fs.hintLocal');
  }
  const n = fs.results.length;
  if (fs.canceled) return (n ? T('fs.canceledFound', { n }) : T('fs.canceled')) + errNote;
  if (!n) return T('fs.empty') + errNote;
  return (fs.truncated ? T('fs.foundTrunc', { n }) : T('fs.found', { n })) + errNote;
}

function renderFs() {
  fsNetPath.disabled = fs.running;
  fsNetPick.disabled = fs.running;

  // 提示与进度
  fsHint.textContent = fsHintText();
  fsHint.title = fs.fail || fs.errors.join('\n');
  fsHint.classList.remove('hidden');
  if (fs.running) {
    fsStat.textContent = T('fs.progress', { n: fs.scanned, m: fs.hits });
  } else if (fs.done && !fs.fail) {
    fsStat.textContent = T('fs.summary', { n: fs.scanned, s: fsElapsedSec() });
  } else {
    fsStat.textContent = '';
  }

  // 操作按钮在「开始查找 / 停止」之间切换
  fsStart.textContent = fs.running ? T('fs.stop') : T('fs.start');
  fsStart.disabled = !fs.running && !fsQuery.value.trim();

  // 结果列表：得分高的在前，同分按名称排
  const scrollTop = fsResults.scrollTop;
  fsResults.innerHTML = '';
  if (!fs.results.length) {
    if (fs.done && !fs.running && !fs.fail) {
      const empty = document.createElement('div');
      empty.className = 'fs-empty';
      empty.textContent = T('fs.empty');
      fsResults.appendChild(empty);
    }
  } else {
    const list = fs.results
      .slice()
      .sort((a, b) => (b.score - a.score) || a.name.localeCompare(b.name));
    list.slice(0, FS_SHOW_LIMIT).forEach((item) => {
      const row = document.createElement('div');
      row.className = 'fs-result';
      row.title = item.path;
      row.addEventListener('click', (e) => {
        e.stopPropagation();
        fsReveal(item.path);
      });

      const main = document.createElement('div');
      main.className = 'fs-result-main';

      const name = document.createElement('span');
      name.className = 'fs-result-name';
      name.textContent = item.name;

      const meta = document.createElement('span');
      meta.className = 'fs-result-meta';
      const time = fsFormatTime(item.modified);
      meta.textContent = [item.dir, item.sizeLabel, time].filter(Boolean).join(' · ');

      main.append(name, meta);

      const actions = document.createElement('div');
      actions.className = 'fs-result-actions';

      const open = document.createElement('button');
      open.className = 'link-btn';
      open.textContent = T('fs.openAction');
      open.addEventListener('click', (e) => {
        e.stopPropagation();
        fsOpenFile(item.path);
      });

      const reveal = document.createElement('button');
      reveal.className = 'link-btn';
      reveal.textContent = T('fs.revealAction');
      reveal.title = T('fs.revealTitle');
      reveal.addEventListener('click', (e) => {
        e.stopPropagation();
        fsReveal(item.path);
      });

      actions.append(open, reveal);
      row.append(main, actions);
      fsResults.appendChild(row);
    });
  }
  fsResults.scrollTop = scrollTop;
}

function scheduleFsRender(forceLayout = false) {
  if (fsRenderTimer) return;
  fsRenderTimer = setTimeout(() => {
    fsRenderTimer = 0;
    if (!fs.open) return;
    renderFs();
    const h = Math.min(panelMaxH(FS_MAX_H), Math.max(160, fsBubble.offsetHeight));
    if (forceLayout || Math.abs(h - fs.lastH) > 2) fsLayout();
  }, 150);
}

async function startFsSearch() {
  if (fs.running) return;
  const query = fsQuery.value.trim();
  if (!query) {
    fsHint.textContent = T('fs.hintNeedQuery');
    fsHint.classList.remove('hidden');
    fsQuery.focus();
    return;
  }
  const root = fsNetworkPath();
  fs.running = true;
  fs.done = false;
  fs.canceled = false;
  fs.truncated = false;
  fs.results = [];
  fs.scanned = 0;
  fs.hits = 0;
  fs.elapsedMs = 0;
  fs.errors = [];
  fs.fail = '';
  renderFs();
  await fsLayout();
  petTaskStart();

  try {
    await invoke('fs_search', {
      req: {
        query,
        // 留空 = 只查本机磁盘；填了就只查这个文件夹（本机目录或网络共享）
        root: root || null,
        limit: FS_SHOW_LIMIT,
      },
    });
  } catch (err) {
    // 例如共享路径不可达：后端直接返回错误，面板回到可再次查找的状态
    fs.running = false;
    fs.done = true;
    fs.fail = T('fs.failed', { err: String(err) });
    petTaskEnd(false);
    renderFs();
    await fsLayout();
  }
}

async function stopFsSearch() {
  try {
    await invoke('fs_cancel');
  } catch (err) {
    console.error('停止查找失败', err);
  }
  fsHint.textContent = T('fs.canceling');
}

async function fsReveal(path) {
  // 资源管理器是独立窗口：点进去的瞬间别把面板收掉
  fsSuppressUntil = Date.now() + 1500;
  try {
    await invoke('fs_reveal', { path });
  } catch (err) {
    showMsg(T('fs.revealFailed', { err: String(err) }), 2600);
  }
}

async function fsOpenFile(path) {
  fsSuppressUntil = Date.now() + 1500;
  try {
    await invoke('fs_open', { path });
  } catch (err) {
    showMsg(T('fs.openFailed', { err: String(err) }), 2600);
  }
}

async function pickFsFolder() {
  fsPickerOpen = true;
  try {
    const picked = await invoke('fs_pick_folder');
    if (picked) {
      fsNetPath.value = picked;
      fsResetResults();
    } else {
      fs.fail = '';
    }
    // 文件选择框不是模态的，期间可能点开了别的工具气泡
    await hideOtherToolBubbles('fs');
    fs.open = true;
    renderFs();
    await fsLayout();
  } catch (err) {
    await hideOtherToolBubbles('fs');
    fs.open = true;
    fs.fail = T('fs.pickFailed', { err: String(err) });
    renderFs();
    await fsLayout();
  } finally {
    fsPickerOpen = false;
  }
}

function onFsBatch(payload) {
  if (!payload || !Array.isArray(payload.items)) return;
  let added = 0;
  payload.items.forEach((item) => {
    if (!item || !item.path) return;
    if (fs.results.some((x) => x.path === item.path)) return;
    fs.results.push(item);
    added += 1;
  });
  if (typeof payload.total === 'number') fs.hits = Math.max(fs.hits, payload.total);
  if (added && fs.open) scheduleFsRender(true);
}

function onFsProgress(payload) {
  if (!payload || !fs.running) return;
  fs.scanned = Number(payload.scanned) || 0;
  fs.hits = Number(payload.hits) || 0;
  fs.elapsedMs = Number(payload.elapsedMs) || 0;
  if (fs.open) fsStat.textContent = T('fs.progress', { n: fs.scanned, m: fs.hits });
}

function onFsDone(payload) {
  fs.running = false;
  fs.done = true;
  fs.canceled = !!(payload && payload.canceled);
  fs.truncated = !!(payload && payload.truncated);
  fs.errors = (payload && Array.isArray(payload.errors)) ? payload.errors : [];
  fs.scanned = Number(payload && payload.scanned) || fs.scanned;
  fs.elapsedMs = Number(payload && payload.elapsedMs) || fs.elapsedMs;
  petTaskEnd(fs.canceled ? null : true);

  // 用户中途收了气泡：只在球边提示结果数量，不强行弹回面板
  if (!fs.open) {
    if (fs.results.length) {
      showMsg(T('fs.doneToast', { n: fs.results.length }), 2600);
    } else {
      showMsg(T('fs.noResultToast'), 2600);
    }
    return;
  }

  renderFs();
  fsLayout();
}

fsStart.addEventListener('click', (e) => {
  e.stopPropagation();
  if (fs.running) stopFsSearch();
  else startFsSearch();
});

fsQuery.addEventListener('input', () => {
  if (fs.fail) {
    fs.fail = '';
    renderFs();
  }
  fsStart.disabled = !fs.running && !fsQuery.value.trim();
});

fsNetPath.addEventListener('input', () => {
  if (fs.running) return;
  // 换了来源文件夹，旧结果不再对应当前来源
  fsResetResults();
  scheduleFsRender(false);
});

fsQuery.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  e.preventDefault();
  if (!fs.running) startFsSearch();
});

fsNetPath.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  e.preventDefault();
  if (!fs.running) startFsSearch();
});

fsNetPick.addEventListener('click', (e) => {
  e.stopPropagation();
  pickFsFolder();
});

fsClose.addEventListener('click', (e) => {
  e.stopPropagation();
  hideFsPanel(true);
});

try {
  window.__TAURI__.event.listen('fs-open', () => { openFsPanel(); });
  window.__TAURI__.event.listen('fs-batch', (e) => onFsBatch(e.payload));
  window.__TAURI__.event.listen('fs-progress', (e) => onFsProgress(e.payload));
  window.__TAURI__.event.listen('fs-done', (e) => onFsDone(e.payload));
} catch (err) {
  console.error('文件查找事件监听注册失败', err);
}

// ===== 文件粉碎：资源管理器右键 → 悬浮球气泡确认 → 随机覆盖后删除 =====
// 右键菜单（HKCU 静态动词）只把路径带进来、永远不直接删；用户在气泡里点
// 「开始粉碎」才动手：逐个文件用随机数据覆盖再删除，被占用时结束占用进程重试。

const shredBubble = document.getElementById('shredBubble');
const shredTitle = document.getElementById('shredTitle');
const shredClose = document.getElementById('shredClose');
const shredList = document.getElementById('shredList');
const shredWarn = document.getElementById('shredWarn');
const shredOptRow = document.getElementById('shredOptRow');
const shredKillLocks = document.getElementById('shredKillLocks');
const shredActions = document.getElementById('shredActions');
const shredStat = document.getElementById('shredStat');
const shredStart = document.getElementById('shredStart');
const shredRun = document.getElementById('shredRun');
const shredRunName = document.getElementById('shredRunName');
const shredRunFill = document.getElementById('shredRunFill');
const shredRunLabel = document.getElementById('shredRunLabel');
const shredRunPct = document.getElementById('shredRunPct');
const shredCancel = document.getElementById('shredCancel');
const shredDone = document.getElementById('shredDone');
const shredDoneMsg = document.getElementById('shredDoneMsg');
const shredDoneNote = document.getElementById('shredDoneNote');
const shredDoneList = document.getElementById('shredDoneList');
const shredAgain = document.getElementById('shredAgain');

const SHRED_W = 380;          // 与其它面板同一套窗口宽度
const SHRED_MAX_H = 508;      // 主窗口 620，扣掉 112 的底部偏移
const SHRED_LIST_MAX = 20;    // 列表最多显示 20 项，再多靠标题里的数量

const shred = {
  open: false,
  stage: 'confirm',   // confirm | running | done
  paths: [],          // 待粉碎的路径
  items: [],          // shred_inspect 返回的详情
  running: false,
  percent: 0,
  current: '',
  doneFiles: 0,
  filesTotal: 0,
  lastDone: 0,      // 已覆盖字节（进度文案用）
  lastTotal: 0,     // 总字节
  summary: null,
  lastH: 0,
};

async function shredLayout() {
  clearTimeout(shredBubble._hideTimer);
  shredBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(SHRED_MAX_H), Math.max(160, shredBubble.offsetHeight));
  shred.lastH = h;
  await resizeNow(SHRED_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (shred.open) bubbleShow(shredBubble);
  });
}

function hideShredPanel(force) {
  if (!shred.open) return;
  if (!canHidePanel('shred', force)) return;
  shred.open = false;
  bubbleHide(shredBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function shredSize(bytes) {
  const n = Number(bytes) || 0;
  if (n >= 1024 * 1024 * 1024) return (n / 1024 / 1024 / 1024).toFixed(2) + ' GB';
  if (n >= 1024 * 1024) return (n / 1024 / 1024).toFixed(1) + ' MB';
  if (n >= 1024) return (n / 1024).toFixed(1) + ' KB';
  return n + ' B';
}

function shredItemMeta(item) {
  if (item.error) return T('shred.badPath', { err: item.error });
  const files = Number(item.files) || 0;
  if (item.isDir && !files) return T('shred.itemEmpty');
  if (item.isDir) return T('shred.itemDir', { files, size: shredSize(item.size) });
  return shredSize(item.size);
}

function renderShred() {
  const confirm = shred.stage === 'confirm';
  shredTitle.textContent = shred.paths.length > 1
    ? T('shred.titleCount', { n: shred.paths.length })
    : T('shred.title');

  shredList.classList.toggle('hidden', !confirm);
  shredWarn.classList.toggle('hidden', !confirm);
  shredOptRow.classList.toggle('hidden', !confirm);
  shredActions.classList.toggle('hidden', !confirm);
  shredRun.classList.toggle('hidden', shred.stage !== 'running');
  shredDone.classList.toggle('hidden', shred.stage !== 'done');

  if (confirm) {
    shredList.innerHTML = '';
    shred.items.slice(0, SHRED_LIST_MAX).forEach((item) => {
      const row = document.createElement('div');
      row.className = 'shred-item';
      row.title = item.path;

      const main = document.createElement('div');
      main.className = 'shred-item-main';

      const name = document.createElement('span');
      name.className = 'shred-item-name';
      name.textContent = item.name;

      const meta = document.createElement('span');
      meta.className = 'shred-item-meta' + (item.error ? ' bad' : '');
      meta.textContent = shredItemMeta(item);

      main.append(name, meta);

      const remove = document.createElement('button');
      remove.className = 'shred-remove';
      remove.textContent = '×';
      remove.title = T('docs.remove');
      remove.addEventListener('click', (e) => {
        e.stopPropagation();
        shredRemove(item.path);
      });

      row.append(main, remove);
      shredList.appendChild(row);
    });

    const good = shred.items.filter((it) => it.exists && !it.error);
    const totalBytes = good.reduce((a, it) => a + (Number(it.size) || 0), 0);
    const totalFiles = good.reduce((a, it) => a + (Number(it.files) || 0), 0);
    shredStat.textContent = good.length
      ? T('shred.item', { files: totalFiles, size: shredSize(totalBytes) })
      : '';

    const dirs = good.filter((it) => it.isDir).length;
    shredWarn.textContent = T('shred.warnOne') + (dirs ? ' ' + T('shred.warnDir', { n: dirs }) : '');
    shredWarn.title = T('shred.killTip');

    shredStart.disabled = !good.length;
  } else if (shred.stage === 'running') {
    const pct = Math.max(0, Math.min(100, Number(shred.percent) || 0));
    shredRunName.textContent = shred.current || T('shred.running');
    shredRunFill.style.width = pct + '%';
    shredRunLabel.textContent = T('shred.progress', {
      filesDone: shred.doneFiles,
      filesTotal: shred.filesTotal,
      done: shredSize(shred.lastDone),
      total: shredSize(shred.lastTotal),
    });
    shredRunPct.textContent = pct + '%';
  } else if (shred.stage === 'done' && shred.summary) {
    const s = shred.summary;
    const files = Number(s.okFiles) || 0;
    const dirs = Number(s.okDirs) || 0;
    const failed = Number(s.failed) || 0;

    if (s.canceled) {
      shredDoneMsg.textContent = T('shred.canceled');
    } else if (failed) {
      shredDoneMsg.textContent = T('shred.doneFail', { files, failed });
    } else {
      shredDoneMsg.textContent = T('shred.done', { files, dirs, size: shredSize(s.freed) });
    }

    const notes = [];
    if (s.killed && s.killed.length) notes.push(T('shred.killed', { names: s.killed.join(', ') }));
    if (s.reboot && s.reboot.length) notes.push(T('shred.reboot', { n: s.reboot.length }));
    shredDoneNote.textContent = notes.join('\n');
    shredDoneNote.classList.toggle('hidden', !notes.length);
    shredDoneNote.classList.toggle('multiline', !!notes.length);

    shredDoneList.innerHTML = '';
    (s.failedItems || []).forEach((text) => {
      const row = document.createElement('div');
      row.className = 'fs-result';
      const line = document.createElement('span');
      line.className = 'fs-result-name';
      line.textContent = text;
      row.appendChild(line);
      shredDoneList.appendChild(row);
    });
  }
}

async function shredInspect() {
  if (!shred.paths.length) {
    shred.items = [];
    renderShred();
    await shredLayout();
    return;
  }
  try {
    const items = await invoke('shred_inspect', { paths: shred.paths });
    shred.items = Array.isArray(items) ? items : [];
  } catch (err) {
    shred.items = shred.paths.map((p) => ({
      path: p,
      name: p.split(/[\\/]/).pop() || p,
      isDir: false,
      size: 0,
      files: 0,
      exists: true,
      error: String(err),
    }));
  }
  if (!shred.open) return;
  renderShred();
  await shredLayout();
}

async function openShredPanel(paths) {
  if (shred.running) {
    showMsg(T('shred.running'), 2200);
    return;
  }
  const incoming = (paths || []).slice();

  // 多选时资源管理器会一项拉起一次进程：确认页已经开着就把新路径并进列表，
  // 不要用最后一项覆盖前面已经收到的。
  if (shred.open && shred.stage === 'confirm') {
    const merged = shred.paths.slice();
    incoming.forEach((p) => {
      if (!merged.some((x) => x.toLowerCase() === p.toLowerCase())) merged.push(p);
    });
    shred.paths = merged;
    await shredInspect();
    return;
  }

  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('shred');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);

  shred.open = true;
  shred.stage = 'confirm';
  shred.summary = null;
  shred.running = false;
  shred.items = [];
  const uniq = [];
  incoming.forEach((p) => {
    if (!uniq.some((x) => x.toLowerCase() === p.toLowerCase())) uniq.push(p);
  });
  shred.paths = uniq;
  shredStart.disabled = true;
  shredStat.textContent = '';
  renderShred();
  await shredLayout();
  await shredInspect();
}

/// 后端在右键点击时已把路径入队（见 shred::stage_and_open）。
/// 多选会连续来好几个请求：用一条 promise 串起来，避免并发弹出 / 互相覆盖列表。
let shredChain = Promise.resolve();

function pullShredPending() {
  shredChain = shredChain
    .then(async () => {
      const pending = (await invoke('shred_take_pending')) || [];
      if (!pending.length) return;
      await openShredPanel(pending);
    })
    .catch((err) => {
      console.error('读取待粉碎路径失败', err);
    });
  return shredChain;
}

function shredRemove(path) {
  if (shred.running) return;
  shred.paths = shred.paths.filter((p) => p !== path);
  shred.items = shred.items.filter((it) => it.path !== path);
  renderShred();
  shredLayout();
}

async function startShred() {
  if (shred.running || !shred.paths.length) return;
  shred.running = true;
  shred.stage = 'running';
  shred.percent = 0;
  shred.current = '';
  shred.doneFiles = 0;
  shred.filesTotal = 0;
  shred.lastDone = 0;
  shred.lastTotal = 0;
  renderShred();
  await shredLayout();
  petTaskStart();
  try {
    await invoke('shred_start', {
      req: { paths: shred.paths, killLocks: !!shredKillLocks.checked },
    });
  } catch (err) {
    shred.running = false;
    shred.stage = 'confirm';
    petTaskEnd(false);
    renderShred();
    await shredLayout();
    showMsg(T('shred.failedToast', { err: String(err) }), 2600);
  }
}

async function stopShred() {
  shredRunLabel.textContent = T('shred.canceling');
  try {
    await invoke('shred_cancel');
  } catch (err) {
    console.error('取消粉碎失败', err);
  }
}

function onShredProgress(payload) {
  if (!payload) return;
  shred.percent = Number(payload.percent) || 0;
  shred.current = String(payload.current || '');
  shred.doneFiles = Number(payload.filesDone) || 0;
  shred.filesTotal = Number(payload.filesTotal) || 0;
  shred.lastDone = Number(payload.done) || 0;
  shred.lastTotal = Number(payload.total) || 0;
  if (!shred.open || shred.stage !== 'running') return;
  const pct = Math.max(0, Math.min(100, shred.percent));
  shredRunName.textContent = shred.current || T('shred.running');
  shredRunFill.style.width = pct + '%';
  shredRunLabel.textContent = T('shred.progress', {
    filesDone: shred.doneFiles,
    filesTotal: shred.filesTotal,
    done: shredSize(shred.lastDone),
    total: shredSize(shred.lastTotal),
  });
  shredRunPct.textContent = pct + '%';
}

function onShredDone(payload) {
  shred.running = false;
  shred.summary = payload || null;
  shred.stage = 'done';
  shred.percent = 100;
  const s = payload || {};
  petTaskEnd(s.canceled ? null : ((Number(s.failed) || 0) > 0 ? false : true));
  if (!shred.open) {
    if (s.canceled) showMsg(T('shred.canceled'), 2600);
    else showMsg(T('shred.doneToast', { files: Number(s.okFiles) || 0, size: shredSize(s.freed) }), 2600);
    return;
  }
  renderShred();
  shredLayout();
}

shredStart.addEventListener('click', (e) => {
  e.stopPropagation();
  startShred();
});

shredCancel.addEventListener('click', (e) => {
  e.stopPropagation();
  stopShred();
});

shredClose.addEventListener('click', (e) => {
  e.stopPropagation();
  hideShredPanel(true);
});

shredAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  hideShredPanel(true);
  showMsg(T('shred.againToast'), 2600);
});

try {
  window.__TAURI__.event.listen('shred-open', () => { pullShredPending(); });
  window.__TAURI__.event.listen('shred-progress', (e) => onShredProgress(e.payload));
  window.__TAURI__.event.listen('shred-done', (e) => onShredDone(e.payload));
} catch (err) {
  console.error('文件粉碎事件监听注册失败', err);
}

let dragAccepting = false;

function enterAccept() {
  if (dragAccepting) return;
  dragAccepting = true;
  clearTimeout(idleTimer);
  clearTimeout(drowsyTimer);
  if (sleeping || waking) { sleeping = false; waking = false; }
  // 文件悬停在球上时固定为「检索资料」(emotion-ball 40)，直到 drag-leave / drop
  showMood('40', true);
}

function leaveAccept(keepMood = false) {
  dragAccepting = false;
  if (keepMood) {
    // 文件已收下、文档气泡要接棒：保持「检索资料」，等面板收起再恢复
    showMood('40', true);
    clearTimeout(idleTimer);
    clearTimeout(drowsyTimer);
    return;
  }
  clearMood();
  resetIdleTimer();
}

// 后端处理任务的状态（忙碌 / 空闲 / 出错）
// ===== 屏幕亮度：每台显示器一条亮度（硬件 DDC/CI 优先，失败降级软件调暗）+ 一条色温 =====
const dispBubble = document.getElementById('dispBubble');
const dispClose = document.getElementById('dispClose');
const dispScreens = document.getElementById('dispScreens');
const dispBri = document.getElementById('dispBri');
const dispBriVal = document.getElementById('dispBriVal');
const dispTone = document.getElementById('dispTone');
const dispToneVal = document.getElementById('dispToneVal');
const dispDay = document.getElementById('dispDay');
const dispRead = document.getElementById('dispRead');
const dispNight = document.getElementById('dispNight');
const dispHint = document.getElementById('dispHint');
const dispResetBtn = document.getElementById('dispReset');
const dispDone = document.getElementById('dispDone');

// 窗口可见区域宽度 = 气泡宽 330 + 右侧贴边 22 + 阴影余量 6。
// 注意别再直接照抄气泡宽度：贴边那 22px 必须算进来，否则气泡左边会被窗口挖掉的
// 区域裁掉一窄条（之前其它面板踩的就是这个坑）。
const DISP_W = 358;
const DISP_MAX_H = 508; // 与其它工具气泡一致：主窗口 620，扣掉底部偏移与留白

const disp = {
  open: false,
  sel: 0,
  screens: [], // { index, device, primary, width, height, hardware, brightness, tone }
};

let dispTimer = 0;
let dispBusy = false;      // DDC/CI 是阻塞调用，同一时刻只下发一条
let dispPending = null;    // 排队中的下一次下发（只关心是否要落盘）

function toneKelvin(tone) {
  const t = Math.max(0, Math.min(100, Number(tone) || 0));
  return Math.round(6500 - 32 * t);
}

async function dispLayout() {
  clearTimeout(dispBubble._hideTimer);
  dispBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(DISP_MAX_H), Math.max(150, dispBubble.offsetHeight));
  await resizeNow(DISP_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (disp.open) bubbleShow(dispBubble);
  });
}

function renderDisp() {
  dispScreens.innerHTML = '';
  disp.screens.forEach((s, i) => {
    const b = document.createElement('button');
    b.className = 'chip' + (i === disp.sel ? ' active' : '');
    const name = s.primary ? T('disp.primary') : T('disp.screen', { n: i + 1 });
    b.textContent = `${name} ${s.width}×${s.height}`;
    b.addEventListener('click', (e) => {
      e.stopPropagation();
      // 切换前先把当前这块屏还没落盘的改动写掉，否则调完 A 屏切到 B 屏会丢
      const cur = disp.screens[disp.sel];
      if (cur && i !== disp.sel) {
        clearTimeout(dispTimer);
        invoke('display_apply', {
          index: cur.index,
          brightness: Number(dispBri.value),
          tone: Number(dispTone.value),
          save: true,
        }).catch(() => {});
      }
      disp.sel = i;
      renderDisp();
    });
    dispScreens.appendChild(b);
  });

  const s = disp.screens[disp.sel];
  if (!s) {
    dispBri.disabled = true;
    dispTone.disabled = true;
    dispBriVal.textContent = '—';
    dispToneVal.textContent = '—';
    dispHint.textContent = T('disp.empty');
    return;
  }
  dispBri.disabled = false;
  dispTone.disabled = false;
  dispBri.value = String(s.brightness);
  dispTone.value = String(s.tone);
  dispBriVal.textContent = `${s.brightness}%`;
  dispToneVal.textContent = `${toneKelvin(s.tone)}K`;
  dispHint.textContent = s.hardware ? T('disp.hardware') : T('disp.software');
}

async function dispApplyNow(save) {
  const s = disp.screens[disp.sel];
  if (!s) return;
  const brightness = Number(dispBri.value);
  const tone = Number(dispTone.value);
  s.brightness = brightness;
  s.tone = tone;
  try {
    const out = await invoke('display_apply', { index: s.index, brightness, tone, save });
    if (out && typeof out.hardware === 'boolean' && out.hardware !== s.hardware) {
      s.hardware = out.hardware;
      if (disp.open) dispHint.textContent = s.hardware ? T('disp.hardware') : T('disp.software');
    }
  } catch (err) {
    // 拖动中的偶发失败（显示器句柄失效等）不打断体验，松手那一次才提示
    if (save && disp.open) dispHint.textContent = T('disp.failed', { err: String(err) });
  }
}

function dispPush(save) {
  if (dispBusy) {
    dispPending = { save: save || (dispPending && dispPending.save) };
    return;
  }
  dispBusy = true;
  dispApplyNow(save).finally(() => {
    dispBusy = false;
    if (dispPending) {
      const p = dispPending;
      dispPending = null;
      dispPush(p.save);
    }
  });
}

/// 拖动中节流下发（软件路径才需要即时反馈），松手立刻下发并落盘
function dispKick(save) {
  clearTimeout(dispTimer);
  if (save) {
    dispPush(true);
    return;
  }
  dispTimer = setTimeout(() => dispPush(false), 110);
}

async function dispRefresh(keepSel) {
  let list = [];
  try {
    list = await invoke('display_screens');
  } catch (err) {
    console.error('枚举显示器失败', err);
  }
  disp.screens = (list || []).map((s) => ({
    index: s.index,
    device: s.device,
    primary: !!s.primary,
    width: s.width,
    height: s.height,
    hardware: !!s.hardware,
    brightness: s.brightness,
    tone: s.tone,
  }));
  if (!disp.screens.length || !keepSel || disp.sel >= disp.screens.length) disp.sel = 0;
  renderDisp();
}

async function openDispPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('disp');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  disp.open = true;
  dispHint.textContent = '';
  await dispRefresh(true);
  if (seq !== toolOpenSeq) return;
  await dispLayout();
}

function hideDispPanel(force) {
  if (!disp.open) return;
  if (!canHidePanel('disp', force)) return;
  disp.open = false;
  clearTimeout(dispTimer);
  bubbleHide(dispBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

async function dispPreset(brightness, tone) {
  const s = disp.screens[disp.sel];
  if (!s) return;
  clearTimeout(dispTimer);
  dispBri.value = String(brightness);
  dispTone.value = String(tone);
  s.brightness = brightness;
  s.tone = tone;
  dispBriVal.textContent = `${brightness}%`;
  dispToneVal.textContent = `${toneKelvin(tone)}K`;
  try {
    await invoke('display_apply', { index: s.index, brightness, tone, save: true });
  } catch (err) {
    dispHint.textContent = T('disp.failed', { err: String(err) });
  }
}

dispBri.addEventListener('input', (e) => {
  e.stopPropagation();
  dispBriVal.textContent = `${dispBri.value}%`;
  dispKick(false);
});
dispBri.addEventListener('change', (e) => {
  e.stopPropagation();
  dispKick(true);
});
dispTone.addEventListener('input', (e) => {
  e.stopPropagation();
  dispToneVal.textContent = `${toneKelvin(dispTone.value)}K`;
  dispKick(false);
});
dispTone.addEventListener('change', (e) => {
  e.stopPropagation();
  dispKick(true);
});
dispDay.addEventListener('click', (e) => { e.stopPropagation(); dispPreset(100, 0); });
dispRead.addEventListener('click', (e) => { e.stopPropagation(); dispPreset(75, 40); });
dispNight.addEventListener('click', (e) => { e.stopPropagation(); dispPreset(45, 75); });
dispResetBtn.addEventListener('click', async (e) => {
  e.stopPropagation();
  const s = disp.screens[disp.sel];
  try {
    await invoke('display_reset', { index: s ? s.index : null });
  } catch (err) {
    dispHint.textContent = T('disp.failed', { err: String(err) });
  }
  await dispRefresh(true);
});
dispDone.addEventListener('click', (e) => { e.stopPropagation(); hideDispPanel(true); });
dispClose.addEventListener('click', (e) => { e.stopPropagation(); hideDispPanel(true); });

try {
  window.__TAURI__.event.listen('disp-open', () => { openDispPanel(); });
} catch (err) {
  console.error('屏幕亮度事件监听注册失败', err);
}

window.__TAURI__.event.listen('docs-mood', (e) => {
  const mood = e.payload;
  if (mood === 'busy') {
    showMood('32', true); // 处理中：常驻「忙碌」表情，避免随机表情打断
    resetIdleTimer();
  } else if (mood === 'err') {
    showMood('12', false, 2500); // 失落
  } else {
    showMood('10', false, 1500); // 完成：开心一下
    resetIdleTimer();
  }
});

// ===== 窗口尺寸自校准 =====
// 正常情况下系统缩放多少，CSS 视口都是 420×620。但有的机器（DPI 虚拟化、
// 兼容性设置里的「替代高 DPI 缩放行为」、页面缩放叠加）窗口物理尺寸没跟着放大，
// WebView2 却按真实渲染比例绘制，CSS 视口被压到 300 出头 —— 固定宽度、右侧贴边的
// 气泡就会从左侧溢出，被 body 的 overflow:hidden 裁掉。
//
// 校正不猜比例：把「当前物理尺寸 × 设计CSS ÷ 当前CSS」交给后端（一次就能收敛）。
// 不用 devicePixelRatio，它可能只反映系统缩放，而实际渲染还叠加了页面缩放。
async function fitWindowToDesign() {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  for (let attempt = 0; attempt < 4; attempt++) {
    const cw = window.innerWidth;
    const ch = window.innerHeight;
    if (Math.abs(cw - DESIGN_W) <= 1 && Math.abs(ch - DESIGN_H) <= 1) break;
    try {
      await window.__TAURI__.core.invoke('window_fit', {
        w: DESIGN_W,
        h: DESIGN_H,
        cssW: cw,
        cssH: ch,
      });
    } catch (err) {
      console.error('窗口尺寸校准失败', err);
      break;
    }
    await sleep(80); // 等尺寸真正生效，否则读到的还是旧视口
    // 窗口改了但视口一点没动：这台机器不接受这种改法，别再空转，交给 CSS 兜底
    if (window.innerWidth === cw && window.innerHeight === ch) break;
  }
  // 视口已定，按实测布局把窗口可见区域定下来（形状之外既不绘制也不接收鼠标）
  try {
    await pushHitShapes();
  } catch (err) {
    console.error('裁剪区域重算失败', err);
  }
  const cw = window.innerWidth;
  const ch = window.innerHeight;
  if (Math.abs(cw - DESIGN_W) > 1 || Math.abs(ch - DESIGN_H) > 1) {
    console.warn(`窗口视口未能对齐设计尺寸：${cw}×${ch}（期望 ${DESIGN_W}×${DESIGN_H}），已交给 CSS 兜底`);
  }
}

fitWindowToDesign().catch((err) => console.error('窗口尺寸校准异常', err));

// 所有函数声明完成后按配置落定界面语言与悬浮球外观（默认中文、米白 64px），
// 再检查是否有右键菜单带进来的粉碎路径（本次可能是从资源管理器拉起的）。
loadUiConfig().then(() => {
  setTimeout(() => { if (!shred.open) pullShredPending(); }, 150);
});

// ===== 翻译气泡：文本 / 文档 → 目标语种（源语言自动识别）→ 结果 =====
// 所有请求都打到自建服务端（dpt-server），百度凭证只存在服务器 .env 里。
const trBubble = document.getElementById('trBubble');
const trClose = document.getElementById('trClose');
const trSeg = document.getElementById('trSeg');
const trModeText = document.getElementById('trModeText');
const trModeDoc = document.getElementById('trModeDoc');
const trLangs = document.getElementById('trLangs');
const trTextWrap = document.getElementById('trTextWrap');
const trInput = document.getElementById('trInput');
const trDocWrap = document.getElementById('trDocWrap');
const trDocName = document.getElementById('trDocName');
const trDocPick = document.getElementById('trDocPick');
const trDocHint = document.getElementById('trDocHint');
const trRun = document.getElementById('trRun');
const trRunFill = document.getElementById('trRunFill');
const trRunLabel = document.getElementById('trRunLabel');
const trRunPct = document.getElementById('trRunPct');
const trStat = document.getElementById('trStat');
const trActions = document.getElementById('trActions');
const trStart = document.getElementById('trStart');
const trResult = document.getElementById('trResult');
const trResultText = document.getElementById('trResultText');
const trCopy = document.getElementById('trCopy');
const trCopyTip = document.getElementById('trCopyTip');
const trRetry = document.getElementById('trRetry');
const trDone = document.getElementById('trDone');
const trDoneMsg = document.getElementById('trDoneMsg');
const trOpenDir = document.getElementById('trOpenDir');
const trAgain = document.getElementById('trAgain');
const trHistory = document.getElementById('trHistory');
const trHistoryCount = document.getElementById('trHistoryCount');
const trHistoryList = document.getElementById('trHistoryList');
const trHistoryToggle = document.getElementById('trHistoryToggle');
const trHistoryToggleText = document.getElementById('trHistoryToggleText');

const TR_W = 400;          // 与其它气泡一致：窗口宽 400（气泡 360 + 右侧边距）
const TR_MAX_H = 508;      // 主窗口 620 扣掉底部偏移
const TR_DOC_EXT = ['doc', 'docx', 'pdf', 'ppt', 'pptx', 'xls', 'xlsx', 'txt', 'html', 'htm', 'xml'];
// 目标语种：与产品约定的 14 项一致；源语言一律自动检测
const TR_LANGS = [
  ['zh', '简体中文', 'Chinese (Simplified)'],
  ['cht', '繁体中文', 'Chinese (Traditional)'],
  ['en', '英语', 'English'],
  ['vie', '越南语', 'Vietnamese'],
  ['th', '泰语', 'Thai'],
  ['ru', '俄语', 'Russian'],
  ['jp', '日语', 'Japanese'],
  ['pt', '葡萄牙语', 'Portuguese'],
  ['spa', '西班牙语', 'Spanish'],
  ['id', '印尼语', 'Indonesian'],
  ['de', '德语', 'German'],
  ['it', '意大利语', 'Italian'],
  ['fra', '法语', 'French'],
  ['kor', '韩语', 'Korean'],
];

const trState = {
  open: false,
  mode: 'text',      // 'text' | 'doc'
  to: (window.I18N && I18N.isEn()) ? 'zh' : 'en',
  docPath: '',
  docName: '',
  running: false,
  text: '',
  err: '',
  progress: 0,
  donePath: '',
  pollTimer: 0,
  lastH: 0,
  historyOpen: false,  // 翻译历史默认收起，点标题右侧「展开」才铺开
};

// ===== 翻译历史（仅本机 localStorage，不上传数据库） =====
// 只记录文本翻译：{ to, src, out, ts }，最新在前，最多保留 TR_HISTORY_MAX 条
const TR_HISTORY_KEY = 'dpt.translate.history.v1';
const TR_HISTORY_MAX = 30;

function trHistoryLoad() {
  try {
    const raw = localStorage.getItem(TR_HISTORY_KEY);
    const list = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(list)) return [];
    return list
      .filter((it) => it && typeof it.src === 'string' && typeof it.out === 'string')
      .slice(0, TR_HISTORY_MAX);
  } catch (err) {
    console.error('读取翻译历史失败', err);
    return [];
  }
}

function trHistorySave(list) {
  try {
    localStorage.setItem(TR_HISTORY_KEY, JSON.stringify(list.slice(0, TR_HISTORY_MAX)));
  } catch (err) {
    console.error('保存翻译历史失败', err);
  }
}

function trLangLabel(code) {
  const en = window.I18N ? I18N.isEn() : false;
  const hit = TR_LANGS.find(([c]) => c === code);
  if (!hit) return code || '';
  return en ? hit[2] : hit[1];
}

function trHistoryTime(ts) {
  const d = new Date(ts || Date.now());
  if (Number.isNaN(d.getTime())) return '';
  const now = new Date();
  const p = (n) => String(n).padStart(2, '0');
  const sameDay = d.getFullYear() === now.getFullYear()
    && d.getMonth() === now.getMonth()
    && d.getDate() === now.getDate();
  return sameDay ? p(d.getHours()) + ':' + p(d.getMinutes()) : (d.getMonth() + 1) + '/' + d.getDate();
}

/// 文本翻译成功后记一条；同一条（目标语种 + 原文 + 译文）不重复记，只顶到最前
function trHistoryAdd(src, out) {
  const text = String(src || '');
  const result = String(out || '');
  if (!text.trim() || !result.trim()) return;
  const item = { to: trState.to, src: text, out: result, ts: Date.now() };
  const list = trHistoryLoad().filter((it) => !(it.to === item.to && it.src === item.src && it.out === item.out));
  list.unshift(item);
  trHistorySave(list);
}

function trRenderHistory() {
  const list = trHistoryLoad();
  trHistory.classList.toggle('hidden', !list.length);
  trHistoryCount.textContent = list.length ? String(list.length) : '';
  // 默认收起：只有点了「展开」才显示列表；收起时整块只剩一行标题 + 数量
  const open = trState.historyOpen && list.length > 0;
  trHistoryList.classList.toggle('hidden', !open);
  trHistoryToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
  trHistoryToggleText.textContent = open ? T('tr.historyCollapse') : T('tr.historyExpand');
  trHistoryList.innerHTML = '';
  list.forEach((it) => {
    const row = document.createElement('div');
    row.className = 'tr-history-item';

    const main = document.createElement('div');
    main.className = 'tr-history-main';

    const meta = document.createElement('div');
    meta.className = 'tr-history-meta';
    const lang = document.createElement('span');
    lang.className = 'tr-history-lang';
    lang.textContent = trLangLabel(it.to);
    const time = document.createElement('span');
    time.className = 'tr-history-time';
    time.textContent = trHistoryTime(it.ts);
    meta.appendChild(lang);
    meta.appendChild(time);

    const src = document.createElement('div');
    src.className = 'tr-history-src';
    src.textContent = it.src;
    src.title = it.src;

    const out = document.createElement('div');
    out.className = 'tr-history-out';
    out.textContent = it.out;
    out.title = it.out;

    main.appendChild(meta);
    main.appendChild(src);
    main.appendChild(out);

    const copy = document.createElement('button');
    copy.className = 'link-btn tr-history-copy';
    copy.textContent = T('tr.copy');
    copy.addEventListener('click', async (e) => {
      e.stopPropagation();
      try {
        await navigator.clipboard.writeText(it.out || '');
        copy.textContent = T('tr.copied');
        copy.classList.add('copied');
        setTimeout(() => {
          copy.textContent = T('tr.copy');
          copy.classList.remove('copied');
        }, 1500);
      } catch (err) {
        console.error('复制历史译文失败', err);
      }
    });

    row.appendChild(main);
    row.appendChild(copy);
    trHistoryList.appendChild(row);
  });
}

// 历史记录展开 / 收起：只切列表显隐，气泡高度跟着内容自适应（内容区超过上限时内部滚动）
trHistoryToggle.addEventListener('click', (e) => {
  e.stopPropagation();
  trState.historyOpen = !trState.historyOpen;
  trRenderHistory();
  trLayout();
});


function trExtOf(name) {
  const s = String(name || '');
  const i = s.lastIndexOf('.');
  return i >= 0 ? s.slice(i + 1).toLowerCase() : '';
}

function trBuildLangs() {
  const en = window.I18N ? I18N.isEn() : false;
  trLangs.innerHTML = '';
  TR_LANGS.forEach(([code, zh, enLabel]) => {
    const b = document.createElement('button');
    b.className = 'chip' + (code === trState.to ? ' active' : '');
    b.dataset.code = code;
    b.textContent = en ? enLabel : zh;
    b.addEventListener('click', () => {
      if (trState.running) return;
      trState.to = code;
      trBuildLangs();
    });
    trLangs.appendChild(b);
  });
}

function trStatText() {
  if (trState.mode === 'text') {
    const n = trInput.value.trim().length;
    return n ? T('tr.chars', { n }) + ' · ' + T('tr.srcAuto') : T('tr.srcAuto');
  }
  if (trState.mode === 'doc') {
    if (!trState.docPath) return T('tr.docHint');
    return trExtOf(trState.docName).toUpperCase() + ' · ' + T('tr.srcAuto');
  }
  return '';
}

function trRender() {
  const mode = trState.mode === 'doc' ? 'doc' : 'text';
  trState.mode = mode;
  // 滑块开关：只挪白色滑块 + 换下面的内容，不重排上面已经铺好的语种
  trSeg.dataset.mode = mode;
  trModeText.classList.toggle('active', mode === 'text');
  trModeDoc.classList.toggle('active', mode === 'doc');

  // 文本模式出结果后把输入框换成译文，避免「输入框 + 长译文」把气泡撑出可视区
  const textSettled = mode === 'text' && !trState.running && (!!trState.text || !!trState.err);
  trTextWrap.classList.toggle('hidden', mode !== 'text' || textSettled);
  trActions.classList.toggle('hidden', textSettled);
  trDocWrap.classList.toggle('hidden', mode !== 'doc');
  trDocName.textContent = trState.docName || T('tr.docNone');
  trDocPick.disabled = trState.running;
  trDocPick.textContent = T('tr.pick');
  trInput.disabled = trState.running;
  trInput.placeholder = T('tr.placeholder');

  trStart.disabled = trState.running || (trState.mode === 'text' ? !trInput.value.trim() : !trState.docPath);
  trStart.textContent = trState.running
    ? (trState.mode === 'doc' ? T('tr.uploading') : T('tr.translating'))
    : T('tr.start');
  trStat.textContent = trStatText();

  // 进度条：文档翻译才有（异步任务），文本翻译只在按钮上转文案
  const showRun = trState.running && trState.mode === 'doc';
  trRun.classList.toggle('hidden', !showRun);
  if (showRun) {
    const p = Math.max(0, Math.min(100, trState.progress || 0));
    trRunFill.style.width = p + '%';
    trRunPct.textContent = p + '%';
    trRunLabel.textContent = T('tr.waiting');
  }

  // 文本结果 / 错误
  const hasText = trState.mode === 'text' && (!!trState.text || !!trState.err);
  trResult.classList.toggle('hidden', !hasText);
  if (hasText) {
    trResultText.textContent = trState.err || trState.text;
    trResultText.style.color = trState.err ? '#d9534f' : '#333';
    trCopy.classList.toggle('hidden', !!trState.err || !trState.text);
  }

  // 文档完成
  const done = trState.mode === 'doc' && !!trState.donePath;
  trDone.classList.toggle('hidden', !done);
  if (done) trDoneMsg.textContent = T('tr.done');

  trRenderHistory();
}

async function trLayout() {
  if (!trState.open) return;
  clearTimeout(trBubble._hideTimer);
  trBubble.classList.remove('closing', 'hidden');
  // 气泡最高只能长到主窗口留给它的大小，超出的部分由 #trBody 内部滚动，
  // 否则内容一多（宠物模式 / 译文 + 历史记录）气泡上沿就会被窗口顶边裁掉
  const maxH = panelMaxH(TR_MAX_H);
  trBubble.style.maxHeight = maxH + 'px';
  const h = Math.min(maxH, Math.max(160, trBubble.offsetHeight));
  trState.lastH = h;
  await resizeNow(TR_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (trState.open) bubbleShow(trBubble);
  });
}

async function openTrPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('tr');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);
  trState.open = true;
  // 没有未完成的任务时把上一次的译文/错误清掉，回到可输入状态（模式保持上次的）
  if (!trState.running) {
    trState.err = '';
    trState.text = '';
    trState.donePath = '';
  }
  trState.historyOpen = false;   // 每次打开都回到默认的收起状态
  trBuildLangs();
  trRender();
  await trLayout();
}

function hideTrPanel(force) {
  if (!trState.open) return;
  if (!canHidePanel('tr', force)) return;
  trState.open = false;
  bubbleHide(trBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function trReset() {
  clearTimeout(trState.pollTimer);
  trState.running = false;
  trState.text = '';
  trState.err = '';
  trState.donePath = '';
  trState.progress = 0;
  if (trState.mode === 'doc') {
    trState.docPath = '';
    trState.docName = '';
  } else {
    trInput.value = '';
  }
  trRender();
  trLayout();
}

async function trPickDoc() {
  let list;
  trPickerOpen = true;
  try {
    list = await invoke('tr_pick');
  } catch (err) {
    console.error('选择文件失败', err);
    return;
  } finally {
    // 选择框是独立窗口，关掉的那一下也算「点到球外面」，留一段静默期
    trPickerOpen = false;
    trSuppressUntil = Date.now() + 1500;
  }
  if (!list || !list.length) return;
  {
    const path = list[0];
    const name = path.split(/[\\/]/).pop() || path;
    const ext = trExtOf(name);
    if (!TR_DOC_EXT.includes(ext)) {
      trState.err = T('tr.unsupported', { ext: ext || '?' });
      trState.mode = 'doc';
      trRender();
      await trLayout();
      return;
    }
    trState.docPath = path;
    trState.docName = name;
    trState.err = '';
    trState.donePath = '';
    trRender();
    await trLayout();
  }
}

async function trRunText() {
  const text = trInput.value.trim();
  if (!text) return;
  trState.running = true;
  trState.text = '';
  trState.err = '';
  petTaskStart();
  trRender();
  await trLayout();
  let petOk = false;
  try {
    const r = await invoke('tr_text', { text, to: trState.to });
    if (!r || r.ok !== true) throw new Error((r && r.message) || T('tr.noResult'));
    if (!r.text) throw new Error(T('tr.noResult'));
    trState.text = r.text;
    trHistoryAdd(text, r.text);
    petOk = true;
  } catch (err) {
    trState.err = String(err && err.message ? err.message : err);
  } finally {
    trState.running = false;
    petTaskEnd(petOk);
    trRender();
    await trLayout();
  }
}

async function trPoll(requestId) {
  const step = () => new Promise((resolve) => {
    trState.pollTimer = setTimeout(resolve, 1500);
  });
  // 最多等 30 分钟（百度侧大文档解析会久一点）
  for (let i = 0; i < 1200; i++) {
    await step();
    if (!trState.running) return;
    const s = await invoke('tr_status', { requestId });
    if (!s || s.ok !== true) throw new Error((s && s.message) || T('tr.fail'));
    if (s.status === 1) {
      trState.progress = 96;
      trRender();
      const d = await invoke('tr_download', {
        requestId,
        name: trState.docName || 'file',
        format: s.format || '',
      });
      if (!d || d.ok !== true) throw new Error((d && d.message) || T('tr.fail'));
      trState.donePath = d.path || '';
      trState.progress = 100;
      return;
    }
    if (s.status === 2) throw new Error(s.reason || T('tr.fail'));
    trState.progress = Math.min(90, (trState.progress || 10) + 4);
    trRender();
  }
  throw new Error(T('tr.fail'));
}

async function trRunDoc() {
  if (!trState.docPath) return;
  trState.running = true;
  trState.err = '';
  trState.donePath = '';
  trState.progress = 8;
  petTaskStart();
  trRender();
  await trLayout();
  let petOk = false;
  try {
    const r = await invoke('tr_doc', { path: trState.docPath, to: trState.to });
    if (!r || r.ok !== true) throw new Error((r && r.message) || T('tr.fail'));
    if (!r.requestId) throw new Error(T('tr.fail'));
    trState.progress = 12;
    trRender();
    await trPoll(String(r.requestId));
    petOk = trState.progress >= 100 && !trState.err;
  } catch (err) {
    trState.err = String(err && err.message ? err.message : err);
  } finally {
    trState.running = false;
    petTaskEnd(petOk);
    trRender();
    await trLayout();
  }
}

trModeText.addEventListener('click', (e) => {
  e.stopPropagation();
  if (trState.running || trState.mode === 'text') return;
  trState.mode = 'text';
  trState.err = '';
  trState.donePath = '';
  trRender();
  trLayout();
  setTimeout(() => trInput.focus(), 60);
});

trModeDoc.addEventListener('click', (e) => {
  e.stopPropagation();
  if (trState.running || trState.mode === 'doc') return;
  trState.mode = 'doc';
  trState.err = '';
  trState.text = '';
  trState.donePath = '';
  trRender();
  trLayout();
});

trClose.addEventListener('click', (e) => {
  e.stopPropagation();
  hideTrPanel(true);
});

trDocPick.addEventListener('click', (e) => {
  e.stopPropagation();
  trPickDoc();
});

trInput.addEventListener('input', () => {
  trStart.disabled = trState.running || !trInput.value.trim();
  trStat.textContent = trStatText();
});

trStart.addEventListener('click', (e) => {
  e.stopPropagation();
  if (trState.running) return;
  if (trState.mode === 'text') {
    if (!trInput.value.trim()) return;
    trRunText();
  } else if (trState.mode === 'doc') {
    if (!trState.docPath) return;
    trRunDoc();
  }
});

trCopy.addEventListener('click', async (e) => {
  e.stopPropagation();
  try {
    await navigator.clipboard.writeText(trState.text || '');
    trCopyTip.textContent = T('tr.copied');
    setTimeout(() => { trCopyTip.textContent = ''; }, 1500);
  } catch (err) {
    console.error('复制失败', err);
  }
});

trRetry.addEventListener('click', (e) => {
  e.stopPropagation();
  trState.text = '';
  trState.err = '';
  trRender();
  trLayout();
  setTimeout(() => trInput.focus(), 60);
});

trAgain.addEventListener('click', (e) => {
  e.stopPropagation();
  trReset();
});

trOpenDir.addEventListener('click', (e) => {
  e.stopPropagation();
  invoke('tr_open_outdir').catch((err) => console.error('打开临时文件夹失败', err));
});

window.__TAURI__.event.listen('tr-open', () => { openTrPanel(); });

// ===== 今日待办：球边气泡（月历选日 + 当日清单），数据存服务端 =====
// 不做独立窗口：Windows 上从同步命令里 build() 一个 WebView2 窗口会把主线程消息泵堵死，
// 表现就是「点一下应用整体卡死」。这里和文档工具 / 文件查找一样，全部在球边气泡里完成。
// 身份用本机激活码，接口在 dpt-server 的 /api/todo/*，今天之前的日期只读（服务端同样拒）。

const todoBubble = document.getElementById('todoBubble');
const todoClose = document.getElementById('todoClose');
const todoGrid = document.getElementById('todoGrid');
const todoMonth = document.getElementById('todoMonth');
const todoPrev = document.getElementById('todoPrev');
const todoNext = document.getElementById('todoNext');
const todoDayLabel = document.getElementById('todoDayLabel');
const todoDayStat = document.getElementById('todoDayStat');
const todoList = document.getElementById('todoList');
const todoAddRow = document.getElementById('todoAddRow');
const todoInput = document.getElementById('todoInput');
const todoAddBtn = document.getElementById('todoAddBtn');
const todoHint = document.getElementById('todoHint');
const todoFloatOn = document.getElementById('todoFloatOn');

const TODO_W = 400;         // 窗口宽：气泡 360 + 右侧边距
const TODO_MAX_H = 508;     // 与其他面板一致：主窗口 620 减掉 112 的底部偏移
const TODO_MAX_LEN = 200;   // 单条上限，和服务端 VARCHAR(500) 留足余量

const TODO_WD_ZH = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
const TODO_WD_EN = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

function todoTodayStr() {
  return todoYmd(new Date());
}

let todoReloadTimer = 0;

/// 合并短时间内的多次刷新请求（本地操作与 todo-changed 事件都会触发）
function todoReloadSoon(delay = 60) {
  clearTimeout(todoReloadTimer);
  todoReloadTimer = setTimeout(() => {
    todoReloadTimer = 0;
    todoLoadMonth();
  }, delay);
}

function todoItemsOf(day) {
  return todo.items.filter((it) => it.day === day);
}

async function todoLoadMonth() {
  if (!todo.open) return;
  const seq = ++todo.reqSeq;
  const month = todo.month;
  const [y, m] = month.split('-').map(Number);
  const from = `${month}-01`;
  const to = `${month}-${String(new Date(y, m, 0).getDate()).padStart(2, '0')}`;
  todo.loading = true;
  try {
    const list = await invoke('todo_list', { from, to });
    if (seq !== todo.reqSeq || !todo.open) return;
    todo.items = (list || []).map((it) => ({
      id: Number(it.id),
      day: String(it.day || '').slice(0, 10),
      content: String(it.content || ''),
      done: !!it.done,
    }));
    todo.err = '';
  } catch (err) {
    if (seq !== todo.reqSeq || !todo.open) return;
    todo.err = T('todo.loadFailed', { err: String(err) });
  } finally {
    if (seq === todo.reqSeq) {
      todo.loading = false;
      if (todo.open) { todoRender(); todoLayout(); }
    }
  }
}

function todoItemEl(item, readonly) {
  const row = document.createElement('div');
  row.className = 'todo-item' + (item.done ? ' done' : '');

  // 圆形勾选：未完成是空心圈，完成是蓝底实心勾 + 灰字删除线
  const check = document.createElement('button');
  check.type = 'button';
  check.className = 'todo-check';
  check.textContent = '✓';
  check.title = item.done ? T('todo.undo') : T('todo.done');
  if (readonly) {
    check.disabled = true;
  } else {
    check.addEventListener('click', (e) => {
      e.stopPropagation();
      todoToggle(item);
    });
  }

  const text = document.createElement('span');
  text.className = 'todo-text';
  text.textContent = item.content;

  row.append(check, text);

  if (!readonly) {
    // 双击整行改内容（点勾选圈 / 删除按钮时不触发）
    row.title = T('todo.dblEdit');
    row.addEventListener('dblclick', (e) => {
      if (e.target.closest('button, input')) return;
      todoStartEdit(item, row, text);
    });
    check.addEventListener('dblclick', (e) => e.stopPropagation());

    const del = document.createElement('button');
    del.type = 'button';
    del.className = 'todo-del';
    del.textContent = '×';
    del.title = T('todo.delete');
    del.addEventListener('click', (e) => {
      e.stopPropagation();
      todoRemove(item);
    });
    row.appendChild(del);
  }
  return row;
}

// 双击进入行内修改：回车保存、Esc 放弃、失焦也保存
function todoStartEdit(item, row, textEl) {
  if (row.querySelector('.todo-text-edit')) return;
  const inp = document.createElement('input');
  inp.className = 'todo-text-edit';
  inp.type = 'text';
  inp.maxLength = TODO_MAX_LEN;
  inp.value = item.content;
  row.replaceChild(inp, textEl);
  inp.focus();
  inp.select();

  let settled = false;
  const finish = (save) => {
    if (settled) return;
    settled = true;
    const val = inp.value.trim();
    if (!save || !val || val === item.content) {
      todoRender();
      return;
    }
    invoke('todo_update', { id: item.id, content: val })
      .then(() => {
        item.content = val;
        todo.err = '';
        todoRender();
        todoLayout();
      })
      .catch((err) => {
        todo.err = T('todo.updateFailed', { err: String(err) });
        todoRender();
        todoLayout();
      });
  };

  inp.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Enter') {
      e.preventDefault();
      finish(true);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      finish(false);
    }
  });
  // 输入框自己吃掉这些事件：否则会触发气泡的「点外面关闭」和拖动
  ['pointerdown', 'click', 'dblclick'].forEach((t) => {
    inp.addEventListener(t, (e) => e.stopPropagation());
  });
  inp.addEventListener('blur', () => finish(true));
}

function todoRender() {
  const en = window.I18N.isEn();
  todo.today = todoTodayStr();

  // 月份标题
  const [yy, mm] = todo.month.split('-').map(Number);
  todoMonth.textContent = T('todo.month', { y: yy, m: en ? String(mm).padStart(2, '0') : mm });

  // 月历：周一开头，6 行内排满；有内容的日期点一个小圆点
  const offset = (new Date(yy, mm - 1, 1).getDay() + 6) % 7;
  const total = new Date(yy, mm, 0).getDate();
  const cells = document.createDocumentFragment();
  for (let i = 0; i < offset; i++) {
    const blank = document.createElement('button');
    blank.type = 'button';
    blank.className = 'todo-cell blank';
    blank.disabled = true;
    cells.appendChild(blank);
  }
  for (let d = 1; d <= total; d++) {
    const dayStr = `${todo.month}-${String(d).padStart(2, '0')}`;
    const cell = document.createElement('button');
    cell.type = 'button';
    cell.className = 'todo-cell';
    cell.dataset.day = dayStr;
    cell.textContent = String(d);
    if (dayStr === todo.today) cell.classList.add('today');
    if (dayStr === todo.day) cell.classList.add('sel');
    if (dayStr < todo.today) cell.classList.add('past');
    const dayItems = todoItemsOf(dayStr);
    if (dayItems.length) {
      const dot = document.createElement('span');
      // 当天待办全部完成时圆点转淡，一眼区分「有未完成」和「已清完」
      dot.className = 'dot' + (dayItems.every((it) => it.done) ? ' done' : '');
      cell.appendChild(dot);
    }
    cells.appendChild(cell);
  }
  todoGrid.replaceChildren(cells);

  // 当日标题 + 统计
  const [dy, dm, dd] = todo.day.split('-').map(Number);
  const wd = new Date(dy, dm - 1, dd).getDay();
  const wdName = en ? TODO_WD_EN[wd] : TODO_WD_ZH[wd];
  todoDayLabel.textContent = todo.day === todo.today
    ? T('todo.dayLabelToday', { m: dm, d: dd, wd: wdName })
    : T('todo.dayLabel', { m: dm, d: dd, wd: wdName });

  const dayItems = todoItemsOf(todo.day);
  const doneCount = dayItems.filter((it) => it.done).length;
  todoDayStat.textContent = dayItems.length
    ? T('todo.stat', { total: dayItems.length, done: doneCount })
    : '';

  // 当日清单：过去的日子只读，不给勾选 / 删除
  const past = todo.day < todo.today;
  const rows = document.createDocumentFragment();
  if (!dayItems.length) {
    const empty = document.createElement('div');
    empty.className = 'todo-empty';
    empty.textContent = past
      ? T('todo.emptyPast')
      : (todo.day === todo.today ? T('todo.empty') : T('todo.emptyFuture'));
    rows.appendChild(empty);
  } else {
    dayItems.forEach((it) => rows.appendChild(todoItemEl(it, past)));
  }
  todoList.replaceChildren(rows);

  // 添加行 / 提示
  todoAddRow.classList.toggle('hidden', past);
  todoFloatOn.checked = todo.float;
  if (todo.err) todoHint.textContent = todo.err;
  else if (past) todoHint.textContent = T('todo.pastReadonly');
  else if (todo.loading) todoHint.textContent = T('todo.loading');
  else todoHint.textContent = '';
}

async function todoLayout() {
  clearTimeout(todoBubble._hideTimer);
  const wasHidden = todoBubble.classList.contains('hidden');
  todoBubble.classList.remove('closing', 'hidden');

  // 高度跟着条数变，用 0.3s 过渡：先量内容真实高度，再把上次的高度设回去当起点
  const prevH = todoBubble._h || 0;
  todoBubble.style.height = 'auto';
  // 列表默认整段铺开（不滚动）；先把极端情况留下的内联高度清掉再量
  todoList.style.maxHeight = '';
  todoList.style.overflowY = '';
  const autoH = todoBubble.offsetHeight;
  const maxH = panelMaxH(TODO_MAX_H);
  const h = Math.min(maxH, Math.max(180, autoH));

  // 条目多到超出窗口能显示的高度时才让列表自己滚，否则整段展示
  if (autoH > maxH) {
    const room = todoList.offsetHeight - (autoH - maxH);
    todoList.style.maxHeight = Math.max(60, room) + 'px';
    todoList.style.overflowY = 'auto';
  }
  todoBubble._h = h;

  if (!prevH || wasHidden) {
    todoBubble.style.height = h + 'px';        // 首次打开 / 重新打开：直接给高度，不播过渡
  } else if (Math.abs(prevH - h) > 1) {
    todoBubble.style.height = prevH + 'px';
    void todoBubble.offsetHeight;              // 强制一次回流，让起点生效
    todoBubble.classList.add('resizing');
    requestAnimationFrame(() => {
      todoBubble.style.height = h + 'px';
    });
    clearTimeout(todoBubble._hTimer);
    // 过渡结束就撤掉裁切，气泡小尾巴（::after）立刻回来
    todoBubble._hTimer = setTimeout(() => {
      todoBubble.classList.remove('resizing');
      todoBubble.style.height = h + 'px';
    }, 330);
  }

  todo.lastH = h;
  await resizeNow(TODO_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (todo.open) bubbleShow(todoBubble);
  });
}

// 到点提醒：球左右晃三下（CSS 动画），晃完自动摘掉类名
function flashRemind() {
  if (!btn) return;
  btn.classList.remove('remind');
  void btn.offsetWidth;   // 强制回流：连着提醒两次也能重新播一遍
  btn.classList.add('remind');
  setTimeout(() => btn.classList.remove('remind'), 2000);
}

// 临时诊断：把提醒链路的关键节点写进 %TEMP%\dpt-remind.log
function remindDbg(msg) {
  try { invoke('ui_log', { msg: String(msg) }); } catch (err) { /* 排查用，失败忽略 */ }
}

async function openTodoPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('todo');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);

  todo.open = true;
  todo.err = '';
  todo.loading = true;
  todo.items = [];
  // 没手动选过日子才落到今天；选过的（含翻到别的月）关掉再开要停在原处
  const todayStr = todoTodayStr();
  todo.today = todayStr;
  if (!todo.picked || !todo.day) {
    todo.day = todayStr;
    todo.month = todayStr.slice(0, 7);
  } else {
    todo.month = todo.day.slice(0, 7) || todayStr.slice(0, 7);
  }
  try {
    const cfg = await invoke('config_get');
    if (cfg) todo.float = !!cfg.todoFloat;
  } catch (err) {
    console.error('读取待办悬浮配置失败', err);
  }
  if (!todo.open) return;
  todoRender();
  await todoLayout();
  todoLoadMonth();
}

// ===== 豆包登录气泡：自动下载豆包 CLI → 后台扫码登录 → 气泡里展示二维码 / 成功提示 =====
async function openDoubaoPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('doubao');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);

  // 每次打开都回到「检查状态」：已登录 → 账号页；已装未登录 → 重新出二维码（旧进程已随上次收起结束）；
  // 没装或装到一半 → 继续安装（后台安装线程不受气泡开关影响）
  db.open = true;
  db.gen = 0; db.logging = false; db.logoutBusy = false;
  db.retry = 'status'; db.error = ''; db.qr = '';
  if (!db.installing) { db.phase = ''; db.percent = 0; db.received = 0; db.total = 0; }
  db.stage = db.installing ? 'install' : 'checking';
  dbRender();
  await dbLayout();
  if (db.installing) { dbRender(); await dbLayout(); return; }
  try {
    await dbResumeFromStatus();
  } catch (err) {
    if (!db.open) return;
    db.stage = 'error';
    db.retry = 'status';
    db.error = String(err && err.message ? err.message : err);
    dbRender();
    await dbLayout();
  }
}

async function dbResumeFromStatus() {
  const status = await invoke('doubao_status').catch((err) => {
    console.error('检查豆包状态失败', err);
    return null;
  });
  if (!db.open) return;
  db.retry = 'login';
  if (status && status.loggedIn) {
    db.stage = 'account';
    dbRender();
    await dbLayout();
    return;
  }
  if (!status || !status.installed) {
    await dbStartInstall();
  } else {
    await dbStartLogin();
  }
}

async function dbStartInstall() {
  if (db.installing) return;
  db.installing = true;
  db.retry = 'install';
  db.stage = 'install';
  db.phase = 'download';
  db.percent = 0;
  db.received = 0;
  db.total = 0;
  db.error = '';
  dbRender();
  await dbLayout();
  try {
    await invoke('doubao_install');
  } catch (err) {
    db.installing = false;
    if (!db.open) return;
    // 安装命令自己会发 error 进度事件；以后端错误文案为准，没有就用异常文案
    if (db.stage !== 'error') {
      db.stage = 'error';
      db.retry = 'install';
      db.error = String(err && err.message ? err.message : err);
    }
    dbRender();
    await dbLayout();
    return;
  }
  db.installing = false;
  if (!db.open) return;
  db.retry = 'login';
  await dbStartLogin();
}

async function dbStartLogin() {
  db.logging = true;
  db.retry = 'login';
  db.stage = 'qr-wait';
  db.qr = '';
  db.error = '';
  dbRender();
  await dbLayout();
  try {
    const r = await invoke('doubao_login');
    db.gen = r && r.gen ? r.gen : 0;
  } catch (err) {
    db.logging = false;
    if (!db.open) return;
    db.stage = 'error';
    db.retry = 'login';
    db.error = String(err && err.message ? err.message : err);
    dbRender();
    await dbLayout();
  }
}

function dbStopLogin() {
  if (db.logging) {
    db.logging = false;
    db.gen = 0;
    try { invoke('doubao_cancel_login').catch((err) => console.error('取消豆包登录失败', err)); } catch (err) { /* 忽略 */ }
  }
}

function dbRender() {
  const show = (id, on) => {
    const el = doubaoEls[id];
    if (el) el.classList.toggle('hidden', !on);
  };
  const stage = db.stage;
  show('checking', stage === 'checking');
  show('install', stage === 'install');
  show('qr', stage === 'qr-wait' || stage === 'qr');
  show('success', stage === 'success');
  show('account', stage === 'account');
  show('error', stage === 'error');

  if (stage === 'install') {
    const p = Math.max(0, Math.min(100, db.percent || 0));
    let text = T('doubao.downloading', { pct: p });
    if (db.phase === 'verify') text = T('doubao.verifying');
    else if (db.phase === 'extract') text = T('doubao.extracting', { pct: p });
    else if (db.phase === 'done') text = T('doubao.installDone');
    doubaoEls.installText.textContent = text;
    doubaoEls.installFill.style.width = p + '%';
    if (db.phase === 'download' && (db.received > 0 || db.total > 0)) {
      const mb = (db.received / 1024 / 1024).toFixed(1);
      doubaoEls.installSub.textContent = db.total > 0
        ? T('doubao.size', { mb, total: (db.total / 1024 / 1024).toFixed(1) })
        : T('doubao.sizeUnknown', { mb });
    } else {
      doubaoEls.installSub.textContent = '';
    }
  }

  if (stage === 'qr-wait' || stage === 'qr') {
    const hasQr = stage === 'qr' && !!db.qr;
    show('qrBox', hasQr);
    if (hasQr) doubaoEls.qrImg.src = db.qr;
    doubaoEls.qrText.textContent = hasQr ? T('doubao.scanHint') : T('doubao.qrWaiting');
  }

  if (stage === 'account') {
    doubaoEls.logout.disabled = !!db.logoutBusy;
    doubaoEls.logout.textContent = db.logoutBusy ? T('doubao.loggingOut') : T('doubao.logout');
  }

  if (stage === 'error') {
    doubaoEls.errorText.textContent = db.error || T('tr.fail');
  }
}

async function dbLayout() {
  if (!db.open) return;
  clearTimeout(doubaoBubble._hideTimer);
  doubaoBubble.classList.remove('closing', 'hidden');
  const h = Math.min(panelMaxH(DB_MAX_H), Math.max(140, doubaoBubble.offsetHeight));
  await resizeNow(DB_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (db.open) bubbleShow(doubaoBubble);
  });
}

function hideDoubaoPanel(force) {
  if (!db.open) return;
  if (!canHidePanel('doubao', force)) return;
  db.open = false;
  dbStopLogin();
  bubbleHide(doubaoBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

// 安装进度（后台事件）：phase = download | verify | extract | done | error
function onDoubaoProgress(p) {
  const e = p || {};
  if (e.phase === 'error') {
    db.installing = false;
    db.stage = 'error';
    db.retry = 'install';
    db.error = e.message || T('tr.fail');
    if (db.open) { dbRender(); dbLayout(); }
    return;
  }
  db.phase = e.phase || db.phase;
  db.percent = Number(e.percent) || 0;
  db.received = Number(e.received) || 0;
  db.total = Number(e.total) || 0;
  // 气泡没开着时只更新状态，等重新打开再按当前进度展示
  if (!db.open) { db.stage = 'install'; return; }
  if (db.stage !== 'install') db.stage = 'install';
  dbRender();
  dbLayout();
}

// 扫码登录事件：state = qr | success | failed
function onDoubaoLogin(p) {
  const e = p || {};
  if (!e.gen || e.gen !== db.gen) return;   // 过期会话事件
  if (e.state === 'qr') {
    db.stage = 'qr';
    db.qr = e.image || '';
    if (db.open) { dbRender(); dbLayout(); }
    return;
  }
  if (e.state === 'success') {
    db.logging = false;
    db.gen = 0;
    db.stage = 'success';
    if (db.open) { dbRender(); dbLayout(); }
    return;
  }
  if (e.state === 'failed') {
    db.logging = false;
    db.gen = 0;
    db.stage = 'error';
    db.retry = 'login';
    db.error = e.message || T('tr.fail');
    if (db.open) { dbRender(); dbLayout(); }
  }
}

// ===== 豆包登录气泡：自动下载豆包 CLI → 后台扫码登录 → 气泡里展示二维码 / 成功提示 =====
const doubaoBubble = document.getElementById('doubaoBubble');
const DB_W = 400;        // 与其它气泡一致：窗口宽 400（气泡 360 + 右侧边距）
const DB_MAX_H = 508;    // 主窗口 620 扣掉底部偏移
const doubaoEls = {
  checking: document.getElementById('doubaoChecking'),
  install: document.getElementById('doubaoInstall'),
  installText: document.getElementById('doubaoInstallText'),
  installFill: document.getElementById('doubaoInstallFill'),
  installSub: document.getElementById('doubaoInstallSub'),
  qr: document.getElementById('doubaoQrStage'),
  qrBox: document.getElementById('doubaoQrBox'),
  qrImg: document.getElementById('doubaoQrImg'),
  qrText: document.getElementById('doubaoQrText'),
  refresh: document.getElementById('doubaoRefresh'),
  success: document.getElementById('doubaoSuccess'),
  account: document.getElementById('doubaoAccountStage'),
  logout: document.getElementById('doubaoLogout'),
  error: document.getElementById('doubaoError'),
  errorText: document.getElementById('doubaoErrorText'),
  retry: document.getElementById('doubaoRetry'),
};

document.getElementById('doubaoClose').addEventListener('click', (e) => {
  e.stopPropagation();
  hideDoubaoPanel(true);
});

doubaoEls.refresh.addEventListener('click', (e) => {
  e.stopPropagation();
  if (db.stage !== 'qr' && db.stage !== 'qr-wait') return;
  // 重启一次登录进程，拿新的二维码
  dbStopLogin();
  dbStartLogin();
});

doubaoEls.logout.addEventListener('click', async (e) => {
  e.stopPropagation();
  if (db.logoutBusy) return;
  db.logoutBusy = true;
  db.error = '';
  dbRender();
  try {
    await invoke('doubao_logout');
  } catch (err) {
    db.logoutBusy = false;
    if (!db.open) return;
    db.stage = 'error';
    db.retry = 'status';
    db.error = String(err && err.message ? err.message : err);
    dbRender();
    await dbLayout();
    return;
  }
  db.logoutBusy = false;
  if (!db.open) return;
  // 退出后直接进扫码流程，方便立即登录另一个账号
  await dbStartLogin();
});

doubaoEls.retry.addEventListener('click', async (e) => {
  e.stopPropagation();
  if (db.installing || db.logging) return;
  const what = db.retry;
  db.error = '';
  if (what === 'install') {
    await dbStartInstall();
  } else if (what === 'login') {
    await dbStartLogin();
  } else {
    db.stage = 'checking';
    dbRender();
    await dbLayout();
    try {
      await dbResumeFromStatus();
    } catch (err) {
      db.stage = 'error';
      db.retry = 'status';
      db.error = String(err && err.message ? err.message : err);
      dbRender();
      await dbLayout();
    }
  }
});

try {
  window.__TAURI__.event.listen('doubao-open', () => { openDoubaoPanel(); });
  window.__TAURI__.event.listen('doubao-progress', (e) => onDoubaoProgress(e.payload));
  window.__TAURI__.event.listen('doubao-login', (e) => onDoubaoLogin(e.payload));
} catch (err) {
  console.error('豆包事件监听注册失败', err);
}

function hideTodoPanel(force) {
  if (!todo.open) return;
  if (!canHidePanel('todo', force)) return;
  todo.open = false;
  todo.err = '';
  clearTimeout(todoReloadTimer);
  todoReloadTimer = 0;
  bubbleHide(todoBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

function todoShiftMonth(delta) {
  const [y, m] = todo.month.split('-').map(Number);
  const d = new Date(y, m - 1 + delta, 1);
  todo.month = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
  // 选中的日子不在新月份里就落到 1 号，避免清单和日历对不上
  if (!todo.day.startsWith(todo.month)) todo.day = `${todo.month}-01`;
  todo.picked = true;
  todo.err = '';
  todoRender();
  todoLayout();
  todoLoadMonth();
}

function todoGoToday() {
  const next = todoTodayStr();
  const monthChanged = next.slice(0, 7) !== todo.month;
  todo.day = next;
  todo.month = next.slice(0, 7);
  todo.picked = false;   // 回到今天 = 回到默认视图，之后再打开都跟今天走
  todo.err = '';
  todoRender();
  todoLayout();
  if (monthChanged) todoLoadMonth();
}

async function todoToggle(item) {
  if (todo.day < todoTodayStr()) return;
  const next = !item.done;
  try {
    await invoke('todo_update', { id: item.id, done: next });
    item.done = next;
    todoRender();
    todoLayout();
  } catch (err) {
    todoHint.textContent = T('todo.updateFailed', { err: String(err) });
  }
}

async function todoAdd() {
  const text = todoInput.value.trim();
  if (!text) {
    todoHint.textContent = T('todo.needText');
    todoInput.focus();
    return;
  }
  if (text.length > TODO_MAX_LEN) {
    todoHint.textContent = T('todo.tooLong');
    return;
  }
  todoAddBtn.disabled = true;
  try {
    await invoke('todo_add', { day: todo.day, content: text });
    todoInput.value = '';
    todoHint.textContent = '';
    todoReloadSoon(0);
  } catch (err) {
    todoHint.textContent = T('todo.addFailed', { err: String(err) });
  } finally {
    todoAddBtn.disabled = false;
  }
}

async function todoRemove(item) {
  try {
    await invoke('todo_delete', { id: item.id });
    todo.items = todo.items.filter((it) => it.id !== item.id);
    todoRender();
    todoLayout();
  } catch (err) {
    todoHint.textContent = T('todo.deleteFailed', { err: String(err) });
  }
}

async function todoSetFloat(on) {
  try {
    await invoke('todo_float_set', { on });
    todo.float = on;
    todoHint.textContent = '';
  } catch (err) {
    todo.float = !on;
    todoFloatOn.checked = !on;
    todoHint.textContent = T('todo.floatFailed', { err: String(err) });
  }
}

todoClose.addEventListener('click', (e) => {
  e.stopPropagation();
  // × 是用户明确的关闭动作：提醒气泡也在这里才收
  hideTodoPanel(true);
});

todoPrev.addEventListener('click', (e) => {
  e.stopPropagation();
  todoShiftMonth(-1);
});

todoNext.addEventListener('click', (e) => {
  e.stopPropagation();
  todoShiftMonth(1);
});

todoMonth.addEventListener('click', (e) => {
  e.stopPropagation();
  todoGoToday();
});

todoGrid.addEventListener('click', (e) => {
  const cell = e.target.closest('.todo-cell');
  if (!cell || cell.classList.contains('blank')) return;
  e.stopPropagation();
  const day = cell.dataset.day;
  if (!day || day === todo.day) return;
  todo.day = day;
  todo.picked = true;
  todo.err = '';
  todoRender();
  todoLayout();
});

todoAddBtn.addEventListener('click', (e) => {
  e.stopPropagation();
  todoAdd();
});

todoInput.addEventListener('keydown', (e) => {
  e.stopPropagation();
  if (e.key === 'Enter') {
    e.preventDefault();
    todoAdd();
  }
});

todoFloatOn.addEventListener('change', (e) => {
  e.stopPropagation();
  todoSetFloat(todoFloatOn.checked);
});

// 菜单打开（Rust 侧只 emit，不建窗口）；后端变了 / 跨过 0 点也在这里同步
try {
  window.__TAURI__.event.listen('todo-open', () => { openTodoPanel(); });
  // 到点唤醒：球晃两下，再弹一条「今天还有 N 项待办没完成」的提醒气泡。
  // 这条气泡是常驻的：点窗口空白 / 点窗口外都不会收，点 × 也不收（它没有 ×），
  // 只有点气泡本体（打开今日待办面板）或被别的气泡顶掉时才消失。
  window.__TAURI__.event.listen('todo-remind', (e) => {
    flashRemind();
    const n = Number(e && e.payload) || 0;
    remindDbg(`got todo-remind n=${n}`);
    showMsg({ text: T('remind.todoLeft', { n }), kind: 'remind' })
      .catch((err) => remindDbg(`showMsg failed: ${err && err.message ? err.message : err}`));
  });
  window.__TAURI__.event.listen('todo-changed', () => {
    if (todo.open) todoReloadSoon(30);
  });
  window.__TAURI__.event.listen('todo-float-changed', (e) => {
    todo.float = !!e.payload;
    if (todo.open) { todoRender(); todoLayout(); }
  });
  window.__TAURI__.event.listen('todo-day-changed', (e) => {
    // 跨过 0 点：原来选中的「今天」跟着走到新的一天
    const next = typeof e.payload === 'string' ? e.payload : todoTodayStr();
    const wasToday = todo.day === todo.today || !todo.picked;
    todo.today = next;
    if (wasToday) {
      todo.day = next;
      todo.picked = false;
      if (next.slice(0, 7) !== todo.month) {
        todo.month = next.slice(0, 7);
        todoLoadMonth();
      }
    }
    if (todo.open) { todoRender(); todoLayout(); }
  });
} catch (err) {
  console.error('待办事件监听注册失败', err);
}


// ===== 聊天气泡：DPT 助手（豆包 CLI）→ 上方聊天记录，下方输入框 / 附件 =====
const chatBubble = document.getElementById('chatBubble');
const CHAT_W = 400;        // 与其它气泡一致：窗口宽 400（气泡 360 + 右侧边距）
const CHAT_MAX_H = 508;    // 主窗口 620 扣掉底部偏移
const CHAT_ATTACH_MAX = 6;
const chatEls = {
  list: document.getElementById('chatList'),
  attachRow: document.getElementById('chatAttachRow'),
  attachBtn: document.getElementById('chatAttachBtn'),
  input: document.getElementById('chatInput'),
  send: document.getElementById('chatSend'),
  clear: document.getElementById('chatClear'),
  hint: document.getElementById('chatHint'),
};

function chatErrText(err) {
  return String(err && err.message ? err.message : err);
}

function chatAutoGrow() {
  const el = chatEls.input;
  if (!el) return;
  el.style.height = 'auto';
  el.style.height = Math.min(80, Math.max(24, el.scrollHeight)) + 'px';
}

function chatScrollBottom() {
  if (!chatEls.list) return;
  chatEls.list.scrollTop = chatEls.list.scrollHeight;
}

// ===== 聊天消息 Markdown 渲染（纯 DOM 构造，不解析原始 HTML，避免 XSS） =====
function chatMdSafeUrl(raw) {
  const u = String(raw || '').trim();
  return /^https?:\/\//i.test(u) ? u : '';
}

function chatMdInline(parent, text) {
  const s = String(text == null ? '' : text);
  let i = 0;
  let buf = '';
  const flush = () => {
    if (buf) {
      parent.appendChild(document.createTextNode(buf));
      buf = '';
    }
  };
  while (i < s.length) {
    const ch = s[i];
    // 反斜杠转义：\* \_ \` 等按字面显示
    if (ch === '\\' && i + 1 < s.length && /[\\`*_{}[\]()#+\-.!~>|]/.test(s[i + 1])) {
      buf += s[i + 1];
      i += 2;
      continue;
    }
    // 行内代码 `code`
    if (ch === '`') {
      let n = 1;
      while (s[i + n] === '`') n++;
      const fence = '`'.repeat(n);
      const end = s.indexOf(fence, i + n);
      if (end !== -1) {
        flush();
        const code = document.createElement('code');
        code.textContent = s.slice(i + n, end).replace(/^ | $/g, '');
        parent.appendChild(code);
        i = end + n;
        continue;
      }
    }
    // 链接 [文字](url) / 图片 ![说明](url)：图片只显示文字链接，不加载外链
    if (ch === '[' || (ch === '!' && s[i + 1] === '[')) {
      const isImg = ch === '!';
      const labelStart = i + (isImg ? 2 : 1);
      const close = s.indexOf(']', labelStart);
      if (close !== -1 && s[close + 1] === '(') {
        let depth = 1;
        let j = close + 2;
        while (j < s.length && depth > 0) {
          if (s[j] === '\\') { j += 2; continue; }
          if (s[j] === '(') depth++;
          else if (s[j] === ')') depth--;
          j++;
        }
        if (depth === 0) {
          const label = s.slice(labelStart, close);
          const destRaw = s.slice(close + 2, j - 1).trim();
          const dest = destRaw.split(/\s+/)[0].replace(/^<|>$/g, '');
          const url = chatMdSafeUrl(dest);
          flush();
          if (url) {
            const a = document.createElement('a');
            a.className = 'chat-md-a';
            a.href = url;
            a.target = '_blank';
            a.rel = 'noopener noreferrer';
            a.title = url;
            if (isImg) a.textContent = label || url;
            else chatMdInline(a, label || url);
            parent.appendChild(a);
          } else {
            chatMdInline(parent, label || dest);
          }
          i = j;
          continue;
        }
      }
    }
    // 粗体 + 斜体 ***文字***
    const triple = s.slice(i, i + 3);
    if (triple === '***' || triple === '___') {
      const end = s.indexOf(triple, i + 3);
      if (end > i + 3) {
        flush();
        const em = document.createElement('em');
        const strong = document.createElement('strong');
        chatMdInline(strong, s.slice(i + 3, end));
        em.appendChild(strong);
        parent.appendChild(em);
        i = end + 3;
        continue;
      }
    }
    // 粗体 **文字** / __文字__
    const double = s.slice(i, i + 2);
    if (double === '**' || (double === '__' && !/[A-Za-z0-9]/.test(s[i - 1] || '') && !/[A-Za-z0-9]/.test(s[i + 2] || ''))) {
      const end = s.indexOf(double, i + 2);
      if (end > i + 2) {
        flush();
        const strong = document.createElement('strong');
        chatMdInline(strong, s.slice(i + 2, end));
        parent.appendChild(strong);
        i = end + 2;
        continue;
      }
    }
    // 删除线 ~~文字~~
    if (double === '~~') {
      const end = s.indexOf('~~', i + 2);
      if (end > i + 2) {
        flush();
        const del = document.createElement('del');
        chatMdInline(del, s.slice(i + 2, end));
        parent.appendChild(del);
        i = end + 2;
        continue;
      }
    }
    // 斜体 *文字* / _文字_（避免把变量名里的下划线和单独乘号当斜体）
    if (ch === '*' || ch === '_') {
      const prevWord = /[A-Za-z0-9]/.test(s[i - 1] || '');
      const nextWord = /[A-Za-z0-9]/.test(s[i + 1] || '');
      const canOpen = ch === '*' ? true : (!prevWord && !nextWord);
      if (canOpen && s[i + 1] && s[i + 1] !== ch && !/\s/.test(s[i + 1])) {
        let end = -1;
        for (let j = i + 1; j < s.length; j++) {
          if (s[j] === '\\') { j++; continue; }
          if (s[j] === ch && !/\s/.test(s[j - 1] || '')) {
            if (s[j + 1] === ch) { j++; continue; }
            if (ch === '_' && /[A-Za-z0-9]/.test(s[j + 1] || '')) continue;
            end = j;
            break;
          }
        }
        if (end > i + 1) {
          flush();
          const em = document.createElement('em');
          chatMdInline(em, s.slice(i + 1, end));
          parent.appendChild(em);
          i = end + 1;
          continue;
        }
      }
    }
    buf += ch;
    i++;
  }
  flush();
}

function chatMdTableCells(line) {
  let s = String(line || '').trim();
  if (s.startsWith('|')) s = s.slice(1);
  if (s.endsWith('|')) s = s.slice(0, -1);
  return s.replace(/\\\|/g, '\u0000').split('|').map((x) => x.trim().replace(/\u0000/g, '|'));
}

function chatMdIsTableSep(line) {
  const cells = chatMdTableCells(line);
  return cells.length >= 2 && cells.every((c) => /^:?-{2,}:?$/.test(c.trim()));
}

function chatMdBlocks(container, lines) {
  const ulRe = /^(\s*)[-*+]\s+(.*)$/;
  const olRe = /^(\s*)(\d+)[.)]\s+(.*)$/;
  const headingRe = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
  const hrRe = /^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/;
  const quoteRe = /^\s{0,3}>\s?(.*)$/;
  const fenceOpenRe = /^\s*(```|~~~)/;
  const fenceCloseRe = /^\s*(```|~~~)\s*$/;

  const isBlockStart = (idx) => {
    const l = lines[idx];
    if (l == null || !l.trim()) return true;
    if (fenceOpenRe.test(l) || headingRe.test(l) || hrRe.test(l) || quoteRe.test(l)) return true;
    if (ulRe.test(l) || olRe.test(l)) return true;
    if (l.includes('|') && idx + 1 < lines.length && chatMdIsTableSep(lines[idx + 1])) return true;
    return false;
  };

  const parseParagraph = (start) => {
    const p = document.createElement('div');
    p.className = 'chat-md-p';
    let j = start;
    while (j < lines.length) {
      if (!lines[j].trim()) break;
      if (j > start && isBlockStart(j)) break;
      if (j > start) p.appendChild(document.createElement('br'));
      chatMdInline(p, lines[j].trim());
      j++;
    }
    container.appendChild(p);
    return j;
  };

  const parseFence = (start) => {
    const pre = document.createElement('pre');
    pre.className = 'chat-md-pre';
    const code = document.createElement('code');
    const buf = [];
    let j = start + 1;
    while (j < lines.length) {
      if (fenceCloseRe.test(lines[j])) {
        j++;
        break;
      }
      buf.push(lines[j]);
      j++;
    }
    code.textContent = buf.join('\n');
    pre.appendChild(code);
    container.appendChild(pre);
    return j;
  };

  const parseHeading = (start) => {
    const m = headingRe.exec(lines[start]);
    const level = Math.min(6, m[1].length);
    const h = document.createElement('div');
    h.className = 'chat-md-h chat-md-h' + level;
    chatMdInline(h, m[2]);
    container.appendChild(h);
    return start + 1;
  };

  const parseQuote = (start) => {
    const inner = [];
    let j = start;
    while (j < lines.length) {
      const m = quoteRe.exec(lines[j]);
      if (!m) break;
      inner.push(m[1]);
      j++;
    }
    const bq = document.createElement('blockquote');
    bq.className = 'chat-md-quote';
    chatMdBlocks(bq, inner);
    container.appendChild(bq);
    return j;
  };

  const parseTable = (start) => {
    const header = chatMdTableCells(lines[start]);
    const wrap = document.createElement('div');
    wrap.className = 'chat-md-table-wrap';
    const table = document.createElement('table');
    table.className = 'chat-md-table';
    const thead = document.createElement('thead');
    const trh = document.createElement('tr');
    header.forEach((cell) => {
      const th = document.createElement('th');
      chatMdInline(th, cell);
      trh.appendChild(th);
    });
    thead.appendChild(trh);
    table.appendChild(thead);
    let j = start + 2;
    if (j < lines.length) {
      const tbody = document.createElement('tbody');
      while (j < lines.length && lines[j].trim() && lines[j].includes('|')) {
        const cells = chatMdTableCells(lines[j]);
        if (!cells.length) break;
        const tr = document.createElement('tr');
        for (let c = 0; c < header.length; c++) {
          const td = document.createElement('td');
          chatMdInline(td, cells[c] || '');
          tr.appendChild(td);
        }
        tbody.appendChild(tr);
        j++;
      }
      if (tbody.childNodes.length) table.appendChild(tbody);
    }
    wrap.appendChild(table);
    container.appendChild(wrap);
    return j;
  };

  const parseList = (start) => {
    const first = ulRe.exec(lines[start]) || olRe.exec(lines[start]);
    const baseIndent = first[1].length;
    const ordered = !ulRe.test(lines[start]);
    const list = document.createElement(ordered ? 'ol' : 'ul');
    let j = start;
    let currentLi = null;
    while (j < lines.length) {
      const line = lines[j];
      if (!line.trim()) {
        const next = lines[j + 1];
        const nm = next ? (ulRe.exec(next) || olRe.exec(next)) : null;
        if (nm && nm[1].length >= baseIndent && (nm[1].length > baseIndent || ordered === !ulRe.test(next))) {
          j++;
          continue;
        }
        break;
      }
      const um = ulRe.exec(line);
      const om = olRe.exec(line);
      const m = um || om;
      const indent = m ? m[1].length : -1;
      if (m && indent < baseIndent) break;
      if (m && indent === baseIndent) {
        if ((ordered && um) || (!ordered && om)) break;
        currentLi = document.createElement('li');
        chatMdInline(currentLi, ordered ? om[3] : um[2]);
        list.appendChild(currentLi);
        j++;
        continue;
      }
      if (m && indent > baseIndent) {
        if (!currentLi) {
          currentLi = document.createElement('li');
          list.appendChild(currentLi);
        }
        const sub = parseList(j);
        currentLi.appendChild(sub.el);
        j = sub.next;
        continue;
      }
      if (currentLi && (/^\s+/.test(line) || !isBlockStart(j))) {
        currentLi.appendChild(document.createElement('br'));
        chatMdInline(currentLi, line.trim());
        j++;
        continue;
      }
      break;
    }
    return { el: list, next: j };
  };

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    if (fenceOpenRe.test(line)) {
      i = parseFence(i);
      continue;
    }
    if (headingRe.test(line)) {
      i = parseHeading(i);
      continue;
    }
    if (hrRe.test(line)) {
      const hr = document.createElement('hr');
      hr.className = 'chat-md-hr';
      container.appendChild(hr);
      i++;
      continue;
    }
    if (quoteRe.test(line)) {
      i = parseQuote(i);
      continue;
    }
    if (ulRe.test(line) || olRe.test(line)) {
      const r = parseList(i);
      container.appendChild(r.el);
      i = r.next;
      continue;
    }
    if (line.includes('|') && i + 1 < lines.length && chatMdIsTableSep(lines[i + 1])) {
      i = parseTable(i);
      continue;
    }
    i = parseParagraph(i);
  }
}

function chatRenderMarkdown(el, src) {
  const lines = String(src == null ? '' : src).replace(/\r\n?/g, '\n').split('\n');
  chatMdBlocks(el, lines);
}

function chatRowEl(msg, extraClass) {
  const row = document.createElement('div');
  const role = msg.role === 'user' ? 'user' : 'assistant';
  row.className = 'chat-row ' + role + (extraClass ? ' ' + extraClass : '');
  if (msg.content) {
    const b = document.createElement('div');
    b.className = 'chat-msg';
    if (role === 'assistant' && !(extraClass && /\berror\b/.test(extraClass))) {
      b.classList.add('md');
      chatRenderMarkdown(b, msg.content);
    } else {
      b.textContent = msg.content;
    }
    row.appendChild(b);
  }
  const atts = Array.isArray(msg.attachments) ? msg.attachments : [];
  if (atts.length) {
    const wrap = document.createElement('div');
    wrap.className = 'chat-msg-atts';
    atts.forEach((a) => {
      const chip = document.createElement('span');
      chip.className = 'chat-msg-att';
      const name = String((a && a.name) || '');
      chip.textContent = name;
      chip.title = name;
      wrap.appendChild(chip);
    });
    row.appendChild(wrap);
  }
  return row;
}

function chatRender() {
  chatEls.list.innerHTML = '';
  if (chat.loading && !chat.messages.length) {
    const d = document.createElement('div');
    d.className = 'chat-empty';
    d.textContent = T('chat.loading');
    chatEls.list.appendChild(d);
  } else {
    if (!chat.messages.length && !chat.sending) {
      const d = document.createElement('div');
      d.className = 'chat-empty';
      d.textContent = T('chat.empty');
      chatEls.list.appendChild(d);
    }
    chat.messages.forEach((m) => chatEls.list.appendChild(chatRowEl(m)));
    if (chat.sending) {
      if (chat.pending) chatEls.list.appendChild(chatRowEl(chat.pending));
      const typing = document.createElement('div');
      typing.className = 'chat-typing';
      typing.textContent = 'DPT · ' + T('chat.sending');
      chatEls.list.appendChild(typing);
    }
  }

  // 待发送附件
  chatEls.attachRow.innerHTML = '';
  chatEls.attachRow.classList.toggle('hidden', !chat.attachments.length);
  chat.attachments.forEach((a, idx) => {
    const chip = document.createElement('div');
    chip.className = 'chat-attach-chip';
    const nm = document.createElement('span');
    nm.textContent = a.name || a.path || '';
    nm.title = a.path || a.name || '';
    const x = document.createElement('button');
    x.type = 'button';
    x.className = 'chat-attach-x';
    x.textContent = '×';
    x.title = T('chat.attachRemove');
    x.disabled = chat.sending;
    x.addEventListener('click', (e) => {
      e.stopPropagation();
      if (chat.sending) return;
      chat.attachments.splice(idx, 1);
      chat.err = '';
      chat.errKind = '';
      chatRender();
      chatLayout();
    });
    chip.appendChild(nm);
    chip.appendChild(x);
    chatEls.attachRow.appendChild(chip);
  });

  chatEls.input.disabled = chat.sending;
  chatEls.attachBtn.disabled = chat.sending;
  chatEls.send.disabled = chat.sending
    || !((chatEls.input.value || '').trim() || chat.attachments.length);
  chatEls.send.textContent = T('chat.send');
  chatEls.clear.disabled = chat.sending || !chat.messages.length;
  chatEls.clear.textContent = chat.clearArm ? T('chat.clearConfirmBtn') : T('chat.clear');
  chatEls.hint.textContent = chat.err || '';
  chatEls.hint.classList.toggle('err', chat.errKind === 'err');
}

async function chatLayout() {
  if (!chat.open) return;
  clearTimeout(chatBubble._hideTimer);
  chatBubble.classList.remove('closing', 'hidden');
  const maxH = panelMaxH(CHAT_MAX_H);
  // 头部与输入卡（含附件行、错误提示）先量出固定高度，聊天记录区吃掉剩余空间：
  // 这样错误信息换行、附件标签增多时只压缩记录区，气泡不会顶出窗口把标题栏裁掉。
  chatEls.list.style.height = '0px';
  chatEls.list.style.maxHeight = 'none';
  const fixedH = chatBubble.offsetHeight;
  const listH = Math.max(72, Math.min(280, maxH - fixedH));
  chatEls.list.style.height = listH + 'px';
  chatEls.list.style.maxHeight = listH + 'px';
  const h = Math.min(maxH, Math.max(180, chatBubble.offsetHeight));
  chat.lastH = h;
  await resizeNow(CHAT_W, Math.round(h + ballArea()));
  requestAnimationFrame(() => {
    if (chat.open) bubbleShow(chatBubble);
  });
}

async function openChatPanel() {
  if (expanded) collapse();
  const seq = ++toolOpenSeq;
  await hideOtherToolBubbles('chat');
  if (seq !== toolOpenSeq) return;
  if (!msgBubble.classList.contains('hidden')) bubbleHide(msgBubble);

  chat.open = true;
  const req = ++chat.reqSeq;
  chat.err = '';
  chat.errKind = '';
  chat.clearArm = false;
  chat.loading = true;
  chatRender();
  await chatLayout();
  try {
    const list = await invoke('chat_list');
    if (!chat.open || req !== chat.reqSeq) return;
    chat.messages = Array.isArray(list) ? list : [];
  } catch (err) {
    if (!chat.open || req !== chat.reqSeq) return;
    chat.err = T('chat.loadFail', { err: chatErrText(err) });
    chat.errKind = 'err';
  }
  chat.loading = false;
  if (!chat.open) return;
  chatAutoGrow();
  chatRender();
  await chatLayout();
  chatScrollBottom();
  if (!chat.sending) {
    setTimeout(() => {
      try { if (chat.open) chatEls.input.focus(); } catch (err) { /* 忽略 */ }
    }, 60);
  }
}

function hideChatPanel(force) {
  if (!chat.open) return;
  if (!canHidePanel('chat', force)) return;
  chat.open = false;
  chat.clearArm = false;
  bubbleHide(chatBubble, true);
  resizeLater(COLLAPSED_SIZE[0], COLLAPSED_SIZE[1]);
}

async function chatPickAttachments() {
  if (chat.sending) return;
  let list = [];
  chatPickerOpen = true;
  try {
    list = await invoke('chat_pick_attachments');
  } catch (err) {
    chat.err = T('chat.sendFail', { err: chatErrText(err) });
    chat.errKind = 'err';
    if (chat.open) { chatRender(); chatLayout(); }
    return;
  } finally {
    // 文件选择框是独立窗口，关掉的那一下不算「点到球外面」，留一段静默期
    chatPickerOpen = false;
    chatSuppressUntil = Date.now() + 1500;
  }
  if (!Array.isArray(list) || !list.length) return;
  for (const it of list) {
    if (!it || !it.path) continue;
    if (chat.attachments.length >= CHAT_ATTACH_MAX) {
      chat.err = T('chat.attachTooMany');
      chat.errKind = 'err';
      break;
    }
    if (!chat.attachments.some((a) => a.path === it.path)) chat.attachments.push(it);
  }
  if (chat.attachments.length && chat.err === T('chat.attachTooMany')) {
    chat.err = '';
    chat.errKind = '';
  }
  if (chat.open) {
    chatRender();
    await chatLayout();
  }
}

async function chatSend() {
  if (chat.sending) return;
  const text = (chatEls.input.value || '').trim();
  const atts = chat.attachments.slice();
  if (!text && !atts.length) {
    chatEls.input.focus();
    return;
  }
  chat.sending = true;
  chat.err = '';
  chat.errKind = '';
  chat.clearArm = false;
  chat.pending = {
    id: 0,
    role: 'user',
    content: text,
    attachments: atts.map((a) => ({ name: a.name || '', size: Number(a.size) || 0 })),
    createdAt: Math.floor(Date.now() / 1000),
  };
  chatEls.input.value = '';
  chat.attachments = [];
  chatAutoGrow();
  chatRender();
  await chatLayout();
  chatScrollBottom();
  try {
    const r = await invoke('chat_send', { text, attachments: atts.map((a) => a.path) });
    if (!r || r.ok !== true) throw new Error((r && r.message) || T('tr.fail'));
    if (r.saved === false) {
      // 回复已生成但落库失败：仍然展示回复，并提示记录未保存
      const extra = [r.user || chat.pending, r.reply].filter(Boolean);
      chat.messages = chat.messages.concat(extra);
      chat.err = T('chat.saveWarn', { err: r.saveError || '' });
      chat.errKind = 'err';
    } else {
      chat.err = '';
      chat.errKind = '';
      try {
        const list = await invoke('chat_list');
        chat.messages = Array.isArray(list) ? list : chat.messages.concat([r.user, r.reply].filter(Boolean));
      } catch (err2) {
        chat.messages = chat.messages.concat([r.user || chat.pending, r.reply].filter(Boolean));
      }
    }
  } catch (err) {
    // 发送失败（含未登录豆包、超时）：不落库，恢复输入与附件方便重试
    chat.attachments = atts;
    if (!(chatEls.input.value || '').trim()) {
      chatEls.input.value = text;
      chat.draft = text;
    }
    chat.err = T('chat.sendFail', { err: chatErrText(err) });
    chat.errKind = 'err';
  } finally {
    chat.pending = null;
    chat.sending = false;
    if (chat.open) {
      chatAutoGrow();
      chatRender();
      await chatLayout();
      chatScrollBottom();
      try { chatEls.input.focus(); } catch (err) { /* 忽略 */ }
    }
  }
}

async function chatClear() {
  if (chat.sending || !chat.messages.length) return;
  if (!chat.clearArm) {
    chat.clearArm = true;
    chat.err = T('chat.clearConfirm');
    chat.errKind = '';
    chatRender();
    clearTimeout(chat._clearTimer);
    chat._clearTimer = setTimeout(() => {
      if (!chat.clearArm) return;
      chat.clearArm = false;
      if (chat.open) {
        chat.err = '';
        chatRender();
      }
    }, 4000);
    return;
  }
  clearTimeout(chat._clearTimer);
  chat.clearArm = false;
  try {
    await invoke('chat_clear');
    chat.messages = [];
    chat.err = T('chat.cleared');
    chat.errKind = '';
  } catch (err) {
    chat.err = T('chat.clearFail', { err: chatErrText(err) });
    chat.errKind = 'err';
  }
  if (chat.open) {
    chatRender();
    await chatLayout();
  }
}

document.getElementById('chatClose').addEventListener('click', (e) => {
  e.stopPropagation();
  hideChatPanel(true);
});

chatEls.send.addEventListener('click', (e) => {
  e.stopPropagation();
  chatSend();
});

chatEls.attachBtn.addEventListener('click', (e) => {
  e.stopPropagation();
  chatPickAttachments();
});

chatEls.input.addEventListener('input', () => {
  if (chat.errKind === 'err' && chat.err) {
    chat.err = '';
    chat.errKind = '';
    chatEls.hint.textContent = '';
    chatEls.hint.classList.remove('err');
    // 错误提示清掉后把空间还给聊天记录区
    chatLayout();
  }
  chatAutoGrow();
  chatEls.send.disabled = chat.sending
    || !((chatEls.input.value || '').trim() || chat.attachments.length);
});

chatEls.input.addEventListener('keydown', (e) => {
  e.stopPropagation();
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    chatSend();
  } else if (e.key === 'Escape') {
    e.preventDefault();
    hideChatPanel(true);
  }
});

chatEls.clear.addEventListener('click', (e) => {
  e.stopPropagation();
  chatClear();
});

try {
  window.__TAURI__.event.listen('chat-open', () => { openChatPanel(); });
} catch (err) {
  console.error('聊天事件监听注册失败', err);
}
