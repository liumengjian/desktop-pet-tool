// 磁盘清理窗口：垃圾清理 / 大文件 / C 盘专清 / 软件缓存 / 启动项管理。
// 只通过 Tauri 命令与后端交互，所有路径都由后端复核，界面不拼任意路径。
(function () {
  'use strict';

  // 屏蔽 WebView2 浏览器默认右键菜单（返回/刷新/另存为/打印/检查等）
  document.addEventListener('contextmenu', function (e) { e.preventDefault(); });

  var invoke = function (cmd, args) { return window.__TAURI__.core.invoke(cmd, args || {}); };
  var t = function (k, v) { return window.I18N.t(k, v); };
  var isEn = function () { return window.I18N.isEn(); };
  var $ = function (sel) { return document.querySelector(sel); };
  var $$ = function (sel, root) { return Array.prototype.slice.call((root || document).querySelectorAll(sel)); };

  var ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) { return ESC[c]; });
  }
  function fmtSize(n) {
    n = Number(n) || 0;
    if (n <= 0) return '0 B';
    var units = ['B', 'KB', 'MB', 'GB', 'TB'];
    var i = 0;
    var v = n;
    while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
    return (i === 0 ? String(Math.round(v)) : v.toFixed(v >= 100 ? 0 : 1)) + ' ' + units[i];
  }
  function fmtNum(n) {
    return (Number(n) || 0).toLocaleString(isEn() ? 'en-US' : 'zh-CN');
  }
  function pad(n) { return n < 10 ? '0' + n : String(n); }
  function fmtTime(unix) {
    if (!unix) return '';
    var d = new Date(unix * 1000);
    return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate()) +
      ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes());
  }
  function pct(part, total) {
    if (!total) return 0;
    return Math.max(1, Math.min(100, Math.round(part * 100 / total)));
  }
  function initial(name) {
    var s = String(name || '').trim();
    if (!s) return '?';
    var c = s.charAt(0);
    return /[a-z]/i.test(c) ? c.toUpperCase() : c;
  }
  function extOf(name) {
    var m = /\.([A-Za-z0-9]{1,5})$/.exec(String(name || ''));
    return m ? m[1].toLowerCase() : '·';
  }

  // ---------- 图标 ----------
  var ICONS = {
    folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
    download: '<path d="M12 4v10"/><path d="M8 10l4 4 4-4"/><path d="M5 20h14"/>',
    image: '<rect x="4" y="5" width="16" height="14" rx="2"/><circle cx="9" cy="10" r="1.3"/><path d="M4 16.5l4.5-4 3.5 3 3-2.5 5 4"/>',
    chip: '<rect x="7" y="7" width="10" height="10" rx="2"/><path d="M10 3.5v2M14 3.5v2M10 18.5v2M14 18.5v2M3.5 10h2M3.5 14h2M18.5 10h2M18.5 14h2"/>',
    alert: '<path d="M12 4.5l8.5 15h-17z"/><path d="M12 10v4M12 16.6h.01"/>',
    globe: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17"/><path d="M12 3.5c2.4 2.6 3.6 5.6 3.6 8.5s-1.2 5.9-3.6 8.5c-2.4-2.6-3.6-5.6-3.6-8.5S9.6 6.1 12 3.5z"/>',
    trash: '<path d="M4 7h16"/><path d="M9.5 7V5.2A1.2 1.2 0 0 1 10.7 4h2.6a1.2 1.2 0 0 1 1.2 1.2V7"/><path d="M6.5 7l.9 12.2A2 2 0 0 0 9.4 21h5.2a2 2 0 0 0 2-1.8L17.5 7"/><path d="M10.5 11v6M13.5 11v6"/>',
    drive: '<rect x="3.5" y="5" width="17" height="6" rx="2"/><rect x="3.5" y="13" width="17" height="6" rx="2"/><path d="M7 8h.01M7 16h.01"/>',
    layers: '<path d="M12 3.5l8.5 4.5-8.5 4.5L3.5 8z"/><path d="M3.5 13l8.5 4.5 8.5-4.5"/>',
    database: '<ellipse cx="12" cy="6.5" rx="7.5" ry="3"/><path d="M4.5 6.5v11c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3v-11"/><path d="M4.5 12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3"/>',
    puzzle: '<path d="M4 9.5h3.2a1.8 1.8 0 1 0 3.6 0H14v3.2a1.8 1.8 0 1 1 0 3.6V20H9.5v-3.2a1.8 1.8 0 1 1-3.6 0H4z"/>',
    moon: '<path d="M20 14.6A8.4 8.4 0 0 1 9.4 4 8.6 8.6 0 1 0 20 14.6z"/>',
    clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>',
    chevron: '<path d="M6 9.5l6 6 6-6"/>',
    file: '<path d="M14 3.5H7.5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2V8z"/><path d="M14 3.5V8h4.5"/>',
    archive: '<rect x="3.5" y="4" width="17" height="5" rx="1.6"/><path d="M5.2 9v8.6a2 2 0 0 0 2 2h9.6a2 2 0 0 0 2-2V9"/><path d="M10 12.5h4"/>',
    power: '<path d="M12 3.5v8"/><path d="M7 6.2a7 7 0 1 0 10 0"/>',
    search: '<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/>',
    grid: '<rect x="4" y="4" width="7" height="7" rx="1.6"/><rect x="13" y="4" width="7" height="7" rx="1.6"/><rect x="4" y="13" width="7" height="7" rx="1.6"/><rect x="13" y="13" width="7" height="7" rx="1.6"/>',
    scan: '<path d="M4 8V6a2 2 0 0 1 2-2h2"/><path d="M20 8V6a2 2 0 0 0-2-2h-2"/><path d="M4 16v2a2 2 0 0 0 2 2h2"/><path d="M20 16v2a2 2 0 0 1-2 2h-2"/><path d="M4 12h16"/>',
    broom: '<path d="M12 2.6V10"/><path d="M9.9 10h4.2l2.5 10.6H7.4z"/><path d="M11 13.6v5.6"/><path d="M13 13.6v5.6"/>',
  };

  function icon(name) {
    var inner = ICONS[name] || ICONS.folder;
    return '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" ' +
      'stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + inner + '</svg>';
  }

  function emptyState(iconName, text) {
    return '<div class="empty">' + icon(iconName) + '<span>' + esc(text) + '</span></div>';
  }

  // 未扫描时的引导卡：图标 + 标题 + 一行说明 + 要点标签
  function emptyBlock(iconName, title, desc, tags) {
    var chips = (tags || []).map(function (s) {
      return '<span class="empty-tag">' + esc(s) + '</span>';
    }).join('');
    return '<div class="empty"><div class="empty-card">' +
      '<span class="empty-ico">' + icon(iconName) + '</span>' +
      '<div class="empty-h">' + esc(title) + '</div>' +
      (desc ? '<div class="empty-d">' + esc(desc) + '</div>' : '') +
      (chips ? '<div class="empty-tags">' + chips + '</div>' : '') +
      '</div></div>';
  }

  // 三个扫描型 tab 的未扫描引导
  function junkEmptyBlock() {
    return emptyBlock('broom', t('disk.junk.emptyTitle'), t('disk.junk.emptyDesc'),
      [t('disk.junk.tag1'), t('disk.junk.tag2'), t('disk.junk.tag3')]);
  }

  var CAT_ICON = {
    temp_user: 'folder',
    temp_windows: 'folder',
    update_cache: 'download',
    delivery_opt: 'download',
    thumbnails: 'image',
    shader_cache: 'chip',
    crash_dumps: 'alert',
    error_reports: 'alert',
    cbs_logs: 'folder',
    inet_cache: 'globe',
    browser_cache: 'globe',
    recycle: 'trash',
    drivers: 'drive',
    leftovers: 'puzzle',
    registry: 'database',
  };
  var SYS_ICON = {
    hiberfil: 'moon',
    pagefile: 'chip',
    windows_old: 'layers',
    recycle: 'trash',
    restore: 'clock',
    winsxs: 'layers',
  };

  var S = {
    admin: false,
    disks: [],
    tab: 'junk',
    junk: null,
    selected: null,
    expanded: {},
    large: [],
    largeSel: {},
    largeDrives: {},
    largeMin: 500,
    largeScanned: false,
    cPath: null,
    cParent: null,
    cResult: null,
    cSystem: null,
    componentBytes: null,
    cache: null,
    cacheSel: {},
    startup: null,
    startupBusy: false,
    startupFilter: 'all',
    apps: [],
    appSizes: {},
    appBusy: {},
    appTotal: 0,
    appFilter: '',
    appsLoaded: false,
    sysProgress: {},
    busy: {},
  };

  // ---------- 通用 ----------
  var toastTimer = 0;
  function toast(msg, ms) {
    var el = $('#toast');
    el.textContent = msg;
    el.classList.remove('hidden');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () { el.classList.add('hidden'); }, ms || 3200);
  }

  var modalResolve = null;
  function askConfirm(title, body) {
    $('#modalTitle').textContent = title;
    $('#modalBody').textContent = body;
    $('#modal').classList.remove('hidden');
    return new Promise(function (resolve) { modalResolve = resolve; });
  }
  function closeModal(ok) {
    $('#modal').classList.add('hidden');
    var fn = modalResolve;
    modalResolve = null;
    if (fn) fn(!!ok);
  }

  function setIndet(sel, on) {
    var fill = document.querySelector(sel);
    if (!fill) return;
    var bar = fill.parentElement;
    if (bar) bar.classList.toggle('indet', !!on);
    if (!on) fill.style.width = '';
  }
  function finishBar(sel) {
    var fill = document.querySelector(sel);
    if (!fill) return;
    if (fill.parentElement) fill.parentElement.classList.remove('indet');
    fill.style.width = '';
  }
  function setBar(sel, percent) {
    var fill = document.querySelector(sel);
    if (!fill) return;
    if (fill.parentElement) fill.parentElement.classList.remove('indet');
    fill.style.width = Math.max(0, Math.min(100, percent)) + '%';
  }
  function setTabBadge(id, text) {
    var el = $('#' + id);
    if (!el) return;
    el.textContent = text || '';
    el.classList.toggle('hidden', !text);
  }

  // ---------- 磁盘 ----------
  function diskPill(d, active, interactive) {
    var usedPct = d.total ? Math.min(100, Math.round((d.total - d.free) * 100 / d.total)) : 0;
    var tag = interactive ? 'button' : 'span';
    var tip = t('disk.c.free', { size: fmtSize(d.free), total: fmtSize(d.total) });
    return '<' + tag + ' class="disk-pill' + (active ? ' active' : '') + '" data-letter="' + esc(d.letter) + '"' +
      (interactive ? ' type="button" title="' + esc(tip) + '"' : '') + '>' +
      '<b>' + esc(d.letter) + '</b>' +
      '<span class="disk-free">' + fmtSize(d.free) + '</span>' +
      '<span class="disk-meter"><i style="width:' + usedPct + '%"></i></span>' +
      '</' + tag + '>';
  }

  function renderDisks() {
    var junk = $('#junkDisks');
    if (junk) {
      junk.innerHTML = S.disks.map(function (d) { return diskPill(d, false, false); }).join('');
    }
    var large = $('#largeDisks');
    if (!large) return;
    large.innerHTML = S.disks.map(function (d) {
      return diskPill(d, !!S.largeDrives[d.letter], true);
    }).join('');
    large.querySelectorAll('.disk-pill').forEach(function (el) {
      el.addEventListener('click', function () {
        var letter = el.getAttribute('data-letter');
        if (S.largeDrives[letter]) delete S.largeDrives[letter];
        else S.largeDrives[letter] = true;
        renderDisks();
      });
    });
  }

  function fillTargetDrives() {
    var sel = $('#cTargetDrive');
    if (!sel) return;
    var prev = sel.value;
    var opts = S.disks.filter(function (d) { return d.letter.toUpperCase() !== 'C:'; });
    if (!opts.length) {
      sel.innerHTML = '<option value="">—</option>';
      return;
    }
    sel.innerHTML = opts.map(function (d) {
      return '<option value="' + esc(d.letter) + '">' + esc(d.letter) + ' · ' + fmtSize(d.free) + '</option>';
    }).join('');
    var keep = Array.prototype.some.call(sel.options, function (o) { return o.value === prev; });
    if (keep) sel.value = prev;
  }

  // ---------- 标签页 ----------
  var TABS = ['junk', 'large', 'cdrive', 'cache', 'startup'];
  var PANELS = {
    junk: '#panelJunk',
    large: '#panelLarge',
    cdrive: '#panelC',
    cache: '#panelCache',
    startup: '#panelStartup',
  };

  function moveIndicator() {
    var el = document.querySelector('.tab.active');
    var ind = $('#tabIndicator');
    if (!el || !ind) return;
    ind.style.left = el.offsetLeft + 'px';
    ind.style.width = el.offsetWidth + 'px';
  }

  function activateTab(tab, force) {
    if (TABS.indexOf(tab) < 0) tab = 'junk';
    if (S.tab === tab && !force) return;
    S.tab = tab;
    $$('.tab').forEach(function (el) {
      var on = el.getAttribute('data-tab') === tab;
      el.classList.toggle('active', on);
      el.setAttribute('aria-selected', on ? 'true' : 'false');
    });
    Object.keys(PANELS).forEach(function (key) {
      var panel = $(PANELS[key]);
      if (panel) panel.classList.toggle('hidden', key !== tab);
    });
    moveIndicator();
    if (tab === 'cdrive') {
      renderC();
      if (!S.cSystem && !S.busy.system) loadSystem();
    }
    if (tab === 'cache') renderCache();
    if (tab === 'startup') {
      renderStartup();
      if (!S.startup && !S.startupBusy) scanStartup();
    }
  }

  // ---------- 垃圾清理 ----------
  function junkTotals() {
    var cats = (S.junk && S.junk.categories) || [];
    var bytes = 0;
    var items = 0;
    var n = 0;
    cats.forEach(function (c) {
      bytes += c.bytes || 0;
      items += c.items || 0;
      if (c.bytes > 0) n++;
    });
    return { bytes: bytes, items: items, n: n };
  }

  function renderJunkHero() {
    var h = junkTotals();
    var scanned = !!S.junk;
    var big = $('#junkTotal');
    big.textContent = scanned ? fmtSize(h.bytes) : t('disk.notScanned');
    big.classList.toggle('muted', !scanned);
    $('#junkFiles').textContent = scanned ? fmtNum(S.junk.filesScanned || 0) : '—';
    $('#junkCats').textContent = scanned ? fmtNum(h.n) : '—';
    $('#junkStats').classList.toggle('hidden', !scanned);
    $('#junkHead').classList.toggle('hidden', !scanned);
    $('#junkFoot').classList.toggle('hidden', !scanned);
    big.closest('.hero').classList.toggle('compact', !scanned);
    setTabBadge('tabJunkBadge', scanned && h.bytes ? fmtSize(h.bytes) : '');
  }

  function junkRow(c) {
    var key = 'disk.cat.' + c.id;
    var title = t(key);
    if (title === key) title = c.id;
    var desc = t(key + '.desc');
    if (desc === key + '.desc') desc = '';
    var disabled = c.needsAdmin && !S.admin;
    var checked = !!S.selected && !!S.selected[c.id] && !disabled;
    var badges = '';
    if (c.needsAdmin) badges += '<span class="badge small warn">' + esc(t('disk.badge.admin')) + '</span>';
    if (c.needsConfirm) badges += '<span class="badge small danger">' + esc(t('disk.badge.confirm')) + '</span>';
    var hasEntries = !!(c.entries && c.entries.length);
    var expanded = !!S.expanded[c.id];
    var entries = '';
    if (expanded && hasEntries) {
      var rows = c.entries.slice(0, 40).map(function (e) {
        return '<div class="entry-row"><span class="en" title="' + esc(e.path) + '">' +
          esc(e.label || e.path) + '</span><span class="es">' + fmtSize(e.size) + '</span>' +
          (e.detail ? '<span class="ed">' + esc(e.detail) + '</span>' : '') + '</div>';
      }).join('');
      entries = '<div class="cat-entries">' +
        (rows || '<div class="entry-row"><span class="en">' + esc(c.note || '—') + '</span></div>') +
        '</div>';
    }
    var noteKey = {
      drivers: 'disk.junk.driverNote',
      leftovers: 'disk.junk.leftoverNote',
      registry: 'disk.junk.registryNote',
      recycle: 'disk.junk.recycleNote',
    }[c.id];
    var note = c.note || (noteKey ? t(noteKey) : '');

    return '<div class="cat' + (checked ? ' checked' : '') + (disabled ? ' locked' : '') + '" data-id="' + esc(c.id) + '">' +
      '<div class="cat-row">' +
      '<label class="check cb-only"><input type="checkbox" class="cat-check" data-id="' + esc(c.id) + '"' +
      (checked ? ' checked' : '') + (disabled ? ' disabled' : '') + '></label>' +
      '<span class="cat-ico">' + icon(CAT_ICON[c.id] || 'folder') + '</span>' +
      '<div class="cat-main" title="' + esc([desc, note].filter(Boolean).join('\n')) + '">' +
      '<div class="cat-title"><span class="cat-name">' + esc(title) + '</span>' + badges + '</div>' +
      '</div>' +
      '<div class="cat-size"><b' + (c.bytes ? '' : ' class="zero"') + '>' + fmtSize(c.bytes) + '</b>' +
      (c.items > 0 ? '<em>' + esc(t('disk.junk.files', { n: fmtNum(c.items) })) + '</em>' : '') + '</div>' +
      (hasEntries
        ? '<button class="cat-more' + (expanded ? ' open' : '') + '" data-id="' + esc(c.id) + '" title="' +
          esc(t('disk.junk.entries')) + '">' + icon('chevron') + '</button>'
        : '<span class="cat-more-gap"></span>') +
      '</div>' + entries + '</div>';
  }

  function renderJunk() {
    var report = S.junk;
    if (!report) return;
    if (!S.selected) {
      S.selected = {};
      report.categories.forEach(function (c) {
        if (c.defaultOn && c.bytes > 0 && !(c.needsAdmin && !S.admin)) S.selected[c.id] = true;
      });
    }
    $('#junkList').innerHTML = report.categories.map(junkRow).join('') ||
      emptyState('broom', t('disk.junk.noJunk'));
    $('#junkList').classList.toggle('empty-only', !report.categories.length);
    renderJunkHero();
    syncJunkSummary();
  }

  function junkCats(id) {
    if (!S.junk) return [];
    return S.junk.categories.filter(function (c) { return c.id === id; });
  }

  function syncJunkSummary() {
    var cats = S.junk ? S.junk.categories : [];
    var sel = S.selected || {};
    var count = 0;
    var bytes = 0;
    cats.forEach(function (c) {
      if (sel[c.id]) { count++; bytes += c.bytes || 0; }
    });
    $('#junkSummary').textContent = count
      ? t('disk.junk.selected', { n: count, size: fmtSize(bytes) })
      : t('disk.junk.none');
    var enabled = cats.filter(function (c) { return !(c.needsAdmin && !S.admin); });
    var allOn = enabled.length > 0 && enabled.every(function (c) { return !!sel[c.id]; });
    $('#junkAll').checked = allOn;
    $('#junkAll').indeterminate = !allOn && enabled.some(function (c) { return !!sel[c.id]; });
    $('#junkClean').disabled = count === 0 || !!S.busy.junk;
  }

  async function scanJunk() {
    if (S.busy.junk) return;
    S.busy.junk = true;
    S.selected = null;
    $('#junkClean').disabled = true;
    $('#junkScan').disabled = true;
    $('#junkCancel').classList.remove('hidden');
    $('#junkMeta').textContent = t('disk.working');
    setIndet('#junkBar', true);
    try {
      var report = await invoke('junk_scan');
      S.junk = report;
      S.expanded = {};
      renderJunk();
      $('#junkMeta').textContent = t('disk.junk.scanDone', { n: fmtNum(report.filesScanned) });
    } catch (e) {
      $('#junkMeta').textContent = '';
      toast(t('disk.toast.failed', { err: String(e) }), 5000);
    } finally {
      S.busy.junk = false;
      $('#junkScan').disabled = false;
      $('#junkCancel').classList.add('hidden');
      finishBar('#junkBar');
      syncJunkSummary();
    }
  }

  async function cleanJunk() {
    var ids = Object.keys(S.selected || {}).filter(function (k) { return !!S.selected[k]; });
    if (!ids.length) { toast(t('disk.toast.noSelection')); return; }
    var cats = ids.map(function (id) { return junkCats(id)[0]; }).filter(Boolean);
    if (cats.some(function (c) { return c.needsAdmin; }) && !S.admin) {
      toast(t('disk.needAdmin'), 4200);
      return;
    }
    var bytes = cats.reduce(function (a, c) { return a + c.bytes; }, 0);
    var lines = cats.map(function (c) {
      var title = t('disk.cat.' + c.id);
      return '· ' + (title === 'disk.cat.' + c.id ? c.id : title) + '  ' + fmtSize(c.bytes);
    }).join('\n');
    var body = t('disk.confirmClean', { n: cats.length, size: fmtSize(bytes) }) + '\n' + lines;
    var recycle = cats.filter(function (c) { return c.id === 'recycle'; })[0];
    if (recycle) {
      body += '\n\n' + t('disk.confirmRecycle', { size: fmtSize(recycle.bytes), n: fmtNum(recycle.items) });
    }
    if (!(await askConfirm(t('disk.confirmTitle'), body))) return;

    S.busy.junk = true;
    $('#junkClean').disabled = true;
    $('#junkMeta').textContent = t('disk.cleaning');
    setIndet('#junkBar', true);
    try {
      var res = await invoke('junk_clean', { ids: ids, confirm: true });
      var msg = t('disk.toast.cleanDone', { size: fmtSize(res.freed) });
      if (res.failed) msg += ' · ' + t('disk.resultFail', { n: res.failed });
      toast(msg, 4200);
      S.busy.junk = false;
      await scanJunk();
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.junk = false;
      finishBar('#junkBar');
      syncJunkSummary();
    }
  }

  // ---------- 大文件 ----------
  var LARGE_LIMIT = 500;

  function renderLarge() {
    var list = S.large;
    var wrap = $('#largeList');
    var hero = $('#largeBig').closest('.hero');
    if (!list.length) {
      wrap.innerHTML = S.largeScanned
        ? emptyState('file', t('disk.large.empty', { size: S.largeMin + ' MB' }))
        : emptyBlock('file', t('disk.large.emptyTitle'), t('disk.large.emptyDesc'),
          [t('disk.large.tag1'), t('disk.large.tag2')]);
      $('#largeBig').textContent = S.largeScanned ? fmtSize(0) : t('disk.notScanned');
      $('#largeBig').classList.toggle('muted', !S.largeScanned);
      $('#largeMeta').textContent = S.largeScanned ? t('disk.large.emptyMeta', { size: S.largeMin + ' MB' }) : '';
      $('#largeSummary').textContent = t('disk.large.none');
      $('#largeDelete').disabled = true;
      $('#largeStats').classList.add('hidden');
      $('#largeHead').classList.add('hidden');
      $('#largeFoot').classList.add('hidden');
      wrap.closest('.table').classList.add('empty-only');
      hero.classList.toggle('compact', !S.largeScanned);
      return;
    }
    hero.classList.remove('compact');
    $('#largeBig').textContent = fmtSize(list.reduce(function (a, f) { return a + f.size; }, 0));
    $('#largeBig').classList.remove('muted');
    $('#largeMeta').textContent = t('disk.large.metaShort', { n: fmtNum(list.length), size: S.largeMin + ' MB' });
    $('#largeStats').classList.remove('hidden');
    $('#largeCount').textContent = fmtNum(list.length);
    $('#largeHead').classList.remove('hidden');
    $('#largeFoot').classList.remove('hidden');
    wrap.closest('.table').classList.remove('empty-only');
    var shown = list.slice(0, LARGE_LIMIT);
    var html = shown.map(function (f) {
      var checked = !!S.largeSel[f.path];
      return '<div class="row-file' + (checked ? ' checked' : '') + '">' +
        '<label class="check cb-only"><input type="checkbox" class="file-check" data-path="' + esc(f.path) + '"' +
        (checked ? ' checked' : '') + '></label>' +
        '<span class="ext" title="' + esc(extOf(f.name)) + '">' + esc(extOf(f.name)) + '</span>' +
        '<div class="file-main"><div class="file-name" title="' + esc(f.path) + '">' + esc(f.name) + '</div>' +
        '<div class="file-dir" title="' + esc(f.dir) + '">' + esc(f.dir) + '</div></div>' +
        '<div class="file-size">' + fmtSize(f.size) + '</div>' +
        '<div class="file-time">' + esc(fmtTime(f.modified)) + '</div>' +
        '<div class="file-op">' +
        '<button class="icon-btn reveal" data-path="' + esc(f.path) + '" title="' + esc(t('disk.reveal')) + '">' +
        icon('folder') + '</button>' +
        '<button class="icon-btn danger row-del" data-path="' + esc(f.path) + '" title="' +
        esc(t('disk.large.deleteOne')) + '">' + icon('trash') + '</button>' +
        '</div></div>';
    }).join('');
    if (list.length > LARGE_LIMIT) {
      html += '<div class="empty"><span>' + esc(t('disk.large.limit', { n: LARGE_LIMIT })) + '</span></div>';
    }
    wrap.innerHTML = html;
    syncLargeSummary();
  }

  function syncLargeSummary() {
    var paths = Object.keys(S.largeSel).filter(function (k) { return !!S.largeSel[k]; });
    var byPath = {};
    S.large.forEach(function (f) { byPath[f.path] = f.size; });
    var bytes = paths.reduce(function (a, p) { return a + (byPath[p] || 0); }, 0);
    $('#largeSummary').textContent = paths.length
      ? t('disk.large.selected', { n: paths.length, size: fmtSize(bytes) })
      : t('disk.large.none');
    $('#largeSelN').textContent = fmtNum(paths.length);
    $('#largeDelete').disabled = paths.length === 0 || !!S.busy.large;
    var visible = S.large.slice(0, LARGE_LIMIT);
    var checkedVisible = visible.filter(function (f) { return S.largeSel[f.path]; }).length;
    $('#largeAll').checked = visible.length > 0 && checkedVisible === visible.length;
    $('#largeAll').indeterminate = checkedVisible > 0 && !$('#largeAll').checked;
  }

  async function scanLarge() {
    if (S.busy.large) return;
    var drives = Object.keys(S.largeDrives).filter(function (k) { return !!S.largeDrives[k]; });
    if (!drives.length) { toast(t('disk.toast.noSelection')); return; }
    S.busy.large = true;
    S.largeSel = {};
    $('#largeScan').disabled = true;
    $('#largeCancel').classList.remove('hidden');
    $('#largeMeta').textContent = t('disk.working');
    setIndet('#largeBar', true);
    try {
      var list = await invoke('large_scan', { drives: drives, minMb: S.largeMin });
      S.large = list || [];
      S.largeScanned = true;
      renderLarge();
    } catch (e) {
      $('#largeMeta').textContent = '';
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.large = false;
      $('#largeScan').disabled = false;
      $('#largeCancel').classList.add('hidden');
      finishBar('#largeBar');
      syncLargeSummary();
    }
  }

  async function deleteLargeOne(path) {
    if (S.busy.large) return;
    var f = S.large.filter(function (x) { return x.path === path; })[0];
    var body = t('disk.large.confirmOne', { size: f ? fmtSize(f.size) : '' }) + '\n' + path;
    if (!(await askConfirm(t('disk.confirmTitle'), body))) return;

    S.busy.large = true;
    setIndet('#largeBar', true);
    $('#largeMeta').textContent = t('disk.cleaning');
    try {
      var res = await invoke('large_delete', { paths: [path] });
      var msg = t('disk.toast.cleanDone', { size: fmtSize(res.freed) });
      if (res.failed) msg += ' · ' + t('disk.resultFail', { n: res.failed });
      toast(msg, 4200);
      if (!res.failed) {
        S.large = S.large.filter(function (x) { return x.path !== path; });
        delete S.largeSel[path];
        renderLarge();
      }
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.large = false;
      finishBar('#largeBar');
      syncLargeSummary();
    }
  }

  async function deleteLarge() {
    var paths = Object.keys(S.largeSel).filter(function (k) { return !!S.largeSel[k]; });
    if (!paths.length) { toast(t('disk.toast.noSelection')); return; }
    var byPath = {};
    S.large.forEach(function (f) { byPath[f.path] = f.size; });
    var bytes = paths.reduce(function (a, p) { return a + (byPath[p] || 0); }, 0);
    var sample = paths.slice(0, 8).map(function (p) { return '· ' + p; }).join('\n');
    if (paths.length > 8) sample += '\n…';
    var body = t('disk.large.confirm', { n: paths.length, size: fmtSize(bytes) }) + '\n' + sample;
    if (!(await askConfirm(t('disk.confirmTitle'), body))) return;

    S.busy.large = true;
    $('#largeDelete').disabled = true;
    setIndet('#largeBar', true);
    $('#largeMeta').textContent = t('disk.cleaning');
    try {
      var res = await invoke('large_delete', { paths: paths });
      var msg = t('disk.toast.cleanDone', { size: fmtSize(res.freed) });
      if (res.failed) msg += ' · ' + t('disk.resultFail', { n: res.failed });
      toast(msg, 4200);
      S.large = S.large.filter(function (f) { return !S.largeSel[f.path]; });
      S.largeSel = {};
      renderLarge();
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.large = false;
      finishBar('#largeBar');
      syncLargeSummary();
    }
  }

  // ---------- C 盘 ----------
  var DONUT_R = 50;
  var DONUT_C = 2 * Math.PI * DONUT_R;

  function renderC() {
    var c = S.disks.filter(function (d) { return d.letter.toUpperCase() === 'C:'; })[0];
    if (c) {
      var used = Math.max(0, c.total - c.free);
      var usedPct = c.total ? Math.round(used * 100 / c.total) : 0;
      var donut = $('#cDonut');
      if (donut) {
        donut.style.strokeDasharray = DONUT_C.toFixed(2);
        donut.style.strokeDashoffset = (DONUT_C * (1 - usedPct / 100)).toFixed(2);
      }
      if ($('#cDonutPct')) $('#cDonutPct').textContent = usedPct + '%';
      if ($('#cUsed')) $('#cUsed').textContent = fmtSize(used);
      if ($('#cFreeSize')) $('#cFreeSize').textContent = fmtSize(c.free);
      if ($('#cTotalSize')) $('#cTotalSize').textContent = fmtSize(c.total);
    }
    fillTargetDrives();
    if (S.cResult) renderGroups();
    else {
      $('#cGroupsWrap').classList.add('hidden');
      $('#cSpaceEmpty').classList.remove('hidden');
    }
    renderSystem();
    renderApps();
  }

  function crumbHtml(path) {
    var raw = String(path || '');
    var parts = raw.split(/[\\/]+/).filter(Boolean);
    var nodes = [];
    var acc = '';
    parts.forEach(function (p, i) {
      acc = i === 0 ? p + '\\' : (acc.charAt(acc.length - 1) === '\\' ? acc : acc + '\\') + p;
      nodes.push({ label: p, path: acc, root: i === 0 });
    });
    if (!nodes.length) return '<span class="crumb last">' + esc(raw || '—') + '</span>';
    return nodes.map(function (n, i) {
      var last = i === nodes.length - 1;
      return '<button class="crumb' + (last ? ' last' : '') + '" data-path="' + esc(n.path) + '"' +
        (last ? ' tabindex="-1"' : '') + '>' + esc(n.label) + '</button>' +
        (last ? '' : '<span class="crumb-sep">›</span>');
    }).join('');
  }

  function renderGroups() {
    var r = S.cResult;
    if (!r) return;
    $('#cGroupsWrap').classList.remove('hidden');
    $('#cSpaceEmpty').classList.add('hidden');
    $('#cPathCrumbs').innerHTML = '<span class="crumb-ico">' + icon('drive') + '</span>' + crumbHtml(r.path);
    $('#cUp').classList.toggle('hidden', !S.cParent);
    var groups = r.groups || [];
    var total = r.total || 0;
    $('#cMeta').textContent = t('disk.c.total', { size: fmtSize(total) }) +
      (r.canceled ? ' · ' + t('disk.canceled') : '');
    $('#cGroups').innerHTML = groups.length ? groups.map(function (g) {
      var rootFiles = !!g.rootFiles;
      var label = rootFiles ? t('disk.c.rootFiles') : (g.name || g.path);
      var width = pct(g.size, total);
      return '<div class="group-row' + (rootFiles ? ' static' : '') + '" data-path="' + esc(g.path) + '">' +
        '<span class="group-name">' + icon(rootFiles ? 'layers' : 'folder') +
        '<b title="' + esc(rootFiles ? label : g.path) + '">' + esc(label) + '</b></span>' +
        '<span class="group-bar"><i style="width:' + width + '%"></i></span>' +
        '<span class="group-pct">' + width + '%</span>' +
        '<span class="group-size">' + fmtSize(g.size) + '</span>' +
        '<span class="group-files">' + esc(t('disk.c.files', { n: fmtNum(g.files) })) + '</span></div>';
    }).join('') : emptyState('folder', t('disk.c.emptyGroup'));
  }

  async function analyzeC(path) {
    if (S.busy.cdrive) return;
    S.busy.cdrive = true;
    $('#cAnalyze').disabled = true;
    $('#cCancel').classList.remove('hidden');
    $('#cMeta').textContent = t('disk.c.analyzing', { path: path || 'C:\\' });
    setIndet('#cProgBar', true);
    try {
      var res = await invoke('cdrive_analyze', path ? { path: path } : {});
      S.cResult = res;
      S.cPath = res.path;
      S.cParent = res.parent;
      renderGroups();
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.cdrive = false;
      $('#cAnalyze').disabled = false;
      $('#cCancel').classList.add('hidden');
      setIndet('#cProgBar', false);
      renderC();
    }
  }

  function renderSystem() {
    var r = S.cSystem;
    if (!r) {
      $('#cReclaim').textContent = '';
      $('#cSystem').innerHTML = emptyState('drive', t('disk.c.systemHint'));
      return;
    }
    $('#cReclaim').textContent = t('disk.c.reclaimable', { size: fmtSize(r.reclaimable) });
    $('#cSystem').innerHTML = r.items.map(function (item) {
      var name = t('disk.c.sys.' + item.id);
      if (name === 'disk.c.sys.' + item.id) name = item.id;
      var descKey = 'disk.c.sys.' + item.id + '.desc';
      var desc = t(descKey);
      if (desc === descKey) desc = item.detail || '';
      if (item.id === 'winsxs') {
        if (item.detail === 'admin') desc = t('disk.c.componentAdmin');
        else if (item.detail === 'dism_failed') desc = t('disk.c.componentFailed');
        else if (item.detail === 'dism_analyzed') desc = t('disk.c.componentMeasured');
      }
      var measuring = item.id === 'winsxs' && (!!S.busy.component || item.detail === 'dism');
      var sizeText;
      if (measuring) sizeText = t('disk.c.componentAnalyzing');
      else if (item.bytes > 0) sizeText = fmtSize(item.bytes);
      else if (item.detail === 'vss' || item.id === 'winsxs') sizeText = t('disk.c.notMeasured');
      else sizeText = fmtSize(0);
      var needAdmin = item.id !== 'recycle' && item.id !== 'pagefile';
      var canRun = item.id !== 'pagefile' && (item.available || item.id === 'restore' || item.id === 'winsxs');
      var sp = S.sysProgress[item.id];
      var percent = sp && sp.total > 0 ? Math.min(100, Math.round((sp.bytes || 0) * 100 / sp.total)) : null;
      var prog = '';
      if (sp) {
        prog = '<div class="sys-prog"><div class="bar' + (percent == null ? ' indet' : '') + '">' +
          '<i style="width:' + (percent == null ? 35 : percent) + '%"></i></div>' +
          '<span>' + esc(percent == null ? t('disk.c.sysRunning') : t('disk.c.sysPercent', { pct: percent })) +
          '</span></div>';
      }
      var btn = '';
      if (canRun) {
        btn = '<button class="btn sm sys-run" data-id="' + esc(item.id) + '"' +
          (S.busy.system ? ' disabled' : '') + (needAdmin && !S.admin ? ' data-admin="1"' : '') + '>' +
          esc(t('disk.c.run')) + '</button>';
      }
      return '<div class="sys-card" title="' + esc([name, desc].filter(Boolean).join('\n')) + '">' +
        '<div class="sys-head"><span class="sys-ico">' + icon(SYS_ICON[item.id] || 'drive') + '</span>' +
        '<span class="sys-name">' + esc(name) + '</span>' +
        (needAdmin && !S.admin ? '<span class="badge small warn">' + esc(t('disk.badge.admin')) + '</span>' : '') +
        '</div>' +
        '<div class="sys-size">' + esc(sizeText) + '</div>' + prog +
        '<div class="sys-act">' + btn + '</div></div>';
    }).join('');
  }

  async function measureComponent() {
    if (!S.cSystem || !S.admin || S.busy.component) return;
    S.busy.component = true;
    renderSystem();
    var item = (S.cSystem.items || []).filter(function (i) { return i.id === 'winsxs'; })[0];
    try {
      var bytes = await invoke('cdrive_component_size');
      S.componentBytes = Number(bytes) || 0;
      if (item) { item.bytes = S.componentBytes; item.detail = 'dism_analyzed'; }
    } catch (e) {
      if (item) { item.bytes = 0; item.detail = 'dism_failed'; }
    } finally {
      S.busy.component = false;
      renderSystem();
    }
  }

  async function loadSystem() {
    if (S.busy.system) return;
    S.busy.system = true;
    $('#cSystemScan').disabled = true;
    try {
      S.cSystem = await invoke('cdrive_system');
      var win = (S.cSystem.items || []).filter(function (i) { return i.id === 'winsxs'; })[0];
      if (win && S.componentBytes !== null) {
        win.bytes = S.componentBytes;
        win.detail = 'dism_analyzed';
      }
      renderSystem();
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.system = false;
      $('#cSystemScan').disabled = false;
    }
    if (S.admin && S.componentBytes === null) setTimeout(measureComponent, 0);
  }

  async function runSystemAction(id) {
    if (!id) return;
    if (id !== 'recycle' && !S.admin) {
      toast(t('disk.toast.needAdmin'), 4200);
      return;
    }
    var name = t('disk.c.sys.' + id);
    if (!(await askConfirm(t('disk.confirmTitle'), t('disk.c.confirmSys', { name: name })))) return;
    if (id === 'winsxs') toast(t('disk.c.dismHint'), 6000);
    S.busy.system = true;
    S.sysProgress[id] = { stage: 'start', bytes: 0, total: 0 };
    renderSystem();
    try {
      var res = await invoke('cdrive_action', { id: id, confirm: true });
      var msg = res.freed > 0 ? t('disk.toast.cleanDone', { size: fmtSize(res.freed) }) : t('disk.toast.scanDone');
      if (res.failed) msg = t('disk.toast.failed', { err: res.failedItems[0] || '' });
      toast(msg, 5200);
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 6000);
    } finally {
      delete S.sysProgress[id];
      S.busy.system = false;
      if (id === 'winsxs') S.componentBytes = null;
      renderSystem();
      await loadSystem();
      try {
        S.disks = await invoke('cleanup_disks');
        renderDisks();
        renderC();
      } catch (e2) { /* ignore */ }
    }
  }

  // ---------- 应用 ----------
  function appSize(a) {
    return typeof a.size === 'number' ? a.size : (S.appSizes[a.path] || 0);
  }

  function renderApps() {
    var apps = S.apps || [];
    var wrap = $('#cApps');
    if (!wrap) return;
    if (!S.appsLoaded && !S.busy.apps) {
      wrap.innerHTML = emptyState('grid', t('disk.c.appEmpty'));
      return;
    }
    if (!apps.length) {
      wrap.innerHTML = emptyState('grid', t('disk.c.emptyApps'));
      if (!S.busy.apps) $('#cAppsMeta').textContent = '';
      return;
    }
    var q = (S.appFilter || '').trim().toLowerCase();
    var shown = q ? apps.filter(function (a) {
      return String(a.name || '').toLowerCase().indexOf(q) >= 0 ||
        String(a.path || '').toLowerCase().indexOf(q) >= 0;
    }) : apps;
    if (!S.busy.apps) {
      $('#cAppsMeta').textContent = q
        ? t('disk.c.appFiltered', { n: fmtNum(shown.length), total: fmtNum(apps.length) })
        : t('disk.c.appList', { n: apps.length });
    }
    if (!shown.length) {
      wrap.innerHTML = emptyState('search', t('disk.c.appNoMatch'));
      return;
    }
    var maxSize = apps.reduce(function (m, a) { return Math.max(m, appSize(a)); }, 0);
    var target = $('#cTargetDrive') ? $('#cTargetDrive').value : '';
    var computing = !!S.busy.apps;
    var anyBusy = Object.keys(S.appBusy).length > 0;
    wrap.innerHTML = shown.map(function (a) {
      var size = appSize(a);
      var busyInfo = S.appBusy[a.path];
      var percent = busyInfo && busyInfo.total > 0
        ? Math.min(100, Math.round((busyInfo.bytes || 0) * 100 / busyInfo.total)) : null;
      var stageText = '';
      if (busyInfo) {
        if (busyInfo.kind === 'uninstall') {
          stageText = busyInfo.stage === 'cleanup' ? t('disk.c.cleaningLeftover') : t('disk.c.uninstalling');
        } else {
          stageText = percent == null ? t('disk.c.migrating') : t('disk.c.migratingPct', { pct: percent });
        }
      }
      return '<div class="app-row" data-path="' + esc(a.path) + '">' +
        '<span class="app-ico">' + esc(initial(a.name)) + '</span>' +
        '<div class="app-main"><div class="app-name" title="' + esc(a.name) + '">' + esc(a.name) +
        (a.version ? '<span class="meta">' + esc(a.version) + '</span>' : '') + '</div>' +
        '<div class="app-path" title="' + esc(a.path) + '">' + esc(a.path) + '</div>' +
        (busyInfo ? '<div class="app-prog"><div class="bar' + (percent == null ? ' indet' : '') + '">' +
          '<i style="width:' + (percent == null ? 35 : percent) + '%"></i></div>' +
          '<span>' + esc(stageText) + '</span></div>' : '') +
        '</div>' +
        '<div class="app-size">' + esc(computing ? '—' : fmtSize(size)) +
        '<span class="app-bar"><i style="width:' + pct(size, maxSize) + '%"></i></span></div>' +
        '<div class="app-actions">' +
        '<button class="btn sm app-uninstall" data-path="' + esc(a.path) + '"' +
        (busyInfo || computing || anyBusy ? ' disabled' : '') + '>' +
        esc(busyInfo && busyInfo.kind === 'uninstall' ? t('disk.c.uninstalling') : t('disk.c.uninstall')) + '</button>' +
        '<button class="btn sm app-migrate" data-path="' + esc(a.path) + '"' +
        (busyInfo || computing || anyBusy || !target ? ' disabled' : '') + '>' +
        esc(busyInfo && busyInfo.kind === 'migrate' ? t('disk.c.migrating') : t('disk.c.migrate')) + '</button>' +
        '</div></div>';
    }).join('');
  }

  async function loadApps() {
    if (S.busy.apps) return;
    S.busy.apps = true;
    $('#cAppsScan').disabled = true;
    $('#cApps').innerHTML = emptyState('scan', t('disk.working'));
    try {
      S.apps = await invoke('apps_list');
      S.appSizes = {};
      S.appTotal = S.apps.length;
      S.appsLoaded = true;
      if (S.apps.length) {
        renderApps();
        $('#cAppsMeta').textContent = t('disk.c.sizing', { n: '0', total: fmtNum(S.appTotal) });
        var list = await invoke('apps_sizes', { paths: S.apps.map(function (a) { return a.path; }) });
        (list || []).forEach(function (x) {
          S.appSizes[x.path] = x.size;
          S.apps.forEach(function (a) { if (a.path === x.path) a.size = x.size; });
        });
        S.apps.sort(function (a, b) { return (b.size || 0) - (a.size || 0); });
      }
      renderApps();
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.apps = false;
      $('#cAppsScan').disabled = false;
      renderApps();
      fillTargetDrives();
    }
  }

  async function migrateApp(path) {
    var app = S.apps.filter(function (a) { return a.path === path; })[0];
    if (!app) return;
    if (!S.admin) {
      toast(t('disk.toast.needAdmin'), 4200);
      return;
    }
    var target = $('#cTargetDrive').value;
    if (!target) { toast(t('disk.toast.noSelection')); return; }
    var name = app.name || path;
    var sizeNote = S.appSizes[path] != null ? fmtSize(S.appSizes[path]) : (isEn() ? 'the whole folder' : '整个目录');
    var body = (isEn()
      ? 'Move "' + name + '" to ' + target + '\\AppMoved and leave a junction at the original path?\nQuit the app first. This moves ' + sizeNote + '.'
      : '将「' + name + '」移动到 ' + target + '\\AppMoved，并在原路径建立目录联接？\n请先退出该应用。将移动' + sizeNote + '。');
    if (!(await askConfirm(t('disk.confirmTitle'), body))) return;

    S.appBusy[path] = {
      kind: 'migrate',
      stage: 'start',
      bytes: 0,
      total: S.appSizes[path] || (app.size || 0),
    };
    renderApps();
    try {
      var res = await invoke('apps_migrate', { path: path, targetDrive: target, confirm: true });
      if (res.ok) {
        toast(t('disk.c.migrated', { target: res.target, size: fmtSize(res.bytes) }), 4600);
        S.apps = S.apps.filter(function (a) { return a.path !== path; });
        try { S.disks = await invoke('cleanup_disks'); } catch (e2) { /* ignore */ }
        renderDisks();
        fillTargetDrives();
        renderC();
      } else {
        toast(t('disk.toast.migrateFail', { note: res.note }), 6000);
      }
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 6000);
    } finally {
      delete S.appBusy[path];
      renderApps();
    }
  }

  async function uninstallApp(path) {
    var app = S.apps.filter(function (a) { return a.path === path; })[0];
    if (!app) return;
    var name = app.name || path;
    var body = (isEn()
      ? 'Run "' + name + '" own uninstaller, then delete leftover files in its install folder?\nQuit the app first. User data in AppData or documents is kept.'
      : '将启动「' + name + '」自带的卸载程序，完成后删除安装目录里的残留文件？\n请先退出该应用。AppData、文档等用户数据会保留。');
    if (!(await askConfirm(t('disk.c.uninstallTitle'), body))) return;

    S.appBusy[path] = { kind: 'uninstall', stage: 'uninstall', bytes: 0, total: 0 };
    renderApps();
    try {
      var res = await invoke('apps_uninstall', { path: path, confirm: true });
      if (res.ok) {
        if (res.freed > 0) toast(t('disk.c.uninstallDone', { size: fmtSize(res.freed) }), 4200);
        else toast(t('disk.c.uninstalled'), 4200);
        S.apps = S.apps.filter(function (a) { return a.path !== path; });
        try { S.disks = await invoke('cleanup_disks'); } catch (e2) { /* ignore */ }
        renderDisks();
        fillTargetDrives();
        renderC();
      } else {
        toast(t('disk.c.uninstallFail', { note: res.note }), 6000);
      }
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 6000);
    } finally {
      delete S.appBusy[path];
      renderApps();
    }
  }

  // ---------- 软件缓存 ----------
  var CACHE_BUCKET_IDS = ['d7', 'd30', 'd90', 'd180', 'old'];

  function cacheText(id, suffix) {
    var key = 'disk.cache.cat.' + id + (suffix || '');
    var val = t(key);
    return val === key ? '' : val;
  }

  function cacheAppText(app) {
    var key = 'disk.cache.app.' + app;
    var val = t(key);
    return val === key ? app : val;
  }

  function cacheItemText(cat) {
    var name = cacheText(cat.id) || cat.id;
    var idx = name.indexOf(' · ');
    return idx >= 0 ? name.slice(idx + 3) : name;
  }

  function cacheBucketText(id) {
    var key = 'disk.cache.bucket.' + id;
    var val = t(key);
    return val === key ? id : val;
  }

  function cacheBucketTip(id) {
    var key = 'disk.cache.bucket.' + id + '.tip';
    var val = t(key);
    return val === key ? cacheBucketText(id) : val;
  }

  function cacheBucketOf(cat, id) {
    var list = cat.buckets || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].id === id) return list[i];
    }
    return null;
  }

  function cacheTotals(cats) {
    var bytes = 0;
    var files = 0;
    cats.forEach(function (c) {
      bytes += c.bytes || 0;
      files += c.files || 0;
    });
    var groups = {};
    cats.forEach(function (c) { groups[c.app] = true; });
    return { bytes: bytes, files: files, apps: Object.keys(groups).length };
  }

  function renderCache() {
    var report = S.cache;
    var list = $('#cacheList');
    var head = $('#cacheHead');
    if (!list || !head) return;
    if (!report) {
      var scanning = !!S.busy.cache;
      var big = $('#cacheTotal');
      big.textContent = scanning ? '—' : t('disk.notScanned');
      big.classList.toggle('muted', !scanning);
      $('#cacheApps').textContent = '—';
      $('#cacheFiles').textContent = '—';
      $('#cacheMeta').textContent = scanning ? t('disk.cache.scanning') : '';
      head.innerHTML = '';
      list.innerHTML = scanning
        ? emptyState('archive', t('disk.cache.scanning'))
        : emptyBlock('archive', t('disk.cache.emptyTitle'), t('disk.cache.emptyDesc'),
          [t('disk.cache.tag1'), t('disk.cache.tag2')]);
      $('#cacheSummary').textContent = '';
      $('#cacheClean').disabled = true;
      $('#cacheStats').classList.add('hidden');
      $('#cacheTools').classList.add('hidden');
      $('#cacheHead').classList.add('hidden');
      $('#cacheFoot').classList.add('hidden');
      list.closest('.table').classList.add('empty-only');
      big.closest('.hero').classList.toggle('compact', !scanning);
      setTabBadge('tabCacheBadge', '');
      return;
    }
    var cats = report.categories || [];
    var total = cacheTotals(cats);
    $('#cacheTotal').textContent = fmtSize(total.bytes);
    $('#cacheTotal').classList.remove('muted');
    $('#cacheApps').textContent = fmtNum(total.apps);
    $('#cacheFiles').textContent = fmtNum(total.files);
    $('#cacheStats').classList.remove('hidden');
    $('#cacheTotal').closest('.hero').classList.remove('compact');
    setTabBadge('tabCacheBadge', total.bytes ? fmtSize(total.bytes) : '');

    if (!cats.length) {
      head.innerHTML = '';
      list.innerHTML = emptyState('archive', t('disk.cache.none'));
      $('#cacheMeta').textContent = t('disk.cache.meta', { apps: 0, size: fmtSize(0), files: fmtNum(0) });
      $('#cacheTools').classList.add('hidden');
      $('#cacheHead').classList.add('hidden');
      $('#cacheFoot').classList.add('hidden');
      list.closest('.table').classList.add('empty-only');
      syncCacheSummary();
      return;
    }

    var groups = [];
    var groupMap = {};
    cats.forEach(function (c) {
      if (!groupMap[c.app]) {
        groupMap[c.app] = { app: c.app, cats: [] };
        groups.push(groupMap[c.app]);
      }
      groupMap[c.app].cats.push(c);
    });

    head.innerHTML = '<span class="ch">' + esc(t('disk.cache.item')) + '</span>' +
      CACHE_BUCKET_IDS.map(function (id) {
        return '<span class="ch" title="' + esc(cacheBucketTip(id)) + '">' + esc(cacheBucketText(id)) + '</span>';
      }).join('');

    var body = groups.map(function (g) {
      var bytes = g.cats.reduce(function (a, c) { return a + (c.bytes || 0); }, 0);
      var files = g.cats.reduce(function (a, c) { return a + (c.files || 0); }, 0);
      var appHead = '<div class="cache-app"><span class="cache-app-name">' +
        esc(cacheAppText(g.app)) + '</span><span class="cache-app-meta">' +
        esc(t('disk.cache.appMeta', { n: g.cats.length, size: fmtSize(bytes), files: fmtNum(files) })) +
        '</span><button class="cache-app-sel" data-app="' + esc(g.app) + '">' +
        esc(t('disk.cache.selectApp')) + '</button></div>';
      var rows = g.cats.map(function (c) {
        var name = cacheItemText(c);
        var desc = cacheText(c.id, '.desc');
        var sel = S.cacheSel[c.id] || {};
        var cleaned = (c.buckets || []).some(function (b) { return b && b.cleaned; });
        var cells = CACHE_BUCKET_IDS.map(function (id) {
          var b = cacheBucketOf(c, id);
          var bytes = b ? (b.bytes || 0) : 0;
          var checked = !!(sel[id] && bytes > 0);
          var empty = !bytes;
          return '<label class="cache-cell' + (empty ? ' zero' : '') + (checked ? ' on' : '') + '" title="' +
            esc(cacheBucketTip(id)) + '">' +
            '<input type="checkbox" data-cat="' + esc(c.id) + '" data-bucket="' + esc(id) + '"' +
            (checked ? ' checked' : '') + (empty ? ' disabled' : '') + '>' +
            '<span>' + esc(bytes ? fmtSize(bytes) : '—') + '</span></label>';
        }).join('');
        var rowTotal = c.files
          ? t('disk.cache.rowTotal', { size: fmtSize(c.bytes || 0), files: fmtNum(c.files || 0) })
          : (cleaned ? t('disk.cache.cleaned') : t('disk.cache.rowEmpty'));
        var tip = [desc].concat((c.entries || []).map(function (e) { return e.path; })).filter(Boolean).join('\n');
        return '<div class="cache-row cache-grid' + (c.risky ? ' risky' : '') + (c.files ? '' : ' zero') +
          '" title="' + esc(tip) + '">' +
          '<div class="cache-main"><div class="cache-name-line"><span class="cache-name">' +
          esc(name) + '</span>' + (c.risky ? '<span class="badge small danger">' +
          esc(t('disk.cache.risky')) + '</span>' : '') +
          (cleaned ? '<span class="badge small">' + esc(t('disk.cache.cleaned')) + '</span>' : '') +
          '</div>' +
          '<div class="cache-total">' + esc(rowTotal) + '</div></div>' +
          cells + '</div>';
      }).join('');
      return appHead + rows;
    }).join('');

    list.innerHTML = body;
    $('#cacheMeta').textContent = t('disk.cache.meta', {
      apps: total.apps, size: fmtSize(total.bytes), files: fmtNum(total.files),
    }) + (report.canceled ? ' · ' + t('disk.canceled') : '');
    $('#cacheTools').classList.remove('hidden');
    $('#cacheHead').classList.remove('hidden');
    $('#cacheFoot').classList.remove('hidden');
    list.closest('.table').classList.remove('empty-only');
    syncCacheSummary();
  }

  function syncCacheSummary() {
    var cats = S.cache ? (S.cache.categories || []) : [];
    var n = 0;
    var bytes = 0;
    var files = 0;
    cats.forEach(function (c) {
      var sel = S.cacheSel[c.id] || {};
      CACHE_BUCKET_IDS.forEach(function (id) {
        var b = cacheBucketOf(c, id);
        if (sel[id] && b && b.bytes > 0) {
          n += 1;
          bytes += b.bytes || 0;
          files += b.files || 0;
        }
      });
    });
    $('#cacheSummary').textContent = n
      ? t('disk.cache.selected', { n: n, size: fmtSize(bytes), files: fmtNum(files) })
      : t('disk.cache.noneSelected');
    $('#cacheClean').disabled = !n || !!S.busy.cache;
  }

  function pickCache(mode) {
    if (!S.cache) { toast(t('disk.toast.noSelection')); return; }
    S.cacheSel = {};
    if (mode !== 'none') {
      (S.cache.categories || []).forEach(function (c) {
        if (mode === 'safe' && c.risky) return;
        var sel = {};
        (c.buckets || []).forEach(function (b) {
          if (!b.bytes) return;
          if (mode === 'old' && (b.id === 'd7' || b.id === 'd30')) return;
          sel[b.id] = true;
        });
        if (Object.keys(sel).length) S.cacheSel[c.id] = sel;
      });
    }
    renderCache();
  }

  async function scanCache() {
    if (S.busy.cache) return;
    S.busy.cache = true;
    S.cache = null;
    S.cacheSel = {};
    $('#cacheClean').disabled = true;
    $('#cacheScan').disabled = true;
    $('#cacheCancel').classList.remove('hidden');
    setIndet('#cacheBar', true);
    renderCache();
    try {
      var report = await invoke('cache_scan');
      S.cache = report;
      (report.categories || []).forEach(function (c) {
        if (!c.defaultOn || c.risky) return;
        var sel = {};
        (c.buckets || []).forEach(function (b) {
          if (b.bytes > 0) sel[b.id] = true;
        });
        if (Object.keys(sel).length) S.cacheSel[c.id] = sel;
      });
      renderCache();
    } catch (e) {
      S.cache = null;
      renderCache();
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.busy.cache = false;
      $('#cacheScan').disabled = false;
      $('#cacheCancel').classList.add('hidden');
      finishBar('#cacheBar');
      renderCache();
      syncCacheSummary();
    }
  }

  // 清理成功后把「真正清干净」的桶归零并打标记：列表、行内数字与
  // 「共 N 个应用 · X · Y 个文件」保持自洽，同时保留整份扫描结果。
  // failedItems 里出现的路径所属的桶保留原数据（文件被占用没删掉），
  // 免得把没释放的体积也报成已清理。
  function markCacheCleaned(picked, failedItems, failedCount) {
    if (!S.cache) return;
    var failed = (failedItems || []).map(function (f) {
      return String(f || '').toLowerCase();
    }).filter(Boolean);
    picked.forEach(function (p) {
      var c = (S.cache.categories || []).filter(function (x) {
        return x.id === p.cat.id;
      })[0];
      if (!c) return;
      p.ids.forEach(function (id) {
        var b = cacheBucketOf(c, id);
        if (!b) return;
        if (failed.length) {
          var hit = (b.entries || []).some(function (e) {
            var pre = String(e.path || '').toLowerCase();
            if (!pre) return false;
            return failed.some(function (f) {
              return f === pre || f.indexOf(pre + '\\') === 0 || f.indexOf(pre + '/') === 0;
            });
          });
          if (hit) return;
        } else if (failedCount) {
          return; // 只知道有失败、不知道落哪个桶：保守起来，整批都不动
        }
        b.bytes = 0;
        b.files = 0;
        b.cleaned = true;
      });
      c.bytes = (c.buckets || []).reduce(function (a, b) { return a + (b.bytes || 0); }, 0);
      c.files = (c.buckets || []).reduce(function (a, b) { return a + (b.files || 0); }, 0);
    });
  }

  async function cleanCache() {
    if (S.busy.cache || !S.cache) return;
    var selections = [];
    var picked = [];
    var bytes = 0;
    var files = 0;
    (S.cache.categories || []).forEach(function (c) {
      var sel = S.cacheSel[c.id] || {};
      var ids = CACHE_BUCKET_IDS.filter(function (id) {
        var b = cacheBucketOf(c, id);
        return !!sel[id] && !!b && b.bytes > 0;
      });
      if (!ids.length) return;
      selections.push({ id: c.id, buckets: ids });
      picked.push({ cat: c, ids: ids });
      ids.forEach(function (id) {
        var b = cacheBucketOf(c, id);
        bytes += b.bytes || 0;
        files += b.files || 0;
      });
    });
    if (!selections.length) { toast(t('disk.toast.noSelection')); return; }

    var lines = picked.slice(0, 10).map(function (p) {
      var parts = p.ids.map(function (id) {
        var b = cacheBucketOf(p.cat, id);
        return cacheBucketText(id) + ' ' + fmtSize(b ? b.bytes : 0);
      }).join('、');
      return '· ' + cacheAppText(p.cat.app) + ' · ' + cacheItemText(p.cat) + '：' + parts;
    }).join('\n');
    if (picked.length > 10) lines += '\n· …';
    var body = t('disk.cache.confirmBody', {
      n: selections.length, size: fmtSize(bytes), files: fmtNum(files),
    }) + '\n' + lines;
    if (picked.some(function (p) { return p.cat.risky; })) {
      body += '\n\n' + t('disk.cache.riskyConfirm');
    }
    if (!(await askConfirm(t('disk.cache.confirmTitle'), body))) return;

    S.busy.cache = true;
    $('#cacheClean').disabled = true;
    $('#cacheScan').disabled = true;
    $('#cacheCancel').classList.remove('hidden');
    $('#cacheMeta').textContent = t('disk.cache.cleaning');
    try {
      var res = await invoke('cache_clean', { selections: selections, confirm: true });
      // 清理后不要清空扫描结果（S.cache = null 会把整块回到初始态，像功能重置了）。
      // 列表继续展示，只有用户点「扫描软件缓存」才重新取数；这里把清干净的桶归零，
      // 让勾选状态、模块总量和行内数字都跟着变。
      markCacheCleaned(picked, res.failedItems || [], res.failed || 0);
      S.cacheSel = {};
      var msg = t('disk.cache.cleanDone', { size: fmtSize(res.freed), n: fmtNum(res.deleted) });
      if ((res.note || '').indexOf('cancelled') >= 0) msg += ' · ' + t('disk.canceled');
      if (res.failed) msg += ' · ' + t('disk.toast.failedCount', { n: fmtNum(res.failed) });
      toast(msg, res.failed ? 5600 : 3600);
      if (res.failedItems && res.failedItems.length) {
        console.warn('cache clean failed:', res.failedItems);
      }
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5600);
    } finally {
      S.busy.cache = false;
      $('#cacheScan').disabled = false;
      $('#cacheCancel').classList.add('hidden');
      renderCache();
      syncCacheSummary();
    }
  }

  // ---------- 启动项 ----------
  var STARTUP_LEVELS = {
    keep: 'disk.startup.level.keep',
    optional: 'disk.startup.level.optional',
    off: 'disk.startup.level.off',
  };

  function startupSourceText(item) {
    var key = 'disk.startup.source.' + item.source;
    var val = t(key);
    return val === key ? item.source : val;
  }

  function startupReasonText(item) {
    if (item.missing) return t('disk.startup.reason.broken');
    var key = 'disk.startup.reason.' + item.reason;
    var val = t(key);
    return val === key ? '' : val;
  }

  function startupMatch(it, filter) {
    if (filter === 'on') return !!it.enabled;
    if (filter === 'off') return !it.enabled;
    if (filter === 'rec') return it.level === 'off' || !!it.missing;
    return true;
  }

  function renderStartup() {
    var list = $('#startupList');
    if (!list) return;
    var items = S.startup ? (S.startup.items || []) : [];
    var sys = items.filter(function (i) { return i.system; }).length;
    var keep = items.filter(function (i) { return i.level === 'keep'; }).length;
    var on = items.filter(function (i) { return i.enabled; }).length;
    var off = items.length - on;
    var rec = items.filter(function (i) { return i.level === 'off' || i.missing; }).length;

    $('#sfAll').textContent = S.startup ? fmtNum(items.length) : '0';
    $('#sfOn').textContent = S.startup ? fmtNum(on) : '0';
    $('#sfOff').textContent = S.startup ? fmtNum(off) : '0';
    $('#sfRec').textContent = S.startup ? fmtNum(rec) : '0';
    $$('#startupFilter .seg-btn').forEach(function (el) {
      el.classList.toggle('active', el.getAttribute('data-filter') === S.startupFilter);
    });

    if (!S.startup) {
      $('#startupMeta').textContent = S.startupBusy ? t('disk.startup.scanning') : '';
      $('#startupFilter').classList.add('hidden');
      $('#startupHead').classList.add('hidden');
      list.innerHTML = emptyState('power', t('disk.startup.emptyHint'));
      return;
    }
    $('#startupFilter').classList.remove('hidden');
    $('#startupMeta').textContent = '';
    $('#startupHead').classList.toggle('hidden', !items.length);
    if (!items.length) {
      list.innerHTML = emptyState('power', t('disk.startup.none'));
      return;
    }
    var shown = items.filter(function (it) { return startupMatch(it, S.startupFilter); });
    if (!shown.length) {
      list.innerHTML = emptyState('search', t('disk.startup.filterEmpty'));
      return;
    }
    var canToggleAll = !S.startupBusy;
    list.innerHTML = shown.map(function (it) {
      var levelKey = STARTUP_LEVELS[it.level] || STARTUP_LEVELS.optional;
      var levelCls = it.level === 'keep' ? ' good' : (it.level === 'off' ? ' danger' : ' neutral');
      var badges = '';
      if (it.system) badges += '<span class="badge small sys">' + esc(t('disk.startup.badge.system')) + '</span>';
      badges += '<span class="badge small' + levelCls + '" title="' + esc(startupReasonText(it)) + '">' +
        esc(t(levelKey)) + '</span>';
      if (it.missing) badges += '<span class="badge small danger">' + esc(t('disk.startup.badge.missing')) + '</span>';
      if (it.needsAdmin && !S.admin) badges += '<span class="badge small warn">' + esc(t('disk.badge.admin')) + '</span>';
      var meta = [it.publisher, it.desc].filter(Boolean).join(' · ');
      var path = it.exe || it.command || '';
      var locked = (it.needsAdmin && !S.admin) || !canToggleAll;
      var actionText = t(it.enabled ? 'disk.startup.disable' : 'disk.startup.enable');
      return '<div class="startup-row' + (it.enabled ? '' : ' disabled') + '">' +
        '<div class="startup-main">' +
        '<span class="startup-ico">' + esc(initial(it.name)) + '</span>' +
        '<div class="startup-body" title="' + esc([it.name, meta, path].filter(Boolean).join('\n')) + '">' +
        '<div class="startup-name"><span class="startup-title">' +
        esc(it.name) + '</span>' + badges + '</div>' +
        '<div class="startup-path">' + esc(path) + '</div>' +
        '</div></div>' +
        '<div class="startup-source" title="' + esc(startupSourceText(it)) + '">' +
        esc(startupSourceText(it)) + '</div>' +
        '<div class="startup-actions">' +
        (it.exe ? '<button class="icon-btn startup-reveal" data-path="' + esc(it.exe) + '" title="' +
          esc(t('disk.reveal')) + '">' + icon('folder') + '</button>' : '') +
        '<button class="switch startup-toggle' + (it.enabled ? ' on' : '') + '" data-id="' + esc(it.id) +
        '" data-enable="' + (it.enabled ? '0' : '1') + '"' + (locked ? ' disabled' : '') +
        ' title="' + esc(actionText) + '" aria-label="' + esc(actionText) + '"></button>' +
        '</div></div>';
    }).join('');
  }

  async function scanStartup() {
    if (S.startupBusy) return;
    S.startupBusy = true;
    $('#startupScan').disabled = true;
    $('#startupMeta').textContent = t('disk.startup.scanning');
    renderStartup();
    try {
      S.startup = await invoke('startup_scan');
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.startupBusy = false;
      $('#startupScan').disabled = false;
      renderStartup();
    }
  }

  async function toggleStartup(id, enable) {
    if (S.startupBusy) return;
    var item = ((S.startup && S.startup.items) || []).filter(function (i) {
      return i.id === id;
    })[0];
    if (!item) return;
    if (item.needsAdmin && !S.admin) {
      toast(t('disk.toast.needAdmin'), 4200);
      return;
    }
    var body = t(enable ? 'disk.startup.confirmEnable' : 'disk.startup.confirmDisable', { name: item.name });
    if (!(await askConfirm(t('disk.startup.confirmTitle'), body))) return;

    S.startupBusy = true;
    renderStartup();
    try {
      S.startup = await invoke('startup_set', { id: id, enable: enable });
      toast(t(enable ? 'disk.startup.enabledToast' : 'disk.startup.disabledToast', {
        name: item.name,
      }), 3200);
    } catch (e) {
      toast(t('disk.toast.failed', { err: String(e) }), 5200);
    } finally {
      S.startupBusy = false;
      renderStartup();
    }
  }

  // ---------- 进度事件 ----------
  function listenProgress() {
    window.__TAURI__.event.listen('cleanup-progress', function (ev) {
      var p = ev.payload || {};
      var files = p.files || 0;
      var bytes = p.bytes || 0;
      if (p.task === 'junk') {
        if (p.stage) return;
        $('#junkMeta').textContent = t('disk.junk.scanning', { n: fmtNum(files) });
      } else if (p.task === 'large') {
        if (p.stage) return;
        $('#largeMeta').textContent = t('disk.progress.files', { n: fmtNum(files), size: fmtSize(bytes) });
      } else if (p.task === 'cdrive') {
        if (p.stage) {
          $('#cMeta').textContent = t('disk.c.analyzing', { path: S.cPath || 'C:\\' });
          return;
        }
        $('#cMeta').textContent = t('disk.progress.files', { n: fmtNum(files), size: fmtSize(bytes) });
      } else if (p.task === 'system') {
        if (p.stage) $('#cReclaim').textContent = t('disk.working');
      } else if (p.task === 'system-action') {
        if (!p.id) return;
        S.sysProgress[p.id] = { stage: p.stage || '', bytes: bytes, total: p.total || 0 };
        renderSystem();
      } else if (p.task === 'migrate') {
        var mi = S.appBusy[p.path];
        if (mi) {
          mi.stage = p.stage || '';
          mi.bytes = bytes;
          mi.total = p.total || mi.total || 0;
          renderApps();
        }
      } else if (p.task === 'uninstall') {
        var ui = S.appBusy[p.path];
        if (ui) {
          ui.stage = p.stage || '';
          ui.bytes = bytes;
          ui.total = p.total || ui.total || 0;
          renderApps();
        }
      } else if (p.task === 'apps') {
        if (p.stage) {
          $('#cAppsMeta').textContent = t('disk.c.sizing', { n: '0', total: fmtNum(S.appTotal || 0) });
          return;
        }
        $('#cAppsMeta').textContent = t('disk.c.sizing', { n: fmtNum(files), total: fmtNum(S.appTotal || 0) });
      } else if (p.task === 'cache') {
        if (p.stage) return;
        $('#cacheMeta').textContent = t('disk.cache.progress', { n: fmtNum(files), size: fmtSize(bytes) });
      }
    });
    window.__TAURI__.event.listen('cleanup-tab', function (ev) {
      activateTab(typeof ev.payload === 'string' ? ev.payload : 'junk', true);
    });
  }

  // ---------- 绑定 ----------
  function bindUI() {
    $$('.tab').forEach(function (el) {
      el.addEventListener('click', function () { activateTab(el.getAttribute('data-tab'), true); });
    });

    $('#junkScan').addEventListener('click', scanJunk);
    $('#junkCancel').addEventListener('click', function () { invoke('cleanup_cancel').catch(function () {}); });
    $('#junkClean').addEventListener('click', cleanJunk);
    $('#junkAll').addEventListener('change', function () {
      var on = $('#junkAll').checked;
      var cats = S.junk ? S.junk.categories : [];
      S.selected = {};
      if (on) {
        cats.forEach(function (c) {
          if (!(c.needsAdmin && !S.admin)) S.selected[c.id] = true;
        });
      }
      renderJunk();
    });

    // 分类行：勾选、展开明细（事件委托，重绘后依然有效）
    $('#junkList').addEventListener('change', function (e) {
      var el = e.target;
      if (!el.classList || !el.classList.contains('cat-check')) return;
      var id = el.getAttribute('data-id');
      if (!S.selected) S.selected = {};
      if (el.checked) S.selected[id] = true;
      else delete S.selected[id];
      var cat = el.closest('.cat');
      if (cat) cat.classList.toggle('checked', el.checked);
      syncJunkSummary();
    });
    $('#junkList').addEventListener('click', function (e) {
      var more = e.target.closest && e.target.closest('.cat-more');
      if (more) {
        var id = more.getAttribute('data-id');
        if (S.expanded[id]) delete S.expanded[id];
        else S.expanded[id] = true;
        renderJunk();
        return;
      }
      if (!e.target.closest || e.target.closest('.cat-entries')) return;
      if (e.target.matches && e.target.matches('input[type="checkbox"]')) return;
      var row = e.target.closest('.cat-row');
      if (!row) return;
      var cb = row.querySelector('.cat-check');
      if (!cb || cb.disabled) return;
      cb.checked = !cb.checked;
      cb.dispatchEvent(new Event('change', { bubbles: true }));
    });

    $('#largeScan').addEventListener('click', scanLarge);
    $('#largeCancel').addEventListener('click', function () { invoke('cleanup_cancel').catch(function () {}); });
    $('#largeDelete').addEventListener('click', deleteLarge);
    $('#largeAll').addEventListener('change', function () {
      var on = $('#largeAll').checked;
      S.large.slice(0, LARGE_LIMIT).forEach(function (f) {
        if (on) S.largeSel[f.path] = true;
        else if (S.largeSel[f.path]) delete S.largeSel[f.path];
      });
      renderLarge();
    });
    $('#largeMinSeg').addEventListener('click', function (e) {
      var btn = e.target.closest('.seg-btn');
      if (!btn) return;
      var value = Number(btn.getAttribute('data-min'));
      if (!value || value === S.largeMin) return;
      S.largeMin = value;
      $$('#largeMinSeg .seg-btn').forEach(function (el) {
        el.classList.toggle('active', Number(el.getAttribute('data-min')) === value);
      });
      if (S.large.length) scanLarge();
    });
    $('#largeList').addEventListener('change', function (e) {
      var el = e.target;
      if (!el.classList || !el.classList.contains('file-check')) return;
      var path = el.getAttribute('data-path');
      if (el.checked) S.largeSel[path] = true;
      else delete S.largeSel[path];
      var row = el.closest('.row-file');
      if (row) row.classList.toggle('checked', el.checked);
      syncLargeSummary();
    });
    $('#largeList').addEventListener('click', function (e) {
      var reveal = e.target.closest && e.target.closest('.reveal');
      if (reveal) {
        invoke('cleanup_reveal', { path: reveal.getAttribute('data-path') }).catch(function (err) {
          toast(t('disk.toast.failed', { err: String(err) }));
        });
        return;
      }
      var del = e.target.closest && e.target.closest('.row-del');
      if (del) deleteLargeOne(del.getAttribute('data-path'));
    });

    $('#cAnalyze').addEventListener('click', function () { analyzeC(S.cPath || 'C:\\'); });
    $('#cCancel').addEventListener('click', function () { invoke('cleanup_cancel').catch(function () {}); });
    $('#cUp').addEventListener('click', function () { if (S.cParent) analyzeC(S.cParent); });
    $('#cPathCrumbs').addEventListener('click', function (e) {
      var crumb = e.target.closest('.crumb');
      if (!crumb || crumb.classList.contains('last')) return;
      analyzeC(crumb.getAttribute('data-path'));
    });
    $('#cGroups').addEventListener('click', function (e) {
      var row = e.target.closest('.group-row');
      if (!row || row.classList.contains('static')) return;
      analyzeC(row.getAttribute('data-path'));
    });
    $('#cSystem').addEventListener('click', function (e) {
      var btn = e.target.closest('.sys-run');
      if (btn) runSystemAction(btn.getAttribute('data-id'));
    });
    $('#cSystemScan').addEventListener('click', function () {
      S.componentBytes = null;
      loadSystem();
    });
    $('#cAppsScan').addEventListener('click', loadApps);
    $('#cTargetDrive').addEventListener('change', renderApps);
    $('#cAppSearch').addEventListener('input', function () {
      S.appFilter = this.value;
      renderApps();
    });
    $('#cApps').addEventListener('click', function (e) {
      var migrate = e.target.closest('.app-migrate');
      if (migrate) { migrateApp(migrate.getAttribute('data-path')); return; }
      var uninstall = e.target.closest('.app-uninstall');
      if (uninstall) uninstallApp(uninstall.getAttribute('data-path'));
    });

    $('#cacheScan').addEventListener('click', scanCache);
    $('#cacheCancel').addEventListener('click', function () { invoke('cleanup_cancel').catch(function () {}); });
    $('#cacheClean').addEventListener('click', cleanCache);
    $('#cachePickSafe').addEventListener('click', function () { pickCache('safe'); });
    $('#cachePickOld').addEventListener('click', function () { pickCache('old'); });
    $('#cacheClear').addEventListener('click', function () { pickCache('none'); });
    $('#cacheList').addEventListener('change', function (e) {
      var el = e.target;
      if (!el.getAttribute || !el.getAttribute('data-cat')) return;
      var catId = el.getAttribute('data-cat');
      var bucketId = el.getAttribute('data-bucket');
      if (!S.cacheSel[catId]) S.cacheSel[catId] = {};
      if (el.checked) S.cacheSel[catId][bucketId] = true;
      else delete S.cacheSel[catId][bucketId];
      if (!Object.keys(S.cacheSel[catId]).length) delete S.cacheSel[catId];
      var cell = el.closest('.cache-cell');
      if (cell) cell.classList.toggle('on', el.checked);
      syncCacheSummary();
    });
    $('#cacheList').addEventListener('click', function (e) {
      var btn = e.target.closest('.cache-app-sel');
      if (!btn) return;
      var app = btn.getAttribute('data-app');
      var cats = (S.cache.categories || []).filter(function (c) { return c.app === app; });
      var selectable = cats.filter(function (c) { return !c.risky; });
      var allOn = selectable.length > 0 && selectable.every(function (c) {
        var sel = S.cacheSel[c.id] || {};
        return (c.buckets || []).every(function (b) { return !b.bytes || sel[b.id]; });
      });
      cats.forEach(function (c) {
        if (c.risky) return;
        if (allOn) {
          delete S.cacheSel[c.id];
          return;
        }
        var sel = {};
        (c.buckets || []).forEach(function (b) { if (b.bytes) sel[b.id] = true; });
        if (Object.keys(sel).length) S.cacheSel[c.id] = sel;
      });
      renderCache();
    });

    $('#startupScan').addEventListener('click', scanStartup);
    $('#startupFilter').addEventListener('click', function (e) {
      var btn = e.target.closest('.seg-btn');
      if (!btn) return;
      S.startupFilter = btn.getAttribute('data-filter') || 'all';
      renderStartup();
    });
    $('#startupList').addEventListener('click', function (e) {
      var toggle = e.target.closest('.startup-toggle');
      if (toggle && !toggle.disabled) {
        toggleStartup(toggle.getAttribute('data-id'), toggle.getAttribute('data-enable') === '1');
        return;
      }
      var reveal = e.target.closest('.startup-reveal');
      if (reveal) {
        invoke('cleanup_reveal', { path: reveal.getAttribute('data-path') }).catch(function (err) {
          toast(t('disk.toast.failed', { err: String(err) }));
        });
      }
    });

    $('#elevateBtn').addEventListener('click', async function () {
      toast(t('disk.toast.elevating'), 4000);
      try { await invoke('cleanup_elevate'); } catch (e) {
        toast(t('disk.toast.failed', { err: String(e) }), 5200);
      }
    });
    $('#modalCancel').addEventListener('click', function () { closeModal(false); });
    $('#modalOk').addEventListener('click', function () { closeModal(true); });
    $('#modal').addEventListener('click', function (e) {
      if (e.target === $('#modal')) closeModal(false);
    });
    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape' && !$('#modal').classList.contains('hidden')) {
        closeModal(false);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && /^[1-5]$/.test(e.key)) {
        e.preventDefault();
        activateTab(TABS[Number(e.key) - 1], true);
      }
    });
    window.addEventListener('resize', moveIndicator);
  }

  async function boot() {
    var cfg = { lang: 'zh' };
    try { cfg = await invoke('config_get'); } catch (e) { /* keep zh */ }
    window.I18N.setLang((cfg && cfg.lang) || 'zh');
    window.I18N.applyStatic();

    try { S.admin = await invoke('cleanup_admin'); } catch (e) { S.admin = false; }
    $('#adminBadge').textContent = S.admin ? t('disk.admin.admin') : t('disk.admin.user');
    $('#adminBadge').classList.toggle('admin', S.admin);
    $('#elevateBtn').classList.toggle('hidden', S.admin);

    try { S.disks = await invoke('cleanup_disks'); } catch (e) { S.disks = []; }
    S.disks.forEach(function (d) {
      if (d.letter.toUpperCase() !== 'C:') S.largeDrives[d.letter] = true;
    });
    if (!Object.keys(S.largeDrives).length && S.disks.length) {
      S.largeDrives[S.disks[0].letter] = true;
    }

    bindUI();
    renderDisks();
    fillTargetDrives();
    renderC();
    renderJunkHero();
    renderLarge();
    renderCache();
    renderStartup();
    $('#junkList').innerHTML = junkEmptyBlock();
    $('#junkList').classList.add('empty-only');

    var tab = 'junk';
    try { tab = await invoke('cleanup_tab_get'); } catch (e) { /* junk */ }
    activateTab(tab, true);
    requestAnimationFrame(moveIndicator);
    listenProgress();
  }

  window.addEventListener('DOMContentLoaded', boot);
})();

