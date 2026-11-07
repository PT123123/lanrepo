'use strict';

const $ = (sel) => document.querySelector(sel);

let statusCache = null;
let refreshTimer = null;
let pkgFilter = '';

/* ---------- 小工具 ---------- */

function esc(text) {
  return String(text ?? '').replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  }[c]));
}

function fmtBytes(n) {
  if (!n && n !== 0) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = Number(n) || 0;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i += 1; }
  const text = i === 0 ? value.toFixed(0) : (value < 10 ? value.toFixed(1) : Math.round(value));
  return `${text} ${units[i]}`;
}

function fmtTime(iso) {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function toast(message, ms = 2600) {
  const el = $('#toast');
  el.textContent = message;
  el.hidden = false;
  clearTimeout(el._timer);
  el._timer = setTimeout(() => { el.hidden = true; }, ms);
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_) {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch (_) { ok = false; }
    document.body.removeChild(ta);
    return ok;
  }
}

/* ---------- 渲染 ---------- */

function renderStatus(data) {
  statusCache = data;

  const badge = $('#service-badge');
  if (data.service.running) {
    badge.dataset.state = 'running';
    badge.textContent = '服务运行中';
  } else {
    badge.dataset.state = 'stopped';
    badge.textContent = '服务已停止';
  }

  $('#repo-path').textContent = data.repo.repoDir || data.repo.root || '';
  $('#foot-version').textContent = `lanrepo-ui ${data.version}`;

  const lan = data.network.lan || [];
  $('#lan-url').textContent = lan[0] || '没有检测到局域网地址';
  $('#lan-hint').textContent = lan.length > 1
    ? `本机还有 ${lan.length - 1} 个可用地址，切网卡后自动更新`
    : (lan.length
      ? '切网卡或重连 Wi-Fi 后会自动更新'
      : '连的是 192.168 / 10 / 172 网段才会显示；检查一下网络连接');
  $('#local-url').textContent = data.network.local + '/';
  $('#mdns-hint').textContent = data.network.mdnsRunning
    ? `手机端自动发现用 ${data.network.mdns}（已广播）`
    : `手机端自动发现用 ${data.network.mdns}（未广播，手机需手动填地址）`;

  $('#stat-packages').textContent = data.repo.packageCount;
  $('#stat-builds').textContent = data.repo.buildCount;
  $('#stat-size').textContent = fmtBytes(data.repo.totalBytes);
  $('#stat-updated').textContent = fmtTime(data.repo.indexUpdated);

  renderSettings(data.settings || {});

  renderPackages(data.packages || []);
}

/* ---------- 设置 ---------- */

function renderSettings(settings) {
  const toggle = $('#autostart-toggle');
  const hint = $('#autostart-hint');
  const cmd = $('#autostart-command');

  // 拖动过程中别覆盖用户的操作
  if (!toggle.dataset.dirty) {
    // 以注册表的实际状态为准（autostartActive），配置里的只是意图
    toggle.checked = settings.autostartActive !== undefined
      ? !!settings.autostartActive
      : !!settings.autostart;
  }
  const active = !!settings.autostartActive;
  hint.textContent = active
    ? '已开启：登录 Windows 后自动拉起托盘图标和仓库服务，手机随时能刷（由系统计划任务托管，意外退出也会被拉回来）。'
    : '已关闭：现在关掉托盘，下次登录不会自动启动。';
  cmd.textContent = settings.autostartCommand
    ? `计划任务 ObtainAPK-LanRepo · ${settings.autostartCommand}`
    : '—';
}

// 仓库里大部分包没图标（Flutter 包的资源名被 R8 混淆过，图标提不出来），
// 所以没有图标时用「首字母 + 按包名定色」的徽章，比一个灰方块好看得多。
function monogram(pkg) {
  const label = (pkg.name || pkg.id || '?').trim();
  const ch = label.slice(0, 1).toUpperCase();
  let hash = 0;
  for (let i = 0; i < pkg.id.length; i += 1) {
    hash = (hash * 31 + pkg.id.charCodeAt(i)) % 360;
  }
  return `<div class="mono" style="--h1:${hash};--h2:${(hash + 38) % 360}">${esc(ch)}</div>`;
}

function pkgCard(pkg) {
  const latest = pkg.latest;
  // 图标三级回退：fdroid 提的 → /icon/ 懒提取（R8 混淆包）→ 首字母徽章
  const src = pkg.icon || `/icon/${encodeURIComponent(pkg.id)}`;
  const icon = `<img src="${src}" alt="" loading="lazy" onerror="this.replaceWith(Object.assign(document.createElement('div'),{className:'mono',textContent:'${esc((pkg.name || pkg.id || '?').trim().slice(0, 1).toUpperCase())}',style:'--h1:250;--h2:288'}))">`;

  const tags = [];
  if (latest) {
    tags.push(`<span class="tag accent">${esc(latest.versionName || '—')}</span>`);
    tags.push(`<span class="tag">${fmtBytes(latest.size)}</span>`);
    if (latest.nativecode && latest.nativecode.length) {
      tags.push(`<span class="tag">${esc(latest.nativecode.join(' · '))}</span>`);
    }
  }

  const history = (pkg.versions || []).slice(1);
  const histHtml = history.length ? `
    <details class="hist">
      <summary>历史版本 ${history.length} 个</summary>
      <div class="hist-list">
        ${history.map((v) => `
          <div class="hist-row">
            <span class="hist-ver">${esc(v.versionName || '—')}</span>
            <span class="hist-size">${fmtBytes(v.size)}</span>
            <a href="${esc(v.file)}" download>下载</a>
          </div>`).join('')}
      </div>
    </details>` : '';

  const url = (statusCache.network.lan || [''])[0] || statusCache.network.local;
  const download = latest
    ? `<a class="btn small primary" href="${esc(latest.file)}" download>下载</a>`
    : '';
  const dup = latest
    ? `<button class="btn small" data-copy="${esc(url)}">复制地址</button>`
    : '';
  const remove = `<button class="btn small danger" data-remove="${esc(pkg.id)}" title="把该包的所有版本从仓库移除">下架</button>`;

  return `
    <div class="pkg">
      <div class="pkg-head">
        <div class="pkg-icon">${icon}</div>
        <div class="pkg-titles">
          <div class="pkg-name" title="${esc(pkg.name || pkg.id)}">${esc(pkg.name || pkg.id)}</div>
          <div class="pkg-id" title="${esc(pkg.id)}">${esc(pkg.id)}</div>
        </div>
      </div>
      <div class="pkg-meta">${tags.join('')}</div>
      <div class="pkg-foot">
        <span class="pkg-vcode">${latest ? `versionCode ${latest.versionCode}` : '—'}</span>
        <div class="pkg-actions">${remove}${dup}${download}</div>
      </div>
      ${histHtml}
    </div>`;
}

function renderPackages(packages) {
  const grid = $('#pkg-grid');
  const total = packages.length;
  const filter = (pkgFilter || '').toLowerCase();
  const shown = filter
    ? packages.filter((p) => (p.name || '').toLowerCase().includes(filter)
      || (p.id || '').toLowerCase().includes(filter))
    : packages;
  $('#pkg-count').textContent = filter
    ? `${shown.length} / ${total} 个`
    : (total ? `${total} 个` : '');
  if (!total) {
    grid.innerHTML = '<div class="empty">索引里还没有应用。先把构建好的 APK 拖到上面。</div>';
    return;
  }
  if (!shown.length) {
    grid.innerHTML = `<div class="empty">没有匹配「${esc(pkgFilter)}」的应用。</div>`;
    return;
  }
  grid.innerHTML = shown.map(pkgCard).join('');
}

/* ---------- 拉状态 ---------- */

async function refresh() {
  try {
    const response = await fetch('/api/status', { cache: 'no-store' });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    renderStatus(await response.json());
  } catch (err) {
    const badge = $('#service-badge');
    badge.dataset.state = 'stopped';
    badge.textContent = '连不上服务';
    $('#pkg-grid').innerHTML = '<div class="empty">连不上后台服务。托盘图标里点「启动服务」，或者跑 lanrepo-ui serve。</div>';
  }
}

/* ---------- 上传 ---------- */

function showJob(name) {
  const panel = $('#job');
  panel.hidden = false;
  $('#job-name').textContent = name;
  $('#job-verdict').textContent = '';
  $('#job-verdict').removeAttribute('data-v');
  $('#job-bar-fill').style.width = '0%';
  $('#job-log').textContent = '';
}

function pollJob(jobId) {
  const timer = setInterval(async () => {
    let job;
    try {
      job = await (await fetch(`/api/job/${jobId}`, { cache: 'no-store' })).json();
    } catch (_) {
      return;
    }
    $('#job-log').textContent = (job.lines || []).join('\n');
    $('#job-log').scrollTop = $('#job-log').scrollHeight;
    if (job.verdict) {
      $('#job-verdict').textContent = job.verdict;
      $('#job-verdict').dataset.v = job.verdict;
    }
    if (job.state === 'done' || job.state === 'error') {
      clearInterval(timer);
      $('#job-bar-fill').style.width = '100%';
      if (job.state === 'error') {
        if (!job.verdict) {
          $('#job-verdict').textContent = '错误';
          $('#job-verdict').dataset.v = '错误';
        }
        toast(`入仓失败：${job.error || '命令返回非零退出码'}`, 5000);
      } else {
        const text = job.verdict === '重复' ? '仓库里已有同样的包，索引没变' : `已入仓（${job.verdict || '完成'}）`;
        toast(text, 3600);
      }
      refresh();
    }
  }, 600);
}

function upload(file) {  showJob(file.name);
  const xhr = new XMLHttpRequest();
  xhr.open('POST', `/api/upload?filename=${encodeURIComponent(file.name)}`);
  xhr.upload.onprogress = (e) => {
    if (e.lengthComputable) {
      // 上传占 60%，剩下的 40% 留给入仓
      $('#job-bar-fill').style.width = `${(e.loaded / e.total) * 60}%`;
    }
  };
  xhr.onload = () => {
    if (xhr.status !== 202) {
      let message = `上传失败（HTTP ${xhr.status}）`;
      try { message = JSON.parse(xhr.responseText).error || message; } catch (_) { /* 保持默认文案 */ }
      $('#job-verdict').textContent = '错误';
      $('#job-verdict').dataset.v = '错误';
      $('#job-log').textContent = message;
      toast(message, 5000);
      return;
    }
    const payload = JSON.parse(xhr.responseText);
    $('#job-bar-fill').style.width = '60%';
    $('#job-log').textContent = '上传完了，正在入仓……';
    pollJob(payload.job);
  };
  xhr.onerror = () => {
    $('#job-verdict').textContent = '错误';
    $('#job-verdict').dataset.v = '错误';
    $('#job-log').textContent = '上传中断了';
  };
  xhr.send(file);
}

/* ---------- 下架 ---------- */

function pollRemoveJob(jobId, pkgId) {
  const timer = setInterval(async () => {
    let job;
    try {
      job = await (await fetch(`/api/job/${jobId}`, { cache: 'no-store' })).json();
    } catch (_) {
      return;
    }
    $('#job-verdict').textContent = job.state === 'running' ? '下架中…' : '';
    $('#job-log').textContent = (job.lines || []).join('\n');
    $('#job-log').scrollTop = $('#job-log').scrollHeight;
    if (job.state === 'done' || job.state === 'error') {
      clearInterval(timer);
      $('#job-bar-fill').style.width = '100%';
      if (job.state === 'error') {
        $('#job-verdict').textContent = '错误';
        $('#job-verdict').dataset.v = '错误';
        toast(`下架失败：${job.error || '命令返回非零退出码'}`, 5000);
      } else {
        $('#job-verdict').textContent = '已下架';
        $('#job-verdict').dataset.v = '已下架';
        toast(`已下架 ${pkgId}，手机下拉刷新后即消失`, 3600);
      }
      refresh();
    }
  }, 600);
}

async function removePackage(pkgId, btn) {
  if (!confirm(`把 ${pkgId} 的所有版本从仓库下架？\n\n下架会删除仓库里的 APK、图标和 metadata 并重建索引，手机刷新后即从列表消失。已装到手机上的应用不受影响。`)) {
    return;
  }
  showJob(`下架 ${pkgId}`);
  btn.disabled = true;
  const restore = () => { btn.disabled = false; };
  try {
    const resp = await fetch(`/api/remove?package=${encodeURIComponent(pkgId)}`, { method: 'POST' });
    if (resp.status !== 202) {
      let message = `HTTP ${resp.status}`;
      try { message = JSON.parse(await resp.text()).error || message; } catch (_) { /* 保持默认文案 */ }
      $('#job-verdict').textContent = '错误';
      $('#job-verdict').dataset.v = '错误';
      $('#job-log').textContent = message;
      toast(`下架失败：${message}`, 5000);
      restore();
      return;
    }
    const payload = await resp.json();
    pollRemoveJob(payload.job, pkgId);
    // 卡片 8 秒后会随 refresh() 重渲染，不用手动恢复按钮
  } catch (err) {
    toast(`下架请求发不出去（${err.message}）`, 5000);
    restore();
  }
}

/* ---------- 事件 ---------- */

function initDrop() {
  const drop = $('#drop');
  const input = $('#file-input');

  $('#pick').addEventListener('click', () => input.click());
  input.addEventListener('change', () => {
    if (input.files && input.files[0]) upload(input.files[0]);
    input.value = '';
  });

  ['dragenter', 'dragover'].forEach((evt) => {
    drop.addEventListener(evt, (e) => {
      e.preventDefault();
      drop.classList.add('over');
    });
  });
  ['dragleave', 'drop'].forEach((evt) => {
    drop.addEventListener(evt, (e) => {
      e.preventDefault();
      if (evt === 'dragleave' && drop.contains(e.relatedTarget)) return;
      drop.classList.remove('over');
    });
  });
  drop.addEventListener('drop', (e) => {
    e.preventDefault();
    const files = e.dataTransfer && e.dataTransfer.files;
    if (files && files.length) upload(files[0]);
  });

  // 页面别被整个拖拽接管
  window.addEventListener('dragover', (e) => e.preventDefault());
  window.addEventListener('drop', (e) => e.preventDefault());
}

function initCopy() {
  document.addEventListener('click', async (e) => {
    const btn = e.target.closest('[data-copy-target]');
    if (btn) {
      const target = $(btn.dataset.copyTarget);
      if (target) {
        const ok = await copyText(target.textContent.trim());
        toast(ok ? `已复制 ${target.textContent.trim()}` : '复制失败', 1800);
      }
      return;
    }
    const dup = e.target.closest('[data-copy]');
    if (dup) {
      const ok = await copyText(dup.dataset.copy);
      toast(ok ? `已复制 ${dup.dataset.copy}` : '复制失败', 1800);
      return;
    }
    const rm = e.target.closest('[data-remove]');
    if (rm) {
      removePackage(rm.dataset.remove, rm);
    }
  });
}

function initSettings() {
  const toggle = $('#autostart-toggle');
  toggle.addEventListener('change', async () => {
    toggle.dataset.dirty = '1';
    const want = toggle.checked;
    try {
      const response = await fetch('/api/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ autostart: want }),
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const settings = await response.json();
      delete toggle.dataset.dirty;
      renderSettings(settings);
      toast(want ? '开机自启已打开' : '开机自启已关闭', 2200);
    } catch (err) {
      delete toggle.dataset.dirty;
      toast(`改不动开机自启设置（${err.message}）`, 4000);
      refresh();
    }
  });
}

function initSearch() {
  const input = $('#pkg-search');
  input.addEventListener('input', () => {
    pkgFilter = input.value.trim();
    renderPackages((statusCache && statusCache.packages) || []);
  });
}

initDrop();
initCopy();
initSettings();
initSearch();
refresh();
refreshTimer = setInterval(refresh, 8000);
