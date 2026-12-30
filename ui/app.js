const { invoke } = window.__TAURI__.core;

const state = {
  schemas: [],
  themes: [],
  profiles: [],
  profileStem: "default",
  profile: { name: "默认方案", brightness: 100, pages: [] },
  settings: {},
  ports: [],
  autostart: {},
  status: {},
  apiPort: null,
  selectedIdx: 0,
  dirty: false,
  catalogSelected: null,
  previewTimer: null,
  statusTimer: null,
  dragIdx: null,
};

const $ = (id) => document.getElementById(id);

function setStatus(msg, isError = false) {
  const el = $("statusMsg");
  el.textContent = msg;
  el.title = msg;
  el.classList.toggle("err", !!isError);
}

function setDirty(flag) {
  state.dirty = flag;
  $("dirtyBadge").classList.toggle("hidden", !flag);
}

async function persistSetting(key, value) {
  const previous = state.settings[key];
  state.settings[key] = value;
  try {
    await saveSettingsSilent();
    return true;
  } catch (err) {
    state.settings[key] = previous;
    setStatus(`设置保存失败：${err?.message || err}`, true);
    return false;
  }
}

function schemaFor(typeId) {
  return state.schemas.find((s) => s.type_id === typeId) || null;
}

function currentPage() {
  return state.profile.pages[state.selectedIdx] || null;
}

function renderTopControls() {
  const sel = $("profileSelect");
  sel.innerHTML = "";
  for (const stem of state.profiles) {
    const opt = document.createElement("option");
    opt.value = stem;
    opt.textContent = stem;
    if (stem === state.profileStem) opt.selected = true;
    sel.appendChild(opt);
  }

  const pSel = $("portSelect");
  pSel.innerHTML = "";
  const autoOpt = document.createElement("option");
  autoOpt.value = "";
  autoOpt.textContent = "自动检测";
  pSel.appendChild(autoOpt);
  for (const p of state.ports) {
    const opt = document.createElement("option");
    opt.value = p.name;
    opt.textContent = p.is_lumasync ? `${p.name} ★` : p.name;
    if (state.settings.port === p.name) opt.selected = true;
    pSel.appendChild(opt);
  }

  renderThemePills();
  renderAutostart();
  renderStatsBar();
}

function renderThemePills() {
  const wrap = $("themePills");
  wrap.innerHTML = "";
  const labels = {
    industrial: "碳黑",
    oled: "OLED",
    cyber: "赛博",
    warm: "纸感",
    wallpaper: "壁纸",
  };
  for (const t of state.themes) {
    const btn = document.createElement("button");
    btn.className = "seg-btn" + (state.settings.theme === t.id ? " active" : "");
    btn.textContent = labels[t.id] || t.label;
    btn.title = t.label;
    btn.onclick = async () => {
      if (t.id === "wallpaper" && !state.settings.wallpaper_path) {
        const picked = await invoke("pick_file", { title: "选择壁纸图片" });
        if (!picked) return;
        if (!(await persistSetting("wallpaper_path", picked))) return;
      }
      if (!(await persistSetting("theme", t.id))) return;
      renderThemePills();
      refreshThumbnails();
      tickPreview();
      setStatus(`主题已切换：${btn.textContent}`);
    };
    wrap.appendChild(btn);
  }

  document.querySelectorAll("#fontPills .seg-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.font === state.settings.clock_font);
  });
}

function renderAutostart() {
  const st = state.autostart || {};
  $("autostartToggle").checked = !!st.enabled;
  const badge = $("autostartBadge");
  badge.className = "pill-state";
  badge.title = "";
  if (st.disabled_by_windows) {
    badge.textContent = "系统已禁用";
    badge.title = "请在任务管理器 → 启动应用中启用 Lumasync Studio";
    badge.classList.add("warn");
  } else if (st.enabled && st.matches_current) {
    badge.textContent = st.method === "startup_folder" ? "已开(目录)" : "已开启";
    badge.classList.add("ok");
  } else if (st.enabled) {
    badge.textContent = "需检查";
    badge.title = "启动路径或参数不匹配，关闭后重新开启可修复";
    badge.classList.add("warn");
  } else if (st.error) {
    badge.textContent = "受限";
    badge.classList.add("warn");
  } else {
    badge.textContent = "关闭";
  }
}

function renderStatsBar() {
  const api = state.apiPort ? `API :${state.apiPort}` : "API 关";
  $("statsText").textContent = `Rust v3.0 · ${api} · ${state.schemas.length} 个程序`;
}

function renderPlaylist() {
  const wrap = $("playlistContainer");
  wrap.innerHTML = "";
  const pages = state.profile.pages || [];
  const enabledCount = pages.filter((p) => p.enabled !== false).length;
  const totalSec = pages
    .filter((p) => p.enabled !== false)
    .reduce((acc, p) => acc + (Number(p.duration) || 8), 0);
  $("playlistSummary").textContent = `${enabledCount}/${pages.length} · ${totalSec}s`;

  pages.forEach((pg, i) => {
    const card = document.createElement("div");
    card.className =
      "page-card" +
      (i === state.selectedIdx ? " selected" : "") +
      (pg.enabled === false ? " disabled" : "");
    card.draggable = true;
    card.dataset.index = String(i);
    card.tabIndex = 0;
    card.setAttribute("role", "button");
    card.setAttribute("aria-pressed", String(i === state.selectedIdx));
    card.setAttribute(
      "aria-label",
      `第 ${i + 1} 页，${pg.name}，${Number(pg.duration).toFixed(0)} 秒。回车选择，Ctrl+Shift+上/下调整顺序`,
    );

    card.innerHTML = `
      <div class="page-thumb"><img id="thumb-${i}" alt="" /></div>
      <div class="page-card-row">
        <span class="page-idx">${String(i + 1).padStart(2, "0")}</span>
        <span class="page-card-title">${pg.enabled === false ? "⏸ " : ""}${escapeHtml(pg.name)}</span>
        <span class="page-dur">${Number(pg.duration).toFixed(0)}s</span>
      </div>
    `;

    card.onclick = () => {
      selectPage(i);
    };

    card.onkeydown = async (e) => {
      if ((e.key === "Enter" || e.key === " ") && !e.ctrlKey && !e.shiftKey) {
        e.preventDefault();
        selectPage(i);
      } else if (e.ctrlKey && e.shiftKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
        e.preventDefault();
        await movePage(i, i + (e.key === "ArrowUp" ? -1 : 1));
      }
    };

    card.ondragstart = (e) => {
      state.dragIdx = i;
      e.dataTransfer.effectAllowed = "move";
    };
    card.ondragover = (e) => {
      e.preventDefault();
      card.classList.add("drag-over");
    };
    card.ondragleave = () => card.classList.remove("drag-over");
    card.ondrop = async (e) => {
      e.preventDefault();
      card.classList.remove("drag-over");
      const from = state.dragIdx;
      state.dragIdx = null;
      if (from !== null) await movePage(from, i);
    };

    wrap.appendChild(card);
  });
}

function selectPage(index) {
  state.selectedIdx = index;
  renderPlaylist();
  $("playlistContainer").querySelector(`[data-index="${index}"]`)?.focus();
  renderInspector();
  refreshThumbnails();
  tickPreview();
}

async function movePage(from, to) {
  if (from < 0 || to < 0 || from >= state.profile.pages.length || to >= state.profile.pages.length || from === to) return;
  const [moved] = state.profile.pages.splice(from, 1);
  state.profile.pages.splice(to, 0, moved);
  state.selectedIdx = to;
  setDirty(true);
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  $("playlistContainer").querySelector(`[data-index="${to}"]`)?.focus();
  try {
    await invoke("update_profile_live", { profile: state.profile });
    setStatus("已调整播放顺序");
  } catch (err) {
    setStatus(`顺序已调整，但热更新失败：${err?.message || err}`, true);
  }
}

function escapeHtml(s) {
  return String(s ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function renderInspector() {
  const pg = currentPage();
  const form = $("inspectorForm");
  form.innerHTML = "";
  if (!pg) {
    $("inspectorType").textContent = "—";
    $("inspectorDesc").textContent = "请点击左侧「＋ 添加内容」";
    $("focusBar").classList.add("hidden");
    return;
  }
  const schema = schemaFor(pg.program);
  $("inspectorType").textContent = pg.program;
  $("inspectorDesc").textContent = schema ? schema.description : "未找到该内容程序的定义";
  $("pageNameInput").value = pg.name || "";
  $("pageDurationInput").value = pg.duration ?? 8;
  $("pageEnabledInput").checked = pg.enabled !== false;
  $("focusBar").classList.toggle("hidden", pg.program !== "focus_timer");

  if (!schema || !schema.fields.length) {
    form.innerHTML = `<div class="mono-meta">此内容程序无额外可配置字段。</div>`;
    return;
  }

  for (const f of schema.fields) {
    const val = pg.settings && f.key in pg.settings ? pg.settings[f.key] : f.default;
    const fieldEl = document.createElement("div");
    fieldEl.className = "field";

    if (f.type === "bool") {
      const row = document.createElement("label");
      row.className = "switch-row";
      row.innerHTML = `<input type="checkbox" data-key="${f.key}" ${val ? "checked" : ""} /><span class="pill-switch"></span><span>${escapeHtml(f.label)}</span>`;
      fieldEl.appendChild(row);
    } else if (f.type === "choice") {
      fieldEl.innerHTML = `<span>${escapeHtml(f.label)}</span>`;
      const sel = document.createElement("select");
      sel.className = "select-input";
      sel.dataset.key = f.key;
      for (const c of f.choices || []) {
        const opt = document.createElement("option");
        opt.value = c;
        opt.textContent = c;
        if (String(val) === String(c)) opt.selected = true;
        sel.appendChild(opt);
      }
      fieldEl.appendChild(sel);
    } else if (f.type === "multiline") {
      fieldEl.innerHTML = `<span>${escapeHtml(f.label)}</span><textarea class="text-input" data-key="${f.key}">${escapeHtml(val ?? "")}</textarea>`;
    } else if (f.type === "color") {
      fieldEl.innerHTML = `<span>${escapeHtml(f.label)}</span>`;
      const row = document.createElement("div");
      row.className = "color-row";
      const picker = document.createElement("input");
      picker.type = "color";
      picker.className = "color-picker";
      picker.value = /^#[0-9a-fA-F]{6}$/.test(val || "") ? val : "#38d9ff";
      const txt = document.createElement("input");
      txt.type = "text";
      txt.className = "text-input flex-1";
      txt.dataset.key = f.key;
      txt.value = val ?? "#38d9ff";
      picker.oninput = () => (txt.value = picker.value);
      txt.oninput = () => {
        if (/^#[0-9a-fA-F]{6}$/.test(txt.value)) picker.value = txt.value;
      };
      row.append(picker, txt);
      fieldEl.appendChild(row);
    } else if (f.type === "path") {
      fieldEl.innerHTML = `<span>${escapeHtml(f.label)}</span>`;
      const row = document.createElement("div");
      row.className = "path-row";
      const txt = document.createElement("input");
      txt.type = "text";
      txt.className = "text-input flex-1";
      txt.dataset.key = f.key;
      txt.value = val ?? "";
      const bf = document.createElement("button");
      bf.className = "btn btn-subtle";
      bf.textContent = "文件";
      bf.onclick = async () => {
        const picked = await invoke("pick_file", { title: f.label });
        if (picked) txt.value = picked;
      };
      const bd = document.createElement("button");
      bd.className = "btn btn-subtle";
      bd.textContent = "目录";
      bd.onclick = async () => {
        const picked = await invoke("pick_folder", { title: f.label });
        if (picked) txt.value = picked;
      };
      row.append(txt, bf, bd);
      fieldEl.appendChild(row);
    } else {
      const typeAttr = f.type === "int" || f.type === "float" ? "number" : "text";
      const stepAttr = f.type === "float" ? 'step="0.1"' : "";
      fieldEl.innerHTML = `<span>${escapeHtml(f.label)}</span><input type="${typeAttr}" ${stepAttr} class="text-input" data-key="${f.key}" value="${escapeHtml(val ?? "")}" />`;
    }

    if (f.help) {
      const small = document.createElement("small");
      small.textContent = f.help;
      fieldEl.appendChild(small);
    }
    form.appendChild(fieldEl);
  }
}

function collectInspectorIntoCurrent() {
  const pg = currentPage();
  if (!pg) return;
  const schema = schemaFor(pg.program);
  pg.name = $("pageNameInput").value.trim() || pg.name;
  pg.duration = Math.max(0.5, Number($("pageDurationInput").value) || 8);
  pg.enabled = $("pageEnabledInput").checked;
  if (!pg.settings) pg.settings = {};

  if (schema) {
    for (const f of schema.fields) {
      const el = $("inspectorForm").querySelector(`[data-key="${f.key}"]`);
      if (!el) continue;
      if (f.type === "bool") pg.settings[f.key] = !!el.checked;
      else if (f.type === "int") pg.settings[f.key] = Math.round(Number(el.value) || 0);
      else if (f.type === "float") pg.settings[f.key] = Number(el.value) || 0;
      else pg.settings[f.key] = el.value;
    }
  }
}

async function applyChanges() {
  collectInspectorIntoCurrent();
  setDirty(true);
  renderPlaylist();
  refreshThumbnails();
  await invoke("update_profile_live", { profile: state.profile });
  tickPreview();
  setStatus(state.status.running ? "已应用并热更新到小屏轮播" : "已应用更改并刷新预览");
}

function applyBrightnessPreviewFilter() {
  const v = Number($("brightnessSlider").value) || 0;
  $("brightnessValue").textContent = `${v}%`;
  $("bezelSpec").textContent = `${v}% · 428×140 RGB565`;
  const filter = 0.2 + 0.8 * (v / 100);
  $("previewImg").style.filter = `brightness(${filter.toFixed(2)})`;
  $("ambientGlow").style.opacity = String((0.03 + 0.16 * (v / 100)).toFixed(2));
}

async function refreshThumbnails() {
  if (!state.profile.pages.length) return;
  try {
    const thumbs = await invoke("get_page_thumbnails", { pages: state.profile.pages });
    thumbs.forEach((url, i) => {
      const img = $(`thumb-${i}`);
      if (img) img.src = url;
    });
  } catch (_) {}
}

let previewRevision = null;
let previewRequest = 0;
document.addEventListener("visibilitychange", () => {
  tickPreview();
  clearTimeout(state.statusTimer);
  if (!document.hidden) pollStatus();
});

async function tickPreview() {
  const request = ++previewRequest;
  clearTimeout(state.previewTimer);
  if (document.hidden) return;
  const pg = currentPage();
  if (!pg) return;
  try {
    const res = await invoke("get_preview_frame", { page: pg, revision: previewRevision });
    if (request !== previewRequest) return;
    if (res.data_url) $("previewImg").src = res.data_url;
    previewRevision = res.revision;
    $("ambientGlow").style.background = res.accent;
    $("previewMeta").textContent = `${pg.program} · 428×140 (2× 渲染)`;
    state.previewTimer = setTimeout(tickPreview, Math.max(1, Math.min(res.refresh_ms, 60000)));
  } catch (e) {
    if (request === previewRequest) state.previewTimer = setTimeout(tickPreview, 1000);
  }
}

async function pollStatus() {
  try {
    const st = await invoke("get_live_status");
    state.status = st;
    const led = $("connLed");
    const bezelLed = $("bezelLed");
    const runBtn = $("toggleRunBtn");
    led.className = "status-led";
    bezelLed.classList.toggle("live", !!st.running && !!st.connected);

    if (st.running) {
      runBtn.textContent = "■ 停止轮播";
      runBtn.classList.add("stop");
      if (st.blanked) {
        led.classList.add("cyan");
        $("connTitle").textContent = "护屏熄屏中";
        $("connSub").textContent = st.port || "锁屏保护";
      } else if (st.connected) {
        led.classList.add("ok");
        $("connTitle").textContent = "轮播中 · 已连接";
        $("connSub").textContent = `${st.firmware} · ${st.port}`;
      } else {
        led.classList.add("warn");
        $("connTitle").textContent = "断开 · 正在重连";
        $("connSub").textContent = st.error || "重试中…";
      }
      $("activeBroadcastLabel").textContent = st.active_page_name
        ? `▶ ${String(st.active_index + 1).padStart(2, "0")} ${st.active_page_name}${st.locked ? " [已锁定]" : ""} · ${st.chunks} 块`
        : st.message;
    } else {
      runBtn.textContent = "▶ 开始轮播到小屏";
      runBtn.classList.remove("stop");
      if (st.error) {
        led.classList.add("err");
        $("connTitle").textContent = "待机 · 上次异常";
      } else {
        $("connTitle").textContent = "待机 · 串口未占用";
      }
      $("connSub").textContent = st.port ? `${st.firmware} · ${st.port}` : "自动检测 1A86:FE0C";
      $("activeBroadcastLabel").textContent = "未在广播 · 当前仅在本窗口预览";
    }
    $("connSub").title = $("connSub").textContent;
    const lockBtn = $("lockPageBtn");
    lockBtn.classList.toggle("active", !!st.locked);
    lockBtn.textContent = st.locked ? "🔒 已锁定当前页" : "🔓 锁定当前页";
  } catch (_) {}
  clearTimeout(state.statusTimer);
  if (!document.hidden) state.statusTimer = setTimeout(pollStatus, 350);
}

async function saveSettingsSilent() {
  const res = await invoke("save_app_settings_cmd", { settings: state.settings });
  state.settings = res.settings;
  state.apiPort = res.api_port;
  state.autostart = res.autostart;
  renderStatsBar();
  renderAutostart();
  return res.autostart_update_error || null;
}

function openAddModal() {
  const list = $("catalogList");
  list.innerHTML = "";
  state.catalogSelected = state.schemas[0] || null;
  const showDetail = (s) => {
    state.catalogSelected = s;
    const fieldsHtml = s.fields.length
      ? `<ul class="catalog-fields">${s.fields.map((f) => `<li>${escapeHtml(f.label)} <span class="mono-meta">(${f.type})</span></li>`).join("")}</ul>`
      : `<p class="mono-meta">无额外配置项</p>`;
    $("catalogDetail").innerHTML = `
      <h4>${escapeHtml(s.name)}</h4>
      <div class="catalog-meta">${escapeHtml(s.type_id)} · ${escapeHtml(s.category)} · v${escapeHtml(s.version)} · ${escapeHtml(s.source)}</div>
      <p>${escapeHtml(s.description)}</p>
      <div class="group-label">可配置字段</div>
      ${fieldsHtml}
    `;
    list.querySelectorAll(".catalog-item").forEach((el) => el.classList.toggle("active", el.dataset.id === s.type_id));
  };
  for (const s of state.schemas) {
    const btn = document.createElement("button");
    btn.className = "catalog-item";
    btn.dataset.id = s.type_id;
    btn.innerHTML = `<div class="catalog-cat">${escapeHtml(s.category)}</div><div>${escapeHtml(s.name)}</div>`;
    btn.onclick = () => showDetail(s);
    btn.ondblclick = () => {
      showDetail(s);
      confirmAddProgram();
    };
    list.appendChild(btn);
  }
  if (state.catalogSelected) showDetail(state.catalogSelected);
  $("addModal").classList.remove("hidden");
}

async function confirmAddProgram() {
  const s = state.catalogSelected;
  if (!s) return;
  const settings = {};
  for (const f of s.fields) settings[f.key] = f.default;
  state.profile.pages.push({
    id: `${s.type_id}_${Date.now()}`,
    name: s.name,
    program: s.type_id,
    duration: 8.0,
    enabled: true,
    settings,
  });
  state.selectedIdx = state.profile.pages.length - 1;
  $("addModal").classList.add("hidden");
  setDirty(true);
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  tickPreview();
  await invoke("update_profile_live", { profile: state.profile });
  setStatus(`已添加内容程序：${s.name}`);
}

function openSettingsModal() {
  const s = state.settings;
  $("setMinTray").checked = !!s.minimize_to_tray;
  $("setStartMin").checked = !!s.start_minimized;
  $("setAutoBroadcast").checked = !!s.autostart_broadcast;
  $("setLockDim").checked = !!s.auto_dim_on_lock;
  $("setLockAction").value = s.lock_action || "blank";
  $("setLockBright").value = s.lock_brightness ?? 10;
  $("setIdleMin").value = s.idle_dim_minutes ?? 0;
  $("setIdleBright").value = s.idle_brightness ?? 15;
  $("setNightEnabled").checked = !!s.night_dim_enabled;
  $("setNightStart").value = s.night_start || "23:00";
  $("setNightEnd").value = s.night_end || "07:00";
  $("setNightBright").value = s.night_brightness ?? 20;
  $("setWallpaper").value = s.wallpaper_path || "";
  $("setApiEnabled").checked = !!s.local_api_enabled;
  $("setApiPort").value = s.local_api_port ?? 18428;
  $("settingsModal").classList.remove("hidden");
}

async function handleAutostartToggle() {
  const desired = $("autostartToggle").checked;
  const previousEnabled = !!state.autostart.enabled;
  try {
    const st = await invoke("set_autostart", { enabled: desired, method: "registry" });
    state.autostart = st;
    renderAutostart();
    setStatus(desired ? "已开启开机自启（注册表）" : "已关闭开机自启");
  } catch (err) {
    try {
      state.autostart = await invoke("get_autostart_status");
      renderAutostart();
    } catch (refreshErr) {
      state.autostart.enabled = previousEnabled;
      renderAutostart();
      setStatus(`无法刷新开机自启状态：${refreshErr?.message || refreshErr}`, true);
      return;
    }
    if (desired && err?.permission_denied && !state.autostart.enabled) {
      $("autostartErrText").textContent = err.message || "[WinError 5] 拒绝访问";
      $("autostartModal").classList.remove("hidden");
    } else {
      setStatus(`开机自启设置失败：${err?.message || err}`, true);
    }
  }
}

async function requestQuit() {
  const message = state.status.running
    ? "退出将停止小屏轮播并释放串口。未保存的修改会丢失。确定退出？"
    : "未保存的修改会丢失。确定退出程序？";
  if (!window.confirm(message)) return;

  const buttons = [$("exitBtn"), $("quitStudioBtn")];
  for (const button of buttons) button.disabled = true;
  try {
    await invoke("quit_studio");
  } catch (err) {
    for (const button of buttons) button.disabled = false;
    window.alert(`退出失败：${err?.message || err}`);
  }
}

function wireEvents() {
  $("exitBtn").onclick = requestQuit;
  $("quitStudioBtn").onclick = requestQuit;
  document.querySelectorAll("[data-close]").forEach((btn) => {
    btn.onclick = () => $(btn.dataset.close).classList.add("hidden");
  });

  $("profileSelect").onchange = async (e) => {
    const stem = e.target.value;
    if (state.dirty && !window.confirm("当前方案有未保存更改，确定切换吗？")) {
      e.target.value = state.profileStem;
      return;
    }
    try {
      state.profile = await invoke("load_profile_cmd", { stem });
      state.profileStem = stem;
      state.selectedIdx = 0;
      $("brightnessSlider").value = state.profile.brightness;
      applyBrightnessPreviewFilter();
      setDirty(false);
      renderPlaylist();
      renderInspector();
      refreshThumbnails();
      tickPreview();
      setStatus(`已切换方案：${stem}`);
    } catch (err) {
      e.target.value = state.profileStem;
      setStatus(`切换方案失败：${err}`, true);
    }
  };

  $("saveProfileBtn").onclick = async () => {
    collectInspectorIntoCurrent();
    try {
      state.profiles = await invoke("save_profile_cmd", {
        stem: state.profileStem,
        profile: state.profile,
      });
      setDirty(false);
      renderTopControls();
      setStatus(`已保存方案：${state.profileStem}.json`);
    } catch (err) {
      setStatus(`保存失败：${err}`, true);
    }
  };

  $("saveAsBtn").onclick = async () => {
    const name = window.prompt("输入新方案文件名（无需 .json）：", state.profileStem + "_copy");
    if (!name || !name.trim()) return;
    collectInspectorIntoCurrent();
    const stem = name.trim();
    state.profile.name = stem;
    try {
      state.profiles = await invoke("save_profile_cmd", { stem, profile: state.profile });
      state.profileStem = stem;
      setDirty(false);
      renderTopControls();
      setStatus(`已另存为：${stem}.json`);
    } catch (err) {
      setStatus(`另存失败：${err}`, true);
    }
  };

  $("rescanBtn").onclick = async () => {
    const res = await invoke("rescan_plugins");
    state.schemas = res.schemas;
    renderStatsBar();
    renderInspector();
    if (res.errors && res.errors.length) {
      setStatus(`已重扫插件（外部 ${res.external_count} 个，错误 ${res.errors.length} 个）`, true);
    } else {
      setStatus(`已重扫插件：内置 + ${res.external_count} 个外部插件`);
    }
  };

  $("openPluginDirBtn").onclick = () => invoke("open_plugin_dir");
  $("openSettingsBtn").onclick = openSettingsModal;
  $("autostartToggle").onchange = handleAutostartToggle;

  $("useStartupFolderBtn").onclick = async () => {
    $("autostartModal").classList.add("hidden");
    try {
      const st = await invoke("set_autostart", { enabled: true, method: "startup_folder" });
      state.autostart = st;
      renderAutostart();
      setStatus("已通过启动文件夹快捷方式开启开机自启");
    } catch (err) {
      try {
        state.autostart = await invoke("get_autostart_status");
      } catch (_) {}
      renderAutostart();
      setStatus(`启动文件夹设置失败：${err?.message || err}`, true);
    }
  };
  $("prepareDragShortcutBtn").onclick = async () => {
    $("autostartModal").classList.add("hidden");
    try {
      const msg = await invoke("prepare_drag_shortcut");
      setStatus(msg);
    } catch (err) {
      setStatus(String(err), true);
    }
  };

  document.querySelectorAll("#fontPills .seg-btn").forEach((btn) => {
    btn.onclick = async () => {
      if (!(await persistSetting("clock_font", btn.dataset.font))) return;
      renderThemePills();
      refreshThumbnails();
      tickPreview();
      setStatus(`时钟样式已切换：${btn.textContent.trim()}`);
    };
  });

  $("addPageBtn").onclick = openAddModal;
  $("confirmAddBtn").onclick = confirmAddProgram;

  $("deletePageBtn").onclick = async () => {
    if (state.profile.pages.length <= 1) {
      setStatus("至少需要保留一个页面", true);
      return;
    }
    state.profile.pages.splice(state.selectedIdx, 1);
    state.selectedIdx = Math.min(state.selectedIdx, state.profile.pages.length - 1);
    setDirty(true);
    renderPlaylist();
    renderInspector();
    refreshThumbnails();
    tickPreview();
    await invoke("update_profile_live", { profile: state.profile });
    setStatus("已删除页面");
  };

  $("applyChangesBtn").onclick = applyChanges;

  $("toggleRunBtn").onclick = async () => {
    if (state.status.running) {
      await invoke("stop_broadcast");
      setStatus("正在停止轮播…");
    } else {
      collectInspectorIntoCurrent();
      await invoke("update_profile_live", { profile: state.profile });
      await invoke("start_broadcast", { port: state.settings.port || null });
      setStatus("正在启动轮播…");
    }
  };

  $("pushOnceBtn").onclick = async () => {
    const pg = currentPage();
    if (!pg) return;
    collectInspectorIntoCurrent();
    try {
      const msg = await invoke("push_page_once", {
        page: pg,
        brightness: Number($("brightnessSlider").value),
        port: state.settings.port || null,
      });
      setStatus(msg);
    } catch (err) {
      setStatus(String(err), true);
    }
  };

  $("pushPosterBtn").onclick = async () => {
    try {
      const msg = await invoke("push_poster_once", {
        brightness: Number($("brightnessSlider").value),
        port: state.settings.port || null,
      });
      setStatus(msg);
    } catch (err) {
      setStatus(String(err), true);
    }
  };

  $("portSelect").onchange = async (e) => {
    const nextPort = e.target.value;
    if (!(await persistSetting("port", nextPort))) {
      e.target.value = state.settings.port || "";
      return;
    }
    setStatus(`串口已设为：${e.target.value || "自动检测"}`);
  };
  $("refreshPortsBtn").onclick = async () => {
    state.ports = await invoke("list_ports_cmd");
    renderTopControls();
    setStatus(`已扫描串口：${state.ports.length} 个`);
  };

  $("prevPageBtn").onclick = () => invoke("nav_page", { direction: "prev" });
  $("nextPageBtn").onclick = () => invoke("nav_page", { direction: "next" });
  $("lockPageBtn").onclick = () => invoke("set_page_lock", { locked: !state.status.locked });

  $("brightnessSlider").oninput = applyBrightnessPreviewFilter;
  $("applyBrightnessBtn").onclick = async () => {
    const v = Number($("brightnessSlider").value);
    state.profile.brightness = v;
    setDirty(true);
    await invoke("set_brightness", { value: v });
    setStatus(`已应用亮度：${v}%`);
  };

  document.querySelectorAll("#focusBar [data-focus]").forEach((btn) => {
    btn.onclick = async () => {
      const pg = currentPage();
      if (!pg) return;
      await invoke("focus_action", { page: pg, action: btn.dataset.focus });
      tickPreview();
      setStatus(`番茄钟指令：${btn.dataset.focus}`);
    };
  });

  $("pickWallpaperBtn").onclick = async () => {
    const p = await invoke("pick_file", { title: "选择壁纸图片" });
    if (p) $("setWallpaper").value = p;
  };
  $("testNotifyBtn").onclick = async () => {
    try {
      await invoke("send_test_notify");
      setStatus("已发送测试通知到小屏（5s）");
    } catch (err) {
      setStatus(String(err), true);
    }
  };
  $("saveSettingsBtn").onclick = async () => {
    Object.assign(state.settings, {
      minimize_to_tray: $("setMinTray").checked,
      start_minimized: $("setStartMin").checked,
      autostart_broadcast: $("setAutoBroadcast").checked,
      auto_dim_on_lock: $("setLockDim").checked,
      lock_action: $("setLockAction").value,
      lock_brightness: Number($("setLockBright").value) || 0,
      idle_dim_minutes: Number($("setIdleMin").value) || 0,
      idle_brightness: Number($("setIdleBright").value) || 0,
      night_dim_enabled: $("setNightEnabled").checked,
      night_start: $("setNightStart").value.trim(),
      night_end: $("setNightEnd").value.trim(),
      night_brightness: Number($("setNightBright").value) || 0,
      wallpaper_path: $("setWallpaper").value.trim(),
      local_api_enabled: $("setApiEnabled").checked,
      local_api_port: Number($("setApiPort").value) || 18428,
    });
    try {
      const autostartWarning = await saveSettingsSilent();
      $("settingsModal").classList.add("hidden");
      refreshThumbnails();
      tickPreview();
      setStatus(
        autostartWarning
          ? `偏好设置已保存，但开机自启参数更新失败：${autostartWarning}`
          : "偏好设置已保存并生效",
        !!autostartWarning,
      );
    } catch (err) {
      setStatus(`保存设置失败：${err}`, true);
    }
  };

  window.addEventListener("keydown", (e) => {
    if (e.ctrlKey && e.key.toLowerCase() === "s") {
      e.preventDefault();
      $("saveProfileBtn").click();
    } else if (e.key === "Escape") {
      document.querySelectorAll(".modal-backdrop").forEach((m) => m.classList.add("hidden"));
    }
  });

  window.addEventListener("focus", async () => {
    try {
      state.autostart = await invoke("get_autostart_status");
      renderAutostart();
    } catch (_) {}
  });
}

async function init() {
  wireEvents();
  const data = await invoke("get_bootstrap");
  state.schemas = data.schemas;
  state.themes = data.themes;
  state.profiles = data.profiles;
  state.profileStem = data.profile_stem;
  state.profile = data.profile;
  state.settings = data.settings;
  state.ports = data.ports;
  state.autostart = data.autostart;
  state.status = data.status;
  state.apiPort = data.api_port;

  $("brightnessSlider").value = state.profile.brightness ?? 100;
  applyBrightnessPreviewFilter();
  renderTopControls();
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  tickPreview();
  pollStatus();
  setStatus(`已就绪 · 当前方案 ${state.profileStem}`);
}

init();
