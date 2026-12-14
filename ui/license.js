// 授权页：激活 / 管理员登录 / 激活码管理 三个视图共用
// 兜底：脚本万一在某台机器上出错，至少显示原因，不要留一个纯白窗口
window.addEventListener('error', (ev) => {
  if (!document.body) return;
  document.body.innerHTML =
    '<div style="padding:24px;font:14px/1.7 system-ui,sans-serif;color:#444">'
    + '授权页加载失败：' + (ev.message || '未知错误') + '</div>';
});

const { invoke } = window.__TAURI__.core;

// 屏蔽 WebView2 默认右键菜单（含「检查」）：激活/登录窗不需要右键功能
document.addEventListener('contextmenu', (e) => e.preventDefault());

const qs = new URLSearchParams(location.search);
// 模式/语言优先取窗口初始化脚本注入的全局变量（不依赖 URL query）
const MODE = window.__DPT_LICENSE_MODE__ || qs.get('mode') || 'activate';
const LANG = (window.__DPT_LICENSE_LANG__ || qs.get('lang')) === 'en' ? 'en' : 'zh';

const DICT = {
  zh: {
    activateTitle: '激活 dpt',
    activateSub: '首次使用需要激活码，请向管理员申请。',
    fp: '本机指纹',
    copy: '复制',
    copied: '已复制',
    close: '关闭',
    activate: '激活',
    activating: '正在激活…',
    activated: '激活成功，工具已解锁',
    codePh: 'DPT-XXXX-XXXX-XXXX-XXXX',
    needCode: '请输入激活码',
    loginTitle: '管理员登录',
    loginSub: '登录后可管理激活码。',
    user: '账号',
    pass: '密码',
    login: '登录',
    logging: '登录中…',
    codesTitle: '激活码管理',
    refresh: '刷新',
    newCode: '新建激活码',
    count: '数量',
    holder: '使用人',
    dept: '部门',
    major: '可用大版本',
    note: '备注',
    cancel: '取消',
    create: '生成',
    creating: '生成中…',
    code: '激活码',
    status: '状态',
    pub: '公网 IP',
    lan: '内网 IP',
    host: '主机名',
    time: '激活时间',
    op: '操作',
    revoke: '作废',
    rebind: '解绑',
    ok: '确定',
    unused: '未使用',
    used: '已使用',
    revoked: '已作废',
    empty: '暂无激活码',
    search: '搜索激活码 / 使用人 / IP',
    newTitle: '新建激活码',
    created: '已生成',
    majorTip: '仅用于限制大版本：填 1 表示只允许 1.x 使用，填 99 表示不限制。',
    downloading: '加载中…',
    loading: '加载中…',
    refreshing: '刷新中…',
  },
  en: {
    activateTitle: 'Activate dpt',
    activateSub: 'An activation code is required. Ask your admin.',
    fp: 'Machine ID',
    copy: 'Copy',
    copied: 'Copied',
    close: 'Close',
    activate: 'Activate',
    activating: 'Activating…',
    activated: 'Activated. All tools unlocked.',
    codePh: 'DPT-XXXX-XXXX-XXXX-XXXX',
    needCode: 'Enter an activation code',
    loginTitle: 'Admin sign in',
    loginSub: 'Sign in to manage activation codes.',
    user: 'User',
    pass: 'Password',
    login: 'Sign in',
    logging: 'Signing in…',
    codesTitle: 'Activation codes',
    refresh: 'Refresh',
    newCode: 'New codes',
    count: 'Count',
    holder: 'Holder',
    dept: 'Dept',
    major: 'Max version',
    note: 'Note',
    cancel: 'Cancel',
    create: 'Generate',
    creating: 'Generating…',
    code: 'Code',
    status: 'Status',
    pub: 'Public IP',
    lan: 'LAN IP',
    host: 'Host',
    time: 'Activated at',
    op: 'Actions',
    revoke: 'Revoke',
    rebind: 'Unbind',
    ok: 'OK',
    unused: 'Unused',
    used: 'Used',
    revoked: 'Revoked',
    empty: 'No codes yet',
    search: 'Search code / holder / IP',
    newTitle: 'New activation codes',
    created: 'Generated',
    majorTip: 'Version cap only: 1 = v1.x only, 99 = no limit.',
    downloading: 'Loading…',
    loading: 'Loading…',
    refreshing: 'Refreshing…',
  },
};

const T = (k) => DICT[LANG][k] || k;
const $ = (id) => document.getElementById(id);

function applyI18n() {
  document.documentElement.lang = LANG;
  const map = {
    't-activate-title': 'activateTitle',
    't-activate-sub': 'activateSub',
    't-fp': 'fp',
    'btn-copy-fp': 'copy',
    'btn-activate-close': 'close',
    'btn-activate': 'activate',
    't-login-title': 'loginTitle',
    't-login-sub': 'loginSub',
    't-user': 'user',
    't-pass': 'pass',
    'btn-login-close': 'close',
    'btn-login': 'login',
    't-codes-title': 'codesTitle',
    'th-code': 'code',
    'th-status': 'status',
    'th-holder': 'holder',
    'th-dept': 'dept',
    'th-pub': 'pub',
    'th-lan': 'lan',
    'th-host': 'host',
    'th-time': 'time',
    'th-op': 'op',
    'btn-refresh': 'refresh',
    'btn-new': 'newCode',
    'btn-close-codes': 'close',
    't-new-title': 'newTitle',
    't-count': 'count',
    't-holder': 'holder',
    't-dept': 'dept',
    't-major': 'major',
    't-major-tip': 'majorTip',
    't-note': 'note',
    'btn-new-cancel': 'cancel',
    'btn-new-create': 'create',
    'confirm-cancel': 'cancel',
    'confirm-ok': 'ok',
    'empty': 'empty',
    't-loading': 'loading',
  };
  for (const [id, key] of Object.entries(map)) {
    const el = $(id);
    if (el) el.textContent = T(key);
  }
  $('code-input').placeholder = T('codePh');
  $('q').placeholder = T('search');
  const opt = $('status-filter').options;
  opt[0].textContent = LANG === 'en' ? 'All' : '全部';
  opt[1].textContent = T('unused');
  opt[2].textContent = T('used');
  opt[3].textContent = T('revoked');
}

function show(viewId) {
  for (const v of ['view-activate', 'view-login', 'view-codes']) {
    $(v).classList.toggle('hidden', v !== viewId);
  }
}

function setMsg(id, text, ok) {
  const el = $(id);
  el.textContent = text || '';
  el.classList.toggle('ok', !!ok);
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const ta = document.createElement('textarea');
    ta.value = text;
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    ta.remove();
    return ok;
  }
}

function fmtTime(v) {
  if (!v) return '';
  const d = new Date(v);
  if (Number.isNaN(d.getTime())) return String(v);
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

// ---------------- 激活 ----------------
async function initActivate() {
  show('view-activate');
  try {
    const st = await invoke('license_status');
    $('fp-val').textContent = st.fingerprint || '-';
    if (st.licensed) {
      setMsg('activate-msg', LANG === 'en' ? 'Already activated.' : '本机已激活。', true);
      $('btn-activate').disabled = true;
    }
  } catch (e) {
    setMsg('activate-msg', String(e));
  }
  $('code-input').focus();
}

async function doActivate() {
  const code = $('code-input').value.trim();
  if (!code) {
    setMsg('activate-msg', T('needCode'));
    return;
  }
  const btn = $('btn-activate');
  btn.disabled = true;
  setMsg('activate-msg', T('activating'));
  try {
    await invoke('license_activate', { code });
    setMsg('activate-msg', T('activated'), true);
    setTimeout(() => invoke('close_window', { label: 'license' }), 900);
  } catch (e) {
    setMsg('activate-msg', String(e));
    btn.disabled = false;
  }
}

// ---------------- 登录 ----------------
function initLogin() {
  show('view-login');
  $('admin-user').focus();
}

async function doLogin() {
  const username = $('admin-user').value.trim();
  const password = $('admin-pass').value;
  if (!username || !password) {
    setMsg('login-msg', LANG === 'en' ? 'Enter user and password' : '请输入账号和密码');
    return;
  }
  const btn = $('btn-login');
  btn.disabled = true;
  setMsg('login-msg', T('logging'));
  try {
    await invoke('admin_login_cmd', { username, password });
    setMsg('login-msg', '', true);
    show('view-codes');
    loadCodes();
  } catch (e) {
    setMsg('login-msg', String(e));
  } finally {
    btn.disabled = false;
  }
}

// ---------------- 激活码管理 ----------------
const STATUS_TEXT = () => ({ unused: T('unused'), used: T('used'), revoked: T('revoked') });

// ---------------- 加载态 ----------------
// 表格的白雾遮罩：初始进入、刷新、增删改后重新拉数据时用
function setTableLoading(on) {
  $('table-loading').classList.toggle('hidden', !on);
}

// 按钮的忙碌态：禁用 + 小转圈 + 文案（如"刷新中…"），结束后恢复原来的文案
function setBtnBusy(btn, busy, busyLabel) {
  if (!btn) return;
  if (busy) {
    if (!btn.dataset.idleLabel) btn.dataset.idleLabel = btn.textContent;
    btn.disabled = true;
    btn.classList.add('busy');
    btn.textContent = '';
    const sp = document.createElement('span');
    sp.className = 'spin';
    btn.appendChild(sp);
    btn.append(busyLabel || '');
  } else {
    btn.disabled = false;
    btn.classList.remove('busy');
    if (btn.dataset.idleLabel) btn.textContent = btn.dataset.idleLabel;
  }
}

async function loadCodes() {
  setTableLoading(true);
  setBtnBusy($('btn-refresh'), true, T('refreshing'));
  try {
    const v = await invoke('admin_codes', { q: $('q').value.trim(), status: $('status-filter').value });
    renderRows(v.rows || []);
    const counts = (v.counts || [])
      .map((c) => `${STATUS_TEXT()[c.status] || c.status} ${c.n}`)
      .join(' · ');
    $('counts').textContent = counts;
    setMsg('codes-msg', '');
  } catch (e) {
    setMsg('codes-msg', String(e));
  } finally {
    setTableLoading(false);
    setBtnBusy($('btn-refresh'), false);
  }
}

function renderRows(rows) {
  const body = $('rows');
  body.textContent = '';
  const st = STATUS_TEXT();
  for (const r of rows) {
    const tr = document.createElement('tr');

    const td = (text, cls) => {
      const c = document.createElement('td');
      if (cls) c.className = cls;
      c.textContent = text == null ? '' : String(text);
      return c;
    };

    tr.appendChild(td(r.id));
    tr.appendChild(td(r.code, 'mono'));

    const tds = document.createElement('td');
    tds.className = 'status-col';
    const sp = document.createElement('span');
    sp.className = 'status ' + (r.status || 'unused');
    sp.textContent = st[r.status] || r.status || '';
    tds.appendChild(sp);
    tr.appendChild(tds);

    tr.appendChild(td(r.holder));
    tr.appendChild(td(r.dept));
    tr.appendChild(td(r.public_ip, 'mono'));
    tr.appendChild(td(r.lan_ip, 'mono'));
    tr.appendChild(td(r.hostname, 'mono'));
    tr.appendChild(td(fmtTime(r.activated_at)));

    const ops = document.createElement('td');
    ops.className = 'op-cell';
    const opBox = document.createElement('div');
    opBox.className = 'op';
    if (r.status === 'used') {
      const b = document.createElement('button');
      b.className = 'btn tiny ghost';
      b.textContent = T('rebind');
      b.addEventListener('click', () => codeAction('rebind', r.id));
      opBox.appendChild(b);
    }
    if (r.status !== 'revoked') {
      const b = document.createElement('button');
      b.className = 'btn tiny ghost';
      b.textContent = T('revoke');
      b.addEventListener('click', () => codeAction('revoke', r.id));
      opBox.appendChild(b);
    }
    ops.appendChild(opBox);
    tr.appendChild(ops);

    body.appendChild(tr);
  }
  $('empty').classList.toggle('hidden', rows.length > 0);
}

async function codeAction(action, id) {
  const tip = action === 'revoke'
    ? (LANG === 'en' ? `Revoke code #${id}? This cannot be undone.` : `确认作废激活码 #${id}？作废后无法恢复。`)
    : (LANG === 'en' ? `Unbind #${id} so it can be activated on another machine?` : `确认解绑 #${id}？解绑后该码可重新激活。`);
  // 不用 window.confirm：Tauri 的 WebView 里它不弹（直接返回 false/undefined），
  // 所以用页面内的确认框，风格也和气泡一致。
  if (!(await askConfirm(tip))) return;
  // 确认后先盖上遮罩：请求本身也是要等的，别让人以为没点动
  setTableLoading(true);
  try {
    await invoke('admin_code_action', { action, id });
    await loadCodes();
    showToast(action === 'revoke' ? (LANG === 'en' ? 'Revoked' : '已作废') : (LANG === 'en' ? 'Unbound' : '已解绑'));
  } catch (e) {
    setTableLoading(false);
    setMsg('codes-msg', String(e));
  }
}

async function createCodes() {
  const count = Math.max(1, Math.min(200, Number($('n-count').value) || 1));
  const holder = $('n-holder').value.trim();
  const dept = $('n-dept').value.trim();
  const note = $('n-note').value.trim();
  const maxMajor = Math.max(1, Math.min(99, Number($('n-major').value) || 1));
  const btn = $('btn-new-create');
  const fields = Array.from($('new-sheet').querySelectorAll('input'));
  // 生成期间：按钮转圈、表单锁住，既防连点也让人看清正在提交
  setBtnBusy(btn, true, T('creating'));
  $('btn-new-cancel').disabled = true;
  fields.forEach((el) => { el.disabled = true; });
  setMsg('new-msg', '');
  try {
    const v = await invoke('admin_create_codes', { count, holder, dept, note, maxMajor });
    await loadCodes();
    // 生成后直接把码复制到剪贴板，然后关掉弹窗 + 轻提示，不留在表单里挡着表格
    const joined = v.codes.join('\n');
    const copied = await copyText(joined);
    if (copied) {
      showNewSheet(false);
      showToast(LANG === 'en'
        ? `Generated ${v.codes.length} · copied to clipboard`
        : `已生成 ${v.codes.length} 个 · 已复制到剪贴板`);
    } else {
      // 剪贴板写不进去时不能把码吞掉：留在表单里让人自己复制
      const out = $('new-out');
      out.textContent = `${T('created')} ${v.codes.length}:` + '\n' + joined;
      out.classList.remove('hidden');
      setMsg('new-msg', LANG === 'en' ? 'Clipboard unavailable, copy from below' : '剪贴板不可用，请从下方自行复制', true);
    }
  } catch (e) {
    setMsg('new-msg', String(e));
  } finally {
    setBtnBusy(btn, false);
    $('btn-new-cancel').disabled = false;
    fields.forEach((el) => { el.disabled = false; });
  }
}

function initCodes() {
  show('view-codes');
  loadCodes();
}

// ---------------- 事件 ----------------
// 新建表单和它的半透明遮罩一起显隐（遮罩点了也算取消）
function showNewSheet(on) {
  $('new-sheet').classList.toggle('hidden', !on);
  $('new-mask').classList.toggle('hidden', !on);
  if (on) {
    // 每次打开都是干净的一张表：上一次的提示和码清单不能带过来
    $('new-out').classList.add('hidden');
    setMsg('new-msg', '');
  }
}

// 页面内二次确认（Promise<boolean>）：解绑/作废这种不可撤销动作先问一次
let confirmResolve = null;
function askConfirm(text) {
  $('confirm-text').textContent = text;
  $('confirm-mask').classList.remove('hidden');
  $('confirm-box').classList.remove('hidden');
  return new Promise((resolve) => {
    confirmResolve = resolve;
  });
}

function finishConfirm(answer) {
  $('confirm-mask').classList.add('hidden');
  $('confirm-box').classList.add('hidden');
  const resolve = confirmResolve;
  confirmResolve = null;
  if (resolve) resolve(answer);
}

// 底部轻提示：生成成功 / 作废完成之类，1.8 秒自己消失
let toastTimer = null;
function showToast(text) {
  const el = $('toast');
  el.textContent = text;
  el.classList.remove('hidden');
  requestAnimationFrame(() => el.classList.add('show'));
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    el.classList.remove('show');
    setTimeout(() => el.classList.add('hidden'), 200);
  }, 1800);
}

function bind() {
  $('btn-activate').addEventListener('click', doActivate);
  $('code-input').addEventListener('keydown', (e) => { if (e.key === 'Enter') doActivate(); });
  $('btn-copy-fp').addEventListener('click', async () => {
    const ok = await copyText($('fp-val').textContent);
    if (ok) setMsg('activate-msg', T('copied'), true);
  });
  $('btn-activate-close').addEventListener('click', () => invoke('close_window', { label: 'license' }));

  $('btn-login').addEventListener('click', doLogin);
  $('admin-pass').addEventListener('keydown', (e) => { if (e.key === 'Enter') doLogin(); });
  $('btn-login-close').addEventListener('click', () => invoke('close_window', { label: 'license' }));

  $('btn-refresh').addEventListener('click', loadCodes);
  $('q').addEventListener('keydown', (e) => { if (e.key === 'Enter') loadCodes(); });
  $('status-filter').addEventListener('change', loadCodes);
  $('btn-new').addEventListener('click', () => showNewSheet(true));
  $('btn-new-cancel').addEventListener('click', () => showNewSheet(false));
  // 生成中（按钮转圈）不允许点遮罩把表单收走，否则成功提示会看不到
  $('new-mask').addEventListener('click', () => { if ($('btn-new-create').disabled) return; showNewSheet(false); });
  $('btn-new-create').addEventListener('click', createCodes);

  $('confirm-ok').addEventListener('click', () => finishConfirm(true));
  $('confirm-cancel').addEventListener('click', () => finishConfirm(false));
  $('confirm-mask').addEventListener('click', () => finishConfirm(false));
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && confirmResolve) {
      e.preventDefault();
      finishConfirm(false);
    }
  });
  $('btn-close-codes').addEventListener('click', () => invoke('close_window', { label: 'license' }));
}

applyI18n();
bind();

if (MODE === 'login') initLogin();
else if (MODE === 'codes') initCodes();
else initActivate();
