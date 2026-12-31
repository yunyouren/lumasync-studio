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
  selectedIdx: 0,
  dirty: false,
  unapplied: false,
  pluginRevision: 0,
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

const draftKey = "lumasync.editorDraft.v1";
let editTimer;
let profileBusy = false;
let savedProfile, appliedProfile;

function setDirty(flag, unapplied = state.unapplied) {
  const changed = state.dirty !== flag;
  state.dirty = flag;
  state.unapplied = false;
  $("dirtyBadge").classList.toggle("hidden", !flag);
  $("dirtyBadge").textContent = state.unapplied ? "● 草稿未应用" : "● 已应用，未保存";
  $("saveProfileBtn").disabled = !flag;

  if (changed) invoke("set_editor_dirty", { dirty: flag }).catch((err) => setStatus(String(err), true));
  if (!flag) clearTimeout(editTimer);
  try {
    if (flag) {
      localStorage.setItem(draftKey, JSON.stringify({
        root: state.root, stem: state.profileStem, profile: state.profile, index: state.selectedIdx,
      }));
    } else localStorage.removeItem(draftKey);
  } catch (_) {
    if (flag) setStatus("本机暂存不可用，请在退出前保存方案", true);
  }
}

function refreshDraftState() {
  const edited = JSON.stringify(state.profile);
  setDirty(edited !== savedProfile || edited !== appliedProfile, edited !== appliedProfile);
}

function captureEdit(event) {
  if (!currentPage() || profileBusy) return;
  collectInspectorIntoCurrent();
  refreshDraftState();
  clearTimeout(editTimer);
  clearTimeout(state.previewTimer);
  ++previewRequest;
  if (event?.isComposing) return;
  editTimer = setTimeout(async () => {
    renderPlaylist();
    refreshThumbnails();
    tickPreview();
    try {
      const sent = JSON.stringify(state.profile);
      await invoke("update_profile_live", { profile: state.profile });
      appliedProfile = sent;
      refreshDraftState();
      setStatus("已同步到小屏，待保存");
    } catch (err) {
      setStatus("同步小屏失败，仍保留编辑内容 · " + (err?.message || err), true);
    }
  }, 300);
}

async function liveStructure(message) {
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  tickPreview();
  if (state.unapplied) {
    setStatus(message);
    return;
  }
  try {
    const sent = JSON.stringify(state.profile);
    await invoke("update_profile_live", { profile: state.profile });
    appliedProfile = sent;
    refreshDraftState();
    setStatus(message);
  } catch (err) {
    setDirty(true, true);
    setStatus("更新小屏失败，草稿已保留 · " + (err?.message || err), true);
  }
}

function choose(title, message, accept, discard = "", danger = false) {
  const dialog = $("choiceDialog");
  if (dialog.open) return Promise.resolve("cancel");
  $("choiceTitle").textContent = title;
  $("choiceText").textContent = message;
  $("choiceDiscard").textContent = discard;
  $("choiceDiscard").classList.toggle("hidden", !discard);
  $("choiceAccept").textContent = accept;
  $("choiceAccept").className = "btn " + (danger ? "btn-danger" : "btn-cyan");
  dialog.returnValue = "cancel";
  return new Promise((resolve) => {
    dialog.addEventListener("close", () => resolve(dialog.returnValue || "cancel"), { once: true });
    dialog.showModal();
  });
}

async function restoreDraft() {
  let draft;
  try { draft = JSON.parse(localStorage.getItem(draftKey)); } catch (_) { return; }
  if (!draft || draft.root !== state.root || draft.stem !== state.profileStem ||
      !Array.isArray(draft.profile?.pages)) return;
  const answer = await choose("恢复上次编辑？", "方案「" + draft.stem +
    "」有未保存的内容。恢复后只在编辑器预览。", "恢复草稿", "放弃草稿");
  if (answer === "accept") {
    state.profile = draft.profile;
    state.selectedIdx = Math.max(0, Math.min(draft.index || 0, state.profile.pages.length - 1));
    setDirty(true, true);
  } else if (answer === "discard") setDirty(false);
}

async function profileCommand(action, target = "") {
  if (profileBusy) return false;
  profileBusy = true;
  const shell = document.querySelector(".app-shell");
  shell.inert = true;
  $("profileSubmit").disabled = true;
  try {
    const data = await invoke("profile_command", {
      current: state.profileStem, action, target,
      profile: action === "save" || action === "copy" ? state.profile : null,
    });
    state.profile = data.profile;
    savedProfile = appliedProfile = JSON.stringify(state.profile);
    state.profiles = data.profiles;
    state.profileStem = state.settings.last_profile = data.profile_stem;
    if (action === "load" || action === "delete") state.selectedIdx = 0;
    state.selectedIdx = Math.max(0, Math.min(state.selectedIdx, state.profile.pages.length - 1));
    $("brightnessSlider").value = state.profile.brightness;
    applyBrightnessPreviewFilter();
    setDirty(false);
    renderTopControls();
    renderPlaylist();
    renderInspector();
    refreshThumbnails();
    tickPreview();
    const label = { load: "已切换方案", save: "已保存并应用", copy: "已另存副本并切换", rename: "已重命名", delete: "已移入回收目录，当前方案" };
    setStatus(label[action] + " · " + state.profileStem);
    return true;
  } catch (err) {
    const problem = err?.message || String(err);
    if ($("profileDialog").open) {
      $("profileError").textContent = problem;
      $("profileError").classList.remove("hidden");
    } else setStatus("方案操作失败 · " + problem, true);
    return false;
  } finally {
    profileBusy = false;
    shell.inert = false;
    $("profileSubmit").disabled = false;
    $("profileSelect").value = state.profileStem;
  }
}

async function resolveDraft(verb) {
  if (!state.dirty) return true;
  const action = await choose("保存当前方案？", "方案「" + state.profileStem +
    "」有未保存的修改。放弃后将丢失这些修改。", "保存并" + verb, "不保存");
  return action === "discard" || (action === "accept" && await profileCommand("save"));
}

function profileMode(mode) {
  const del = mode === "delete";
  const copy = mode === "copy";
  const last = state.profiles.length <= 1;
  $("profileForm").dataset.mode = mode;
  $("profileActions").querySelectorAll("[data-action]").forEach((b) => {
    b.setAttribute("aria-pressed", String(b.dataset.action === mode));
  });
  $("profileError").classList.add("hidden");
  $("profileNameField").classList.toggle("hidden", del);
  $("profileName").disabled = del;
  $("profileName").value = copy ? state.profileStem.slice(0, 157) + "_副本" : state.profileStem;
  $("profileHint").textContent = copy ? "复制当前内容和草稿，切换到新方案。原文件保持不变。" :
    del ? (last ? "至少需要保留一个方案。" : "此方案将移入 profiles/.trash，并切换到另一个可用方案。") :
    "名称会同步更新为文件名，无需输入 .json。";
  $("profileSubmit").textContent = copy ? "创建并切换" : del ? "删除方案" : "确认重命名";
  $("profileSubmit").disabled = del && last;
  $("profileSubmit").className = "btn " + (del ? "btn-danger" : "btn-cyan");
  if (!del) {
    $("profileName").focus();
    $("profileName").select();
  }
}

function wireProfiles() {
  $("saveProfileBtn").onclick = () => profileCommand("save");
  $("profileSelect").onchange = async (event) => {
    const target = event.target.value;
    event.target.value = state.profileStem;
    if (target !== state.profileStem && await resolveDraft("切换")) await profileCommand("load", target);
  };
  $("saveAsBtn").onclick = () => {
    $("profileCurrent").textContent = "当前方案 · " + state.profileStem;
    $("profileDialog").showModal();
    profileMode("copy");
  };
  document.querySelectorAll("#profileActions [data-action]").forEach((b) => {
    b.onclick = () => profileMode(b.dataset.action);
  });
  $("profileForm").onsubmit = async (event) => {
    event.preventDefault();
    const mode = event.currentTarget.dataset.mode;
    const name = $("profileName").value.trim();
    if (mode === "delete") {
      if (await choose("删除方案？", "确认移除「" + state.profileStem + "」？" +
        (state.dirty ? "未保存的草稿也会丢失。" : ""), "移入回收目录", "", true) !== "accept") return;
    } else if (mode === "rename" && !(await resolveDraft("重命名"))) return;
    if (await profileCommand(mode, name)) $("profileDialog").close();
  };
  document.querySelectorAll("[data-dismiss]").forEach((b) => {
    b.onclick = () => b.closest("dialog").close();
  });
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

  sel.setAttribute("aria-label", "当前方案");
  sel.title = state.profileStem;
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

  if (state.settings.port && !pSel.value) {
    pSel.add(new Option(state.settings.port + "（离线）", state.settings.port, true, true));
  }
  renderThemePills();
  renderAutostart();
  $("statsText").textContent = `v${state.version}`;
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
  } else if (st.enabled && !st.matches_current) {
    badge.textContent = "需检查";
    badge.title = "启动路径或参数不匹配，关闭后重新开启可修复";
    badge.classList.add("warn");
  } else if (st.error) {
    badge.textContent = "受限";
    badge.classList.add("warn");
  } else {
    badge.textContent = "";
    badge.classList.add("hidden");
  }
}

async function showDiagnostics() {
  const dialog = $("diagnosticsDialog");
  if (!dialog.open) dialog.showModal();
  $("diagAction").textContent = "";
  $("refreshDiag").disabled = true;
  $("diagnosticsTime").textContent = "正在检查本次运行状态…";
  const rows = $("diagRows");
  const row = (label, value, kind = "") => {
    const title = document.createElement("dt");
    const text = document.createElement("dd");
    title.textContent = label;
    text.textContent = value;
    if (kind) text.className = kind;
    rows.append(title, text);
  };
  try {
    const d = await invoke("get_diagnostics");
    rows.replaceChildren();
    const st = d.status;
    const a = d.autostart;
    const method = { registry: "注册表", startup_folder: "启动文件夹", both: "注册表和启动文件夹" };
    const auto = a.disabled_by_windows ? "已被 Windows 禁用" : a.error ||
      (a.enabled ? (a.matches_current ? "已启用 · " + (method[a.method] || "当前用户") : "路径或参数与当前版本不一致") : "未启用");
    const port = st.connected ? st.port + " · " + (st.firmware || "已连接") :
      (d.configured_port || "自动检测") + (st.reconnecting ? " · 重连中" : " · 未占用");
    $("diagnosticsTime").textContent = "检查于 " + new Date().toLocaleTimeString() + " · 进程 " + d.pid;
    row("当前版本", "v" + d.version + " · 构建 " + d.build);
    row("可执行文件", d.exe);
    row("内容程序", state.schemas.length + " 个");
    row("小屏输出", "428×140 · RGB565 · 2× 渲染" + (st.running ? " · " + st.chunks + " 块" : ""));
    row("小屏串口", port, st.connected ? "ok" : st.reconnecting ? "warn" : "");
    row("播放状态", !st.running ? "已停止" : st.blanked ? "护屏中" : st.reconnecting ? "等待连接" :
      (st.locked ? "已锁页" : "轮播中") + " · 亮度 " + st.effective_brightness + "%");
    row("开机自启", auto, a.disabled_by_windows || a.error || (a.enabled && !a.matches_current) ? "warn" : "");
    row("系统托盘", d.tray_ready ? "图标已注册" : "图标不可用 · 使用任务栏", d.tray_ready ? "ok" : "warn");
    row("本地 API", d.api_port ? "127.0.0.1:" + d.api_port : d.api_enabled ? "启动失败" : "已关闭");
    if (d.power) {
      const p = d.power;
      const display = !p.follow_display ? "联动已关闭" : !p.display_registered ? "显示通知不可用" :
        (["显示器已关闭", "显示器已开启", "显示器已调暗"][p.display_state] || "等待显示通知");
      row("电源联动", display + " · " + (p.sleep_registered ? "休眠监听正常" : "休眠通知不可用"),
        !p.sleep_registered || (p.follow_display && !p.display_registered) ? "warn" : "");
    }
    row("显卡采集", d.gpu_source || "等待采样或无可用数据");
    $("diagError").textContent = st.error || d.last_error || "暂无异常记录";
    $("diagError").classList.toggle("warn", !!(st.error || d.last_error));
  } catch (err) {
    rows.replaceChildren();
    $("diagnosticsTime").textContent = "本次检查未完成";
    $("diagError").textContent = String(err?.message || err);
    $("diagError").classList.add("warn");
  } finally {
    $("refreshDiag").disabled = false;
  }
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
    card.title = "拖动或按 Ctrl+Shift+↑/↓ 排序";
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
  clearTimeout(editTimer);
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
  await liveStructure("已调整播放顺序");
  $("playlistContainer").querySelector(`[data-index="${to}"]`)?.focus();
}

function escapeHtml(s) {
  return String(s ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

let originalSettings;

function refreshWork(program) {
  for (const pg of state.profile.pages) {
    if (pg.program === program) thumbnails.delete(pg.id);
  }
  if (currentPage()?.program === program) tickPreview();
  refreshThumbnails();
}

async function renderWorkPanel(form, program) {
  const box = document.createElement("section");
  box.className = "field work-panel";
  form.append(box);
  box.oninput = box.oncompositionend = (e) => e.stopPropagation();
  try {
    if (program === "ai_status") {
      const providers = [
        ["codex", "Codex", "在 Codex 设置 → Hooks 中审核并信任，再开启新会话。"],
        ["gemini", "Gemini CLI", "重新启动 Gemini CLI 后生效。"],
        ["antigravity", "Antigravity", "在 Antigravity 的 Hooks 中核对，必要时重启应用。"],
      ];
      const hint = document.createElement("small");
      hint.textContent = "接入会修改当前用户的全局 Hooks，显示项目目录名，不保存对话。";
      const received = new Set(await invoke("ai_sources"));
      for (const [provider, label, help] of providers) {
        const row = document.createElement("div");
        row.className = "ai-source";
        row.innerHTML = '<strong></strong><span></span><button class="btn btn-subtle" disabled>接入</button>';
        const [name, status, button] = row.children;
        name.textContent = label;
        status.dataset.provider = provider;
        box.append(row);
        let config;
        async function sync(enable) {
          button.disabled = true;
          try {
            config = await invoke("ai_hooks", { provider, enable });
            const configured = config !== "off";
            button.textContent = configured ? "移除" : "接入";
            button.setAttribute("aria-label", button.textContent + label);
            status.textContent = {disabled:"已禁用", partial:"配置不全", off:"未接入",
              configured:received.has(provider) ? "已收事件" : "已配置"}[config];
            status.dataset.config = config;
            row.title = help;
            if (enable !== null) hint.textContent = enable ? help : "已移除该接入。现有会话可能需要重启后生效。";
          } catch (err) {
            status.textContent = "配置异常";
            hint.textContent = String(err);
          } finally { button.disabled = !config; }
        }
        button.onclick = () => sync(config === "off");
        await sync(null);
      }
      box.append(hint);
      return;
    }
    let items = await invoke("get_todos");
    let editing = null, undo = null, dragging = null, busy = false;
    box.innerHTML = '<div class="todo-entry"><input class="text-input" maxlength="120" placeholder="添加待办，回车确认" aria-label="待办标题"><button class="btn btn-subtle">添加</button></div><div class="todo-list"></div><details><summary></summary><div></div></details><button class="btn btn-ghost" hidden>撤销删除</button><small>所有方案共用 · 修改立即保存并同步</small>';
    const input = box.querySelector("input");
    const submit = box.querySelector("button");
    const restore = box.querySelector("button[hidden]");
    const details = box.querySelector("details");
    const list = box.querySelector(".todo-list");
    const history = details.querySelector("div");
    function reset() {
      editing = null;
      input.value = "";
      submit.textContent = "添加";
    }
    async function save(next, deleted = null) {
      if (busy) return false;
      busy = true;
      box.inert = true;
      try {
        await invoke("save_todos", {items:next});
        if (editing && !next.some(item => item.id === editing)) reset();
        undo = deleted;
        items = next;
        refreshWork("todos");
        return true;
      } catch (err) { setStatus(String(err), true); return false; }
      finally { busy = box.inert = false; draw(); }
    }
    submit.onclick = async () => {
      const title = input.value.trim();
      if (!title || busy) return;
      const next = editing ? items.map(i => i.id === editing ? {...i,title} : i)
        : [...items, {id:crypto.randomUUID(), title, done:false, pinned:false}];
      if (await save(next)) reset();
      input.focus();
    };
    input.onkeydown = e => {
      if (e.isComposing) return;
      if (e.key === "Enter") submit.click();
      if (e.key === "Escape") reset();
    };
    restore.onclick = () => undo && save(undo);
    function draw() {
      list.replaceChildren();
      history.replaceChildren();
      restore.hidden = !undo;
      for (const item of [...items].sort((a,b) => Number(b.pinned)-Number(a.pinned))) {
        const row = document.createElement("div");
        row.className = "todo-row";
        row.innerHTML = '<input type="checkbox" aria-label="完成"><button class="todo-title"></button><button class="todo-pin"></button><button title="删除" aria-label="删除">×</button>';
        const [check, title, pin, del] = row.children;
        const toggle = key => save(items.map(i => i === item ? {...i,[key]:!i[key]} : i));
        check.checked = item.done;
        check.onchange = () => toggle("done");
        title.textContent = item.title;
        title.title = item.title + " · 点击编辑，拖动排序";
        title.onclick = () => {
          editing = item.id;
          input.value = item.title;
          submit.textContent = "确认";
          input.select();
        };
        pin.textContent = item.pinned ? "★" : "☆";
        pin.title = item.pinned ? "取消置顶" : "置顶";
        pin.hidden = item.done;
        pin.onclick = () => toggle("pinned");
        del.onclick = () => save(items.filter(i => i !== item), items);
        row.draggable = !item.done;
        row.ondragstart = e => { dragging = item; e.dataTransfer.setData("text/plain", item.id); };
        row.ondragend = () => { dragging = null; };
        row.ondragover = e => { if (dragging && !item.done) e.preventDefault(); };
        row.ondrop = e => {
          e.preventDefault();
          if (!dragging || dragging === item || item.done) return;
          const next = items.filter(i => i !== dragging);
          const rect = row.getBoundingClientRect();
          next.splice(next.indexOf(item) + Number(e.clientY > rect.top + rect.height/2), 0, {...dragging,pinned:item.pinned});
          dragging = null;
          save(next);
        };
        (item.done ? history : list).append(row);
      }
      details.hidden = !history.childElementCount;
      details.querySelector("summary").textContent = "已完成 (" + history.childElementCount + ")";
    }
    draw();
  } catch (err) { box.textContent = String(err); }
}

function renderInspector() {
  const pg = currentPage();
  const form = $("inspectorForm");
  form.innerHTML = "";
  originalSettings = pg && JSON.parse(savedProfile).pages.find((page) => page.id === pg.id)?.settings;
  $("clockOptions").classList.toggle("hidden", pg?.program !== "clock_weather");
  if (!pg) {
    $("inspectorDesc").textContent = "请点击左侧「＋ 添加内容」";
    $("focusBar").classList.add("hidden");
    return;
  }
  const schema = schemaFor(pg.program);
  $("inspectorDesc").textContent = schema ? schema.name : "未找到该内容程序的定义";
  $("pageNameInput").value = pg.name || "";
  $("pageDurationInput").value = pg.duration ?? 8;
  $("pageEnabledInput").checked = pg.enabled !== false;
  $("focusBar").classList.toggle("hidden", pg.program !== "focus_timer");

  if (["todos", "ai_status"].includes(pg.program)) renderWorkPanel(form, pg.program);
  if (!schema || !schema.fields.length) {
    form.innerHTML = `<div class="mono-meta">此内容程序无额外可配置字段。</div>`;
    return;
  }

  for (const f of schema.fields) {
    const fallback = pg.program === "ai_status" && f.key === "end_alerts" ? pg.settings?.alerts ?? true : f.default;
    const val = pg.settings && f.key in pg.settings ? pg.settings[f.key] : fallback;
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
        if (picked && txt.isConnected) {
          txt.value = picked;
          captureEdit();
        }
      };
      const bd = document.createElement("button");
      bd.className = "btn btn-subtle";
      bd.textContent = "目录";
      bd.onclick = async () => {
        const picked = await invoke("pick_folder", { title: f.label });
        if (picked && txt.isConnected) {
          txt.value = picked;
          captureEdit();
        }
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
    // Keep omitted defaults implicit, including when an edit is reverted.
    for (const f of schema.fields) {
      const el = $("inspectorForm").querySelector(`[data-key="${f.key}"]`);
      if (!el) continue;
      if (f.type === "bool") pg.settings[f.key] = !!el.checked;
      else if (f.type === "int") pg.settings[f.key] = Math.round(Number(el.value) || 0);
      else if (f.type === "float") pg.settings[f.key] = Number(el.value) || 0;
      else pg.settings[f.key] = el.value;
      const implicit = pg.program === "ai_status" && f.key === "end_alerts" ? pg.settings.alerts ?? true : f.default;
      if (originalSettings && !(f.key in originalSettings) && pg.settings[f.key] === implicit) delete pg.settings[f.key];
    }
  }
}

function applyBrightnessPreviewFilter() {
  const v = Number($("brightnessSlider").value) || 0;
  $("brightnessValue").textContent = `${v}%`;
  const filter = 0.2 + 0.8 * (v / 100);
  $("previewImg").style.filter = `brightness(${filter.toFixed(2)})`;
  $("ambientGlow").style.opacity = String((0.03 + 0.16 * (v / 100)).toFixed(2));
}

const thumbnails = new Map();
const dynamicPrograms = new Set([
  "ai_status", "now_playing", "system_monitor", "clock_weather", "focus_timer", "countdown", "gallery", "ticker",
]);
const thumbnailInterval = 2500;

function thumbnailKey(pg) {
  const { theme, wallpaper_path, clock_font } = state.settings;
  return JSON.stringify([pg.program, pg.settings, theme,
    theme === "wallpaper" && wallpaper_path, pg.program === "clock_weather" && clock_font,
    schemaFor(pg.program)?.source?.startsWith("外部") && state.pluginRevision]);
}

async function refreshThumbnails(tick = false) {
  if (document.hidden) return;
  const pages = state.profile.pages;
  if (!tick) {
    const ids = new Set(pages.map((pg) => pg.id));
    for (const id of thumbnails.keys()) {
      if (!ids.has(id)) thumbnails.delete(id);
    }
  }
  const pending = [];
  const now = performance.now();
  const viewport = $("playlistContainer").getBoundingClientRect();
  pages.forEach((pg, i) => {
    const img = $("thumb-" + i);
    if (!img) return;
    const old = thumbnails.get(pg.id);
    const fresh = old && (old.pending || !dynamicPrograms.has(pg.program) || now < old.next);
    if (tick && fresh) return;
    const key = thumbnailKey(pg);
    if (old && old.key !== key) thumbnails.delete(pg.id);
    if (old?.key === key && old.url && !img.hasAttribute("src")) img.src = old.url;
    // The selected card is supplied by tickPreview, never a second render.
    if (i === state.selectedIdx || (fresh && old.key === key)) return;
    const rect = img.getBoundingClientRect();
    if (rect.bottom <= viewport.top || rect.top >= viewport.bottom) return;
    const item = { id: pg.id, key, pending: true, url: old?.key === key ? old.url : null };
    thumbnails.set(pg.id, item);
    pending.push({ item, page: pg });
  });
  if (!pending.length) return;
  try {
    const urls = await invoke("get_page_thumbnails", { pages: pending.map(({ page }) => page) });
    pending.forEach(({ item }, i) => {
      if (thumbnails.get(item.id) !== item) return;
      const index = state.profile.pages.findIndex((p) => p.id === item.id);
      if (index < 0 || index === state.selectedIdx || thumbnailKey(state.profile.pages[index]) !== item.key || !urls[i]) {
        thumbnails.delete(item.id);
        return;
      }
      item.pending = false;
      item.next = performance.now() + (state.profile.pages[index].program === "ai_status" ? 60000 : thumbnailInterval);
      const img = $("thumb-" + index);
      if (img && item.url !== urls[i]) img.src = urls[i];
      item.url = urls[i];
    });
  } catch (_) {
    for (const { item } of pending) {
      if (thumbnails.get(item.id) === item) thumbnails.delete(item.id);
    }
  }
}

let previewRevision = null;
let previewUrl = null;
let previewRequest = 0;
document.addEventListener("visibilitychange", () => {
  tickPreview();
  clearTimeout(state.statusTimer);
  if (!document.hidden) {
    refreshThumbnails();
    pollStatus();
  }
});

async function tickPreview() {
  const request = ++previewRequest;
  clearTimeout(state.previewTimer);
  if (document.hidden) return;
  const pg = currentPage();
  if (!pg) {
    previewRevision = previewUrl = null;
    $("previewImg").removeAttribute("src");
    return;
  }
  try {
    const res = await invoke("get_preview_frame", { page: pg, revision: previewRevision });
    if (request !== previewRequest) return;
    if (res.data_url) {
      previewUrl = res.data_url;
      $("previewImg").src = previewUrl;
    }
    previewRevision = res.revision;
    // A deduplicated reply reuses the previous frame, even after a page switch.
    const img = $("thumb-" + state.selectedIdx);
    const cached = thumbnails.get(pg.id);
    if (img && previewUrl && (res.data_url || cached?.pending || cached?.url !== previewUrl || !img.hasAttribute("src"))) {
      img.src = previewUrl;
      thumbnails.set(pg.id, {
        key: thumbnailKey(pg), url: previewUrl, next: performance.now() + (pg.program === "ai_status" ? 60000 : thumbnailInterval),
      });
    }
    $("ambientGlow").style.background = res.accent;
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

    runBtn.disabled = false;
    $("pageNav").classList.toggle("hidden", !st.running);
    $("pushOnceBtn").classList.toggle("hidden", !!st.running);
    $("pushPosterBtn").classList.toggle("hidden", !!st.running);
    $("testNotifyBtn").classList.toggle("hidden", !st.running);
    $("testNotifyBtn").disabled = !st.connected || !!st.blanked;
    if (st.running) {
      runBtn.textContent = "■ 停止轮播";
      runBtn.classList.add("stop");
      if (st.blanked) {
        led.classList.add("cyan");
        $("connTitle").textContent = "护屏熄屏中";
        $("connSub").textContent = st.port || "零亮度";
      } else if (st.connected) {
        led.classList.add("ok");
        $("connTitle").textContent = "轮播中 · 已连接";
        $("connSub").textContent = st.port;
      } else {
        led.classList.add("warn");
        $("connTitle").textContent = "断开 · 正在重连";
        $("connSub").textContent = st.error || "重试中…";
      }
      $("activeBroadcastLabel").textContent = st.blanked ? "护屏中" : !st.connected ? "等待连接" :
        st.active_page_name ? `小屏当前显示 · ${st.active_page_name}${st.locked ? "（已锁定）" : ""}` : "准备播放";
    } else {
      runBtn.textContent = "▶ 开始轮播";
      runBtn.classList.remove("stop");
      if (st.error) {
        led.classList.add("err");
        $("connTitle").textContent = "待机 · 上次异常";
      } else {
        $("connTitle").textContent = "待机";
      }
      $("connSub").textContent = state.settings.port || "自动检测";
      $("activeBroadcastLabel").textContent = "待机";
    }
    $("connSub").title = $("connSub").textContent;
    const lockBtn = $("lockPageBtn");
    lockBtn.classList.toggle("active", !!st.locked);
    lockBtn.textContent = st.locked ? "🔒 已锁定当前页" : "🔓 锁定当前页";
  } catch (_) {}
  refreshThumbnails(true);
  clearTimeout(state.statusTimer);
  if (!document.hidden) state.statusTimer = setTimeout(pollStatus, state.status.running ? 750 : 1500);
}

async function saveSettingsSilent() {
  const res = await invoke("save_app_settings_cmd", { settings: state.settings });
  state.settings = res.settings;
  state.autostart = res.autostart;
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
      ? `<ul class="catalog-fields">${s.fields.map((f) => `<li>${escapeHtml(f.label)}</li>`).join("")}</ul>`
      : `<p class="mono-meta">无额外配置项</p>`;
    $("catalogDetail").innerHTML = `
      <h4>${escapeHtml(s.name)}</h4>
      <div class="catalog-meta">${escapeHtml(s.category || "")}</div>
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
  await liveStructure(`已添加内容程序 · ${s.name}`);
}

function updateSettingsFields() {
  $("setLockAction").closest(".inline-fields").classList.toggle("hidden", !$("setLockDim").checked);
  $("setLockBright").closest("label").classList.toggle("hidden", $("setLockAction").value !== "dim");
  $("setIdleBright").closest("label").classList.toggle("hidden", Number($("setIdleMin").value) <= 0);
  $("setNightStart").closest(".inline-fields").classList.toggle("hidden", !$("setNightEnabled").checked);
  $("setApiPort").closest(".inline-fields").classList.toggle("hidden", !$("setApiEnabled").checked);
}

function openSettingsModal() {
  const s = state.settings;
  $("setMinTray").checked = !!s.minimize_to_tray;
  $("setStartMin").checked = !!s.start_minimized;
  $("setAutoBroadcast").checked = !!s.autostart_broadcast;
  $("setFollowDisplay").checked = s.follow_display !== false;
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
  $("pluginResult").textContent = "";
  updateSettingsFields();
  $("settingsModal").classList.remove("hidden");
}

async function handleAutostartToggle() {
  const desired = $("autostartToggle").checked;
  const previousEnabled = !!state.autostart.enabled;
  try {
    const st = await invoke("set_autostart", { enabled: desired, method: "registry" });
    state.autostart = st;
    renderAutostart();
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
  if (profileBusy) return;
  if (state.dirty) {
    if (!(await resolveDraft("退出"))) return;
  } else if (await choose("退出程序？", state.status.running ?
    "轮播会停止，串口将释放。小屏保留最后一帧。" : "将关闭编辑器和托盘菜单。", "退出程序", "", true) !== "accept") return;

  const dirty = state.dirty;
  try {
    if (dirty) setDirty(false);
    await invoke("quit_studio");
  } catch (err) {
    if (dirty) setDirty(true, true);
    setStatus("退出失败 · " + (err?.message || err), true);
  }
}

function wireEvents() {
  $("exitBtn").onclick = requestQuit;
  $("playlistContainer").addEventListener("scrollend", () => refreshThumbnails());
  $("settingsModal").addEventListener("input", updateSettingsFields);
  const connection = $("connection");
  document.addEventListener("pointerdown", (e) => {
    if (!connection.contains(e.target)) connection.open = false;
  });
  connection.ontoggle = () => { $("portResult").textContent = ""; };
  document.querySelectorAll("[data-close]").forEach((btn) => {
    btn.onclick = () => $(btn.dataset.close).classList.add("hidden");
  });

  wireProfiles();
  $("diagnoseBtn").onclick = showDiagnostics;
  $("refreshDiag").onclick = showDiagnostics;
  const inspector = document.querySelector(".inspector");
  inspector.addEventListener("input", captureEdit);
  inspector.addEventListener("compositionend", captureEdit);
  window.__TAURI__.event?.listen("editor-quit-request", requestQuit);
  window.__TAURI__.event?.listen("ai-update", ({payload}) => {
    for (const status of document.querySelectorAll(".ai-source [data-config='configured']")) {
      if (status.dataset.provider === payload) status.textContent = "已收事件";
    }
    refreshWork("ai_status");
  });

  $("rescanBtn").onclick = async () => {
    let res;
    try {
      res = await invoke("rescan_plugins");
    } catch (err) {
      $("pluginResult").textContent = String(err);
      return;
    }
    state.schemas = res.schemas;
    state.pluginRevision++;
    refreshThumbnails();
    tickPreview();
    renderInspector();
    $("pluginResult").textContent = `外部插件 ${res.external_count} 个` +
      (res.errors?.length ? `，${res.errors.length} 个错误` : "");
  };

  $("openPluginDirBtn").onclick = () => invoke("open_plugin_dir").catch((err) => {
    $("pluginResult").textContent = String(err);
  });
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
    };
  });

  $("addPageBtn").onclick = openAddModal;
  $("confirmAddBtn").onclick = confirmAddProgram;

  $("deletePageBtn").onclick = async () => {
    if (state.profile.pages.length <= 1) {
      setStatus("至少需要保留一个页面", true);
      return;
    }
    if (await choose("删除页面？", "将从播放列表移除「" + currentPage().name + "」。",
      "删除页面", "", true) !== "accept") return;
    state.profile.pages.splice(state.selectedIdx, 1);
    state.selectedIdx = Math.min(state.selectedIdx, state.profile.pages.length - 1);
    setDirty(true);
    await liveStructure("已删除页面");
  };


  $("toggleRunBtn").onclick = async () => {
    if (state.status.running) {
      await invoke("stop_broadcast");
      await pollStatus();
    } else {
      await invoke("start_broadcast", { port: state.settings.port || null });
      await pollStatus();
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
      $("diagAction").textContent = await invoke("push_poster_once", {
        brightness: Number($("brightnessSlider").value),
        port: state.settings.port || null,
      });
    } catch (err) {
      $("diagAction").textContent = String(err);
    }
  };

  $("portSelect").onchange = async (e) => {
    const nextPort = e.target.value;
    if (!(await persistSetting("port", nextPort))) {
      e.target.value = state.settings.port || "";
      return;
    }
    connection.open = false;
    pollStatus();
  };
  $("refreshPortsBtn").onclick = async () => {
    try {
      state.ports = await invoke("list_ports_cmd");
      renderTopControls();
      $("portResult").textContent = `找到 ${state.ports.length} 个串口`;
    } catch (err) {
      $("portResult").textContent = String(err);
    }
  };

  $("prevPageBtn").onclick = () => invoke("nav_page", { direction: "prev" });
  $("nextPageBtn").onclick = () => invoke("nav_page", { direction: "next" });
  $("lockPageBtn").onclick = () => invoke("set_page_lock", { locked: !state.status.locked });

  $("brightnessSlider").oninput = applyBrightnessPreviewFilter;
  $("applyBrightnessBtn").onclick = async () => {
    const v = Number($("brightnessSlider").value);
    try {
      await invoke("set_brightness", { value: v });
      state.profile.brightness = v;
      const applied = JSON.parse(appliedProfile);
      applied.brightness = v;
      appliedProfile = JSON.stringify(applied);
      refreshDraftState();
      setStatus(state.status.running ? "亮度已设置" : "亮度将在下次上屏时生效");
    } catch (err) {
      setStatus(String(err), true);
    }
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
      $("diagAction").textContent = "测试通知已提交，显示 5 秒";
    } catch (err) {
      $("diagAction").textContent = String(err);
    }
  };
  $("saveSettingsBtn").onclick = async () => {
    Object.assign(state.settings, {
      minimize_to_tray: $("setMinTray").checked,
      start_minimized: $("setStartMin").checked,
      autostart_broadcast: $("setAutoBroadcast").checked,
      follow_display: $("setFollowDisplay").checked,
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
    if (document.querySelector("dialog[open]") || e.isComposing || profileBusy) return;
    if (e.ctrlKey && e.key.toLowerCase() === "s") {
      e.preventDefault();
      $("saveProfileBtn").click();
    } else if (e.key === "Escape") {
      connection.open = false;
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
  state.root = data.app_root;
  state.version = data.version;
  savedProfile = appliedProfile = JSON.stringify(state.profile);
  await restoreDraft();

  $("brightnessSlider").value = state.profile.brightness ?? 100;
  applyBrightnessPreviewFilter();
  renderTopControls();
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  tickPreview();
  pollStatus();
  setStatus("就绪");
}

init();
