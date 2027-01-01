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
  following: false,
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

// The WebView journal only bridges the debounce / crash window. Durable
// drafts live next to the EXE and are keyed by profile name, never its path.
const journalKey = "lumasync.drafts.v3.pending";
let draftFile = { profiles: Object.create(null), deferred: [], todo: null };
let draftTask = Promise.resolve(true), draftTimer, draftPending = false, draftVersion = 0;
let draftError = "", unreadableDrafts = false;

async function readDraftFile() {
  let disk;
  try { disk = await invoke("read_drafts"); }
  catch (err) {
    unreadableDrafts = true;
    draftError = "无法读取草稿，已保留原文件。请检查 editor_drafts.json 后重试 · " + (err?.message || err);
  }
  let pending;
  try { pending = JSON.parse(localStorage.getItem(journalKey)); } catch (_) {}
  const source = pending || disk || {};
  draftFile.profiles = Object.assign(Object.create(null), source.profiles);
  draftFile.deferred = source.deferred || [];
  draftFile.todo = source.todo || null;
  const migrated = [];
  try {
    // Earlier builds had a separate WebView folder per installation, with
    // absolute paths embedded in the storage keys. Read them once on upgrade.
    for (const key of Object.keys(localStorage)) {
      try {
        if (key.startsWith("lumasync.draft.v2:") || key === "lumasync.editorDraft.v1") {
          const value = JSON.parse(localStorage.getItem(key));
          const stem = key === "lumasync.editorDraft.v1" ? value.stem :
            JSON.parse(key.slice("lumasync.draft.v2:".length))[1];
          if (!stem || !Array.isArray(value?.profile?.pages)) continue;
          const draft = {profile:value.profile, index:value.index || 0};
          if (!draftFile.profiles[stem]) draftFile.profiles[stem] = draft;
          else if (JSON.stringify(draftFile.profiles[stem].profile) !== JSON.stringify(draft.profile)) {
            draftFile.deferred.push({stem, ...draft});
          }
        } else if (key.startsWith("lumasync.deferred.v1:")) {
          const old = JSON.parse(localStorage.getItem(key));
          if (!Array.isArray(old)) continue;
          draftFile.deferred.push(...old);
        } else if (key.startsWith("lumasync.todoDraft.v1:") && !draftFile.todo) {
          draftFile.todo = JSON.parse(localStorage.getItem(key));
        } else continue;
        migrated.push(key);
      } catch (_) { /* Leave unreadable legacy entries intact. */ }
    }
  } catch (_) { /* Disk storage still works if the journal is unavailable. */ }
  deferred = draftFile.deferred;
  todoDraft = draftFile.todo;
  if (migrated.length || pending) {
    markDrafts();
    if (await flushDrafts()) {
      try { for (const key of migrated) localStorage.removeItem(key); } catch (_) {}
    }
  }
}

async function retryDraftRead() {
  try {
    const disk = await invoke("read_drafts");
    if (disk?.todo || disk?.deferred?.length || Object.keys(disk?.profiles || {}).length) {
      draftError = "原草稿已恢复。请先将 editor_drafts.json 另存一份并移出数据目录，再重试。";
    } else {
      unreadableDrafts = false;
      draftError = "";
      if (draftPending) await flushDrafts();
    }
  } catch (err) {
    draftError = "仍无法读取原草稿 · " + (err?.message || err);
  }
  paintSave();
}

function markDrafts() {
  draftFile.deferred = deferred;
  draftFile.todo = todoDraft;
  if (unreadableDrafts && !todoDraft && !deferred.length && !Object.keys(draftFile.profiles).length) {
    // A successfully saved edit no longer needs a recovery file. Never
    // overwrite unreadable data or trap a clean editor in the exit guard.
    draftPending = false;
    try { localStorage.removeItem(journalKey); } catch (_) {}
    syncDirty();
    return;
  }
  draftPending = true;
  ++draftVersion;
  try { localStorage.setItem(journalKey, JSON.stringify(draftFile)); } catch (_) {}
  clearTimeout(draftTimer);
  draftTimer = setTimeout(flushDrafts, state.dirty || todoDraft ? 250 : 0);
  syncDirty();
}

function flushDrafts() {
  clearTimeout(draftTimer);
  if (unreadableDrafts) return Promise.resolve(false);
  if (!draftPending) return draftTask;
  const version = draftVersion;
  draftTask = draftTask.then(async () => {
    if (!draftPending || version !== draftVersion) return !draftPending;
    try {
      await invoke("store_drafts", {drafts: draftFile});
      if (version !== draftVersion) return false;
      draftPending = false;
      draftError = "";
      try { localStorage.removeItem(journalKey); } catch (_) {}
      return true;
    } catch (err) {
      draftError = "本机草稿未写入 · " + (err?.message || err);
      return false;
    } finally { syncDirty(); paintSave(); }
  });
  return draftTask;
}

let profileBusy = false;
let savedProfile, saving = false, liveChanged = false;
let brightnessEdited = false, sliding = false;
let liveError = "";
let saveTimer, liveTimer, editTimer;
let saveQueue = Promise.resolve(), dirtySignal = Promise.resolve();
const undoStack = [];
let lastInput, lastInputTime = 0;

let profileSave = { kind: "saved" }, signalledDirty = false;
let todoDraft = null, todoWrite = null, todoError = "", todoItems, todoUndo, todoView;


function showSave(kind, error = "") {
  profileSave = { kind, error };
  paintSave();
}

function paintSave() {
  const error = [profileSave.error, todoError, draftError].filter(Boolean).join(" · ");
  const invalid = document.querySelector('.inspector input[aria-invalid="true"]');
  const kind = error ? "failed" : todoWrite ? "saving" :
    (todoDraft || invalid) && profileSave.kind === "saved" ? "pending" : profileSave.kind;
  const label = $("saveState");
  label.dataset.state = kind;
  const waiting = kind === "pending" && todoDraft && !state.dirty;
  label.textContent = invalid && kind === "pending" ? "数值待确认" : waiting ? "待办待确认" :
    { saved: "已保存", pending: "等待保存", saving: "保存中…", failed: "保存失败" }[kind];
  label.title = error || (todoDraft ? "Ctrl+S 确认待办并保存方案" : "方案自动保存 · Ctrl+S 立即保存");
  $("retryBtn").classList.toggle("hidden", !error);
  $("saveFailure").classList.toggle("hidden", !error);
  $("saveCopyBtn").classList.toggle("hidden", !profileSave.error);
  $("saveError").textContent = error;
}

function syncDirty() {
  const dirty = !!(state.dirty || todoWrite || todoDraft || draftPending || exporting);
  if (dirty === signalledDirty) return;
  signalledDirty = dirty;
  dirtySignal = dirtySignal.then(() => invoke("set_editor_dirty", { dirty }))
    .catch((err) => { signalledDirty = !dirty; setStatus("无法更新编辑状态 · " + err, true); });
}

function setDirty(dirty) {
  state.dirty = dirty;
  if (dirty) {
    draftFile.profiles[state.profileStem] = { profile: state.profile, index: state.selectedIdx };
  } else {
    delete draftFile.profiles[state.profileStem];
  }
  markDrafts();
}

// Both IPC calls update the runtime profile. Serialize them with profile switches
// and take a value snapshot at send time, never replacing a newer editor value.
function enqueueWrite(operation) {
  const task = saveQueue.then(operation);
  saveQueue = task.catch(() => {});
  return task;
}

function flushSave() {
  clearTimeout(saveTimer);
  clearTimeout(liveTimer);
  return enqueueWrite(async () => {
    if (!state.dirty) return true;
    const current = state.profileStem;
    const snapshot = JSON.stringify(state.profile);
    saving = true;
    showSave("saving");
    try {
      if (snapshot !== savedProfile) {
        await invoke("profile_command", { current, action: "save", target: "", profile: JSON.parse(snapshot),
          updateBrightness: brightnessEdited });
        savedProfile = snapshot;
      } else if (liveChanged || brightnessEdited) {
        // Undo after a live update must restore the running profile as well.
        await invoke("update_profile_live", { current, profile: JSON.parse(snapshot), updateBrightness: brightnessEdited });
      }
      liveChanged = false;
      const newer = snapshot !== JSON.stringify(state.profile);
      setDirty(newer);
      showSave(newer ? "pending" : "saved");
      if (!newer) {
        lastInput = null;
        if (brightnessEdited) state.status.runtime_brightness = state.profile.brightness;
        brightnessEdited = false;
        if (liveError && $("statusMsg").textContent === liveError) setStatus("方案已保存");
        liveError = "";
      }
      return !newer;
    } catch (err) {
      setDirty(true);
      showSave("failed", "修改仍保留在编辑器中。可以重试或另存副本。 " + (err?.message || err));
      return false;
    } finally {
      saving = false;
    }
  });
}

function rememberEdit(before, input) {
  const now = performance.now();
  if (!input || lastInput !== input || now - lastInputTime > 1000) {
    undoStack.push(before);
    if (undoStack.length > 30) undoStack.shift();
  }
  lastInput = input;
  lastInputTime = now;
  $("undoBtn").disabled = false;
}

function snapshotEdit() {
  return { profile: JSON.stringify(state.profile), index: state.selectedIdx };
}

function scheduleEdit(before, input = null, delay = 300) {
  updateRunButton();
  const value = JSON.stringify(state.profile);
  if (before?.profile === value && input !== $("brightnessSlider")) return;
  if (before && before.profile !== value) rememberEdit(before, input);
  clearTimeout(liveTimer);
  clearTimeout(saveTimer);
  const dirty = saving || liveChanged || brightnessEdited || value !== savedProfile;
  setDirty(dirty);
  showSave(dirty ? "pending" : "saved");
  if (!dirty) return;
  liveTimer = setTimeout(() => enqueueWrite(async () => {
    if (!state.dirty || value !== JSON.stringify(state.profile)) return;
    liveChanged = true;
    try {
      await invoke("update_profile_live", { current: state.profileStem, profile: JSON.parse(value),
        updateBrightness: brightnessEdited });
    } catch (err) {
      liveError = "轮播更新失败，将在保存时重试 · " + (err?.message || err);
      setStatus(liveError, true);
    }
  }), delay);
  saveTimer = setTimeout(flushSave, 800);
}

function captureEdit(event) {
  if (!currentPage() || profileBusy || event?.isComposing) return;
  const before = snapshotEdit();
  collectInspectorIntoCurrent();
  if (event?.target.type === "number") {
    const el = event.target;
    el.setAttribute("aria-invalid", String(!el.value || !el.validity.valid));
    paintSave();
  }
  if (before.profile === JSON.stringify(state.profile)) return;
  scheduleEdit(before, event?.target);
  if (state.following) setPreviewMode(false);
  clearTimeout(editTimer);
  clearTimeout(state.previewTimer);
  ++previewRequest;
  editTimer = setTimeout(() => {
    renderPlaylist();
    refreshThumbnails();
    tickPreview();
  }, 300);
}

function renderEditor() {
  clearTimeout(editTimer);
  $("brightnessSlider").value = brightnessEdited ? state.profile.brightness :
    state.status.runtime_brightness ?? state.profile.brightness ?? 100;
  applyBrightnessPreviewFilter();
  renderPlaylist();
  renderInspector();
  refreshThumbnails();
  tickPreview();
}

function liveStructure(before, message) {
  scheduleEdit(before, null, 0);
  setPreviewMode(false);
  renderEditor();
  setStatus(message);
}

function undoEdit() {
  if (profileBusy || !undoStack.length) return;
  const previous = undoStack.pop();
  lastInput = null;
  const oldBrightness = state.profile.brightness;
  state.profile = JSON.parse(previous.profile);
  brightnessEdited ||= oldBrightness !== state.profile.brightness;
  state.selectedIdx = previous.index;
  $("undoBtn").disabled = !undoStack.length;
  liveStructure(null, "已撤销上一次方案编辑");
}

function choose(title, message, accept, discard = "", danger = false) {
  const dialog = $("choiceDialog");
  if (dialog.open) return Promise.resolve("cancel");
  $("choiceTitle").textContent = title;
  $("choiceText").textContent = message;
  $("choiceDiscard").textContent = discard;
  $("choiceDiscard").classList.toggle("hidden", !discard);
  $("choiceAccept").textContent = accept;
  $("choiceAccept").className = "btn " + (danger ? "btn-danger" : "btn-accent");
  dialog.returnValue = "cancel";
  return new Promise((resolve) => {
    dialog.addEventListener("close", () => resolve(dialog.returnValue || "cancel"), { once: true });
    dialog.showModal();
  });
}

// A deferred draft survives new edits, renames and even deletion of its source.
// Recover into a copy so a later save cannot be rolled back accidentally.
let exporting = false;
let deferred = [];

function drawDeferred() {
  $("deferredBtn").classList.toggle("hidden", !deferred.length);
  $("deferredBtn").textContent = "暂存草稿 (" + deferred.length + ")";
}

function storeDeferred(next) {
  deferred = next;
  markDrafts();
  drawDeferred();
}

async function reviewDeferred() {
  const draft = deferred[0];
  if (!draft || profileBusy) return;
  const name = draft.stem.slice(0, 135) + "_恢复";
  let target = name;
  const existing = new Set(state.profiles.map(stem => stem.toLowerCase()));
  for (let i = 2; existing.has(target.toLowerCase()); ++i) target = name + i;
  const answer = await choose("暂存草稿", "「" + draft.stem + "」的草稿将恢复为「" +
    target + "」，原方案保持不变。" + (deferred.length > 1 ? "取消后再次打开可查看下一份。" : ""),
    "恢复为副本", "放弃草稿");
  if (answer === "cancel" && deferred.length > 1) {
    deferred.push(deferred.shift());
    return;
  }
  if (answer === "discard" || (answer === "accept" && await profileCommand("copy", target, draft.profile))) {
    try { storeDeferred(deferred.filter(item => item !== draft)); }
    catch (err) { setStatus("未能移除已处理的草稿 · " + err, true); }
  }
}

async function restoreDraft(liveDraft = null) {
  let draft = draftFile.profiles[state.profileStem];
  if (!draft && liveDraft) draft = { profile: liveDraft, index: 0 };
  if (!Array.isArray(draft?.profile?.pages)) return;
  if (JSON.stringify(draft.profile) === savedProfile) {
    setDirty(false);
    return;
  }
  const answer = await choose("恢复上次编辑？", "方案「" + state.profileStem +
    "」有未保存的内容。恢复后会自动保存，可以撤销。取消后可在顶部「暂存草稿」中恢复为副本。", "恢复并保存", "放弃草稿");
  if (answer === "accept") {
    const before = snapshotEdit();
    brightnessEdited = draft.profile.brightness !== state.profile.brightness;
    state.profile = draft.profile;
    state.selectedIdx = Math.max(0, Math.min(draft.index || 0, state.profile.pages.length - 1));
    state.following = false;
    scheduleEdit(before);
  } else {
    if (answer !== "discard") {
      storeDeferred([...deferred, { stem: state.profileStem, profile: draft.profile }]);
    }
    if (state.dirty) {
      await invoke("update_profile_live", { current: state.profileStem, profile: state.profile, updateBrightness: false });
    }
    setDirty(false);
  }
}

async function profileCommand(action, target = "", copy = state.profile) {
  if (profileBusy) return false;
  profileBusy = true;
  const shell = document.querySelector(".app-shell");
  shell.inert = true;
  $("profileSubmit").disabled = true;
  try {
    // Saving a copy is also the escape hatch for a read-only original.
    // Restoring a deferred draft copies different content. It cannot rescue
    // unsaved changes to the currently open profile.
    const savingCopy = action === "copy" && copy === state.profile;
    if (savingCopy && profileSave.error) {
      clearTimeout(saveTimer);
      clearTimeout(liveTimer);
      await saveQueue;
    } else if (!await flushSave() && !savingCopy) {
      throw Error("当前方案保存失败，请重试或另存副本");
    }
    const data = await invoke("profile_command", {
      current: state.profileStem, action, target,
      profile: action === "copy" ? copy : null,
    });
    if (state.dirty) setDirty(false);
    state.profile = data.profile;
    brightnessEdited = false;
    if (action !== "rename") state.status.runtime_brightness = state.profile.brightness;
    savedProfile = JSON.stringify(state.profile);
    liveChanged = false;
    state.profiles = data.profiles;
    state.profileStem = state.settings.last_profile = data.profile_stem;
    if (action === "load" || action === "delete") state.selectedIdx = 0;
    state.selectedIdx = Math.max(0, Math.min(state.selectedIdx, state.profile.pages.length - 1));
    undoStack.length = 0;
    lastInput = null;
    $("undoBtn").disabled = true;
    showSave("saved");
    await restoreDraft();
    renderTopControls();
    renderEditor();
    pollStatus();
    const label = { load: "已切换方案", copy: "已另存副本并切换", rename: "已重命名", delete: "已移入回收目录，当前方案" };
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

function manageProfiles() {
  $("profileCurrent").textContent = "当前方案 · " + state.profileStem;
  $("profileDialog").showModal();
  profileMode("copy");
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
  $("profileHint").textContent = copy ? "复制当前编辑内容并切换到新方案。" :
    del ? (last ? "至少需要保留一个方案。" : "此方案将移入 profiles/.trash，并切换到另一个可用方案。") :
    "名称会同步更新为文件名，无需输入 .json。";
  $("profileSubmit").textContent = copy ? "创建并切换" : del ? "删除方案" : "确认重命名";
  $("profileSubmit").disabled = del && last;
  $("profileSubmit").className = "btn " + (del ? "btn-danger" : "btn-accent");
  if (!del) {
    $("profileName").focus();
    $("profileName").select();
  }
}

function wireProfiles() {
  $("undoBtn").onclick = undoEdit;
  $("retryBtn").onclick = () => {
    if (profileSave.error) flushSave();
    if (todoError) commitTodo();
    if (unreadableDrafts) retryDraftRead();
    else if (draftError) flushDrafts();
  };
  $("deferredBtn").onclick = reviewDeferred;
  $("saveCopyBtn").onclick = manageProfiles;
  $("profileSelect").onchange = (event) => {
    const target = event.target.value;
    event.target.value = state.profileStem;
    if (target === ":manage:") manageProfiles();
    else if (target !== state.profileStem) profileCommand("load", target);
  };
  document.querySelectorAll("#profileActions [data-action]").forEach((b) => {
    b.onclick = () => profileMode(b.dataset.action);
  });
  $("profileForm").onsubmit = async (event) => {
    event.preventDefault();
    const mode = event.currentTarget.dataset.mode;
    const name = $("profileName").value.trim();
    if (mode === "delete") {
      if (await choose("删除方案？", "确认移除「" + state.profileStem + "」？",
        "移入回收目录", "", true) !== "accept") return;
    }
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
  const schema = state.schemas.find(s => s.type_id === typeId);
  // A tray process can span New Year. Only the default changes, never a saved date.
  if (typeId === "countdown") {
    const field = schema?.fields.find(f => f.key === "target");
    if (field) field.default = (new Date().getFullYear() + 1) + "-01-01 00:00";
  }
  return schema || null;
}

function currentPage() {
  return state.profile.pages[state.selectedIdx] || null;
}

function renderTopControls() {
  const sel = $("profileSelect");
  sel.innerHTML = "";
  if (!state.profiles.includes(state.profileStem)) state.profiles.unshift(state.profileStem);
  for (const stem of state.profiles) {
    const opt = document.createElement("option");
    opt.value = stem;
    opt.textContent = stem;
    if (stem === state.profileStem) opt.selected = true;
    sel.appendChild(opt);
  }

  sel.add(new Option("管理方案…", ":manage:"));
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

function externalPath(value) {
  return /^(?:[a-z]:|[\\/]|\.\.(?:[\\/]|$))/i.test(value.trim());
}

async function chooseMedia(title, folder = false, collect = true) {
  try {
    const path = await invoke(folder ? "pick_folder" : "pick_file", { title });
    if (!path || !collect || !state.portable || !externalPath(path)) return path;
    if (folder) {
      const action = await choose("将相册带到便携版？",
        "复制本层的图片到 data/media。之后播放副本，原目录的新照片不会自动加入。也可以保留链接，换电脑后重新指定位置。",
        "复制图片", "只链接原目录");
      if (action === "cancel") return null;
      if (action === "discard") return path;
    }
    setStatus("正在复制素材到便携目录…");
    const relative = await invoke("collect_media", { path, folder });
    setStatus("已复制到 " + relative);
    return relative;
  } catch (err) {
    const reason = "无法添加素材 · " + (err?.message || err);
    if ($("settingsModal").open) $("settingsError").textContent = reason;
    else setStatus(reason, true);
    return null;
  }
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
    btn.dataset.theme = t.id;
    btn.setAttribute("aria-pressed", String(state.settings.theme === t.id));
    btn.onclick = async () => {
      if (t.id === "wallpaper" && !state.settings.wallpaper_path) {
        const picked = await chooseMedia("选择壁纸图片");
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
    btn.setAttribute("aria-pressed", String(btn.dataset.font === state.settings.clock_font));
  });
}

function renderAutostart() {
  const st = state.autostart || {};
  $("autostartToggle").checked = !!st.enabled && !st.can_rebind && (!st.other_install || st.matches_current);
  $("autostartToggle").disabled = !!(st.other_install || st.can_rebind);
  $("rebindStartupBtn").classList.toggle("hidden", !st.can_rebind);
  const badge = $("autostartBadge");
  badge.className = "pill-state";
  badge.title = "";
  if (st.other_install) {
    badge.textContent = st.error ? "读取受限" : "其他版本";
    badge.title = st.error || "启动项由另一份程序管理。修改本页偏好不会更改它。";
    if (st.error) badge.classList.add("warn");
  } else if (st.can_rebind) {
    badge.textContent = "原路径失效";
    badge.title = "启动项指向旧位置，可重新绑定到当前程序。";
    badge.classList.add("warn");
  } else if (st.disabled_by_windows) {
    badge.textContent = "系统已禁用";
    badge.title = "请在任务管理器 → 启动应用中启用 Lumasync Studio";
    badge.classList.add("warn");
  } else if (st.enabled && !st.matches_current) {
    badge.textContent = "需检查";
    badge.title = "启动路径或参数不匹配，关闭后重新开启可修复";
    badge.classList.add("warn");
  } else if (st.error) {
    badge.textContent = "受限";
    badge.title = st.error;
    badge.classList.add("warn");
  } else {
    badge.textContent = "";
    badge.classList.add("hidden");
  }
  $("settingsWarning").classList.toggle("hidden", !badge.classList.contains("warn"));
  $("autostartHint").textContent = badge.title || "开关立即生效";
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
    row(state.portable ? "便携数据" : "本机数据", state.root);
    row("内容程序", state.schemas.length + " 个");
    row("小屏输出", "428×140 · RGB565 · 2× 渲染" + (st.running ? " · " + st.chunks + " 块" : ""));
    row("小屏串口", port, st.connected ? "ok" : st.reconnecting ? "warn" : "");
    row("播放状态", !st.running ? "已停止" : st.blanked ? frameLabel(st) : st.reconnecting ? "等待连接" :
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
    card.dataset.pageId = pg.id;
    card.tabIndex = 0;
    card.setAttribute("role", "button");
    card.setAttribute("aria-pressed", String(i === state.selectedIdx));
    card.setAttribute(
      "aria-label",
      `第 ${i + 1} 页，${pg.name}，${Number(pg.duration)} 秒。回车选择，Ctrl+Shift+上/下调整顺序`,
    );

    card.innerHTML = `
      <div class="page-thumb"><img id="thumb-${i}" alt="" /></div>
      <div class="page-card-row">
        <span class="page-idx">${String(i + 1).padStart(2, "0")}</span>
        <span class="page-card-title">${pg.enabled === false ? "⏸ " : ""}${escapeHtml(pg.name)}</span>
        <span class="playing-mark" hidden>播放中</span>
        <span class="page-dur">${Number(pg.duration)}s</span>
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
  updatePlayingMarkers();
}

function selectPage(index) {
  clearTimeout(editTimer);
  state.selectedIdx = index;
  setPreviewMode(false);
  renderPlaylist();
  $("playlistContainer").querySelector(`[data-index="${index}"]`)?.focus();
  renderInspector();
  refreshThumbnails();
  tickPreview();
}

async function movePage(from, to) {
  if (from < 0 || to < 0 || from >= state.profile.pages.length || to >= state.profile.pages.length || from === to) return;
  const before = snapshotEdit();
  const [moved] = state.profile.pages.splice(from, 1);
  state.profile.pages.splice(to, 0, moved);
  state.selectedIdx = to;
  liveStructure(before, "已调整播放顺序");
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

const aiProviders = [
  { id: "codex", name: "Codex", help: "在 Codex 设置的 Hooks 中审核并信任，再开启新会话。" },
  { id: "gemini", name: "Gemini CLI", help: "重新启动 Gemini CLI 后，在新会话中检查事件。" },
  { id: "antigravity", name: "Antigravity", help: "在 Antigravity 的 Hooks 中核对接入，必要时重启应用。" },
];
const aiLabels = {
  configured: "已配置", moved: "原路径失效", partial: "配置不完整", off: "未接入", disabled: "Hooks 已停用",
  hooks_disabled: "Hooks 已停用", other_install: "已由另一份程序接入", custom: "自定义接入",
};
const aiHints = {
  moved: "原程序已移走。确认后仅更新本程序生成的 Hooks。",
  disabled: "先在 Gemini 中启用 Hooks。", hooks_disabled: "先在 Gemini 中启用 Hooks。",
  other_install: "配置指向另一份 Lumasync Studio。请在原程序中管理，以免重复接入。",
  partial: "部分事件缺失。修复只补齐本程序缺少的事件。",
  custom: "接入包含自定义配置，请在原工具中管理，以免覆盖其他操作。",
};
let aiActivityError = false;

function drawAi() {
  const summary = $("aiSummary");
  if (summary) {
    const ready = aiProviders.filter((p) => !p.error && p.config === "configured").length;
    const issues = aiProviders.filter((p) => p.error || aiHints[p.config]).length;
    const events = aiProviders.filter((p) => p.lastSeen);
    const detail = aiActivityError ? "无法读取事件记录" : events.length ?
      `已收到 ${events.length} 个来源的事件` : "尚未收到事件";
    summary.title = events.map((p) => p.name).join("、");
    summary.textContent = aiProviders.some(p => !p.config && !p.error) ? "正在检查…" :
      `已配置 ${ready} 个${issues ? " · " + issues + " 个需检查" : ""} · ${detail}`;
    summary.classList.toggle("warn", !!issues);
  }
  if (!$("aiDialog").open) return;
  $("checkAiBtn").disabled = aiProviders.some((p) => p.busy);
  for (const p of aiProviders) {
    let row = $("ai-" + p.id);
    if (!row) {
      row = document.createElement("section");
      row.className = "ai-source";
      row.id = "ai-" + p.id;
      row.dataset.provider = p.id;
      row.innerHTML = '<header><strong></strong><span class="ai-config"></span><div class="ai-actions"></div></header><p class="ai-activity"></p><p class="ai-hint"></p>';
      row.querySelector("strong").textContent = p.name;
      $("aiRows").append(row);
    }
    const badge = row.querySelector(".ai-config");
    badge.dataset.config = p.error ? "error" : p.config || "";
    badge.textContent = p.busy ? "检查中…" : p.error ? (p.config ? "操作失败" : "无法读取") : aiLabels[p.config] || "尚未检查";
    const activity = row.querySelector(".ai-activity");
    activity.textContent = aiActivityError ? "无法读取事件记录" : p.lastSeen ?
      "最近收到事件 · " + new Date(p.lastSeen).toLocaleString() : "本次运行尚未收到事件";
    const hint = row.querySelector(".ai-hint");
    hint.classList.toggle("form-error", !!p.error);
    hint.textContent = p.error || aiHints[p.config] || (p.config === "configured" ? p.help : "");
    const actions = row.querySelector(".ai-actions");
    const key = [p.config, !!p.error, !!p.busy].join("/");
    if (actions.dataset.key === key) continue;
    actions.dataset.key = key;
    actions.replaceChildren();
    const button = (text, enable) => {
      const el = document.createElement("button");
      el.className = "btn " + (enable ? "btn-subtle" : "btn-ghost");
      el.textContent = text;
      el.setAttribute("aria-label", text + p.name);
      el.disabled = !!p.busy;
      el.onclick = async () => {
        if (enable !== null) {
          const message = p.config === "moved" ? "将此工具的用户级 Hooks 改为当前程序路径，所有项目共用。其他接入保持不变。" :
            enable ? "将修改当前用户的全局 Hooks。所有项目都会发送工作状态和目录名。" :
            "仅移除本程序添加的 Hooks。已有会话可能需要重启后生效。";
          if (await choose(text + " " + p.name + "？", message, text, "", !enable) !== "accept") return;
        }
        await checkProvider(p, enable);
      };
      actions.append(el);
    };
    if (!p.error && p.config === "moved") button("重新绑定", true);
    else if (p.error || !p.config || ["other_install", "hooks_disabled", "custom"].includes(p.config)) button("重新检查", null);
    else {
      if (p.config === "off" || p.config === "partial") button(p.config === "off" ? "接入" : "修复", true);
      if (p.config !== "off") button("移除", false);
    }
  }
}

async function checkProvider(p, enable = null) {
  if (p.busy) return;
  p.busy = true;
  drawAi();
  try {
    const config = await invoke("ai_hooks", { provider: p.id, enable, rebind: !!enable && p.config === "moved" });
    if (!Object.hasOwn(aiLabels, config)) throw Error("无法识别接入状态");
    p.config = config;
    p.error = "";
  } catch (err) {
    if (enable === null) p.config = null;
    p.error = String(err?.message || err);
  } finally {
    p.busy = false;
    drawAi();
  }
}

async function checkAi() {
  for (const p of aiProviders) checkProvider(p);
  try {
    const events = await invoke("ai_sources");
    aiActivityError = false;
    for (const {provider, age_seconds} of events) {
      const p = aiProviders.find((p) => p.id === provider);
      if (p) p.lastSeen = Math.max(p.lastSeen || 0, Date.now() - age_seconds * 1000);
    }
  } catch (_) { aiActivityError = true; }
  drawAi();
}

function openAiManager() {
  $("aiDialog").showModal();
  checkAi();
}

// The checklist belongs to the whole installation. A panel can disappear while
// a save is in flight, so keep its draft and pending write outside the DOM.
function updateTodoDraft(draft) {
  todoDraft = draft;
  todoError = "";
  markDrafts();
  paintSave();
}

let loadingTodos;
async function loadTodos() {
  if (todoItems) return todoItems;
  loadingTodos ??= invoke("get_todos");
  try { return todoItems ??= await loadingTodos; }
  finally { loadingTodos = null; }
}

function writeTodos(next, undo = null, draft = null) {
  if (todoWrite) return todoWrite;
  todoWrite = (async () => {
    try {
      if (draft) {
        const items = await loadTodos();
        const title = draft.text.trim();
        if (!title) throw Error("请输入待办标题，或按 Esc 取消");
        const original = items.find(i => i.id === draft.id);
        // Stable IDs also make a retry safe after a successful IPC response was lost.
        if (original && original.title !== title && original.title !== draft.original) {
          throw Error("原待办已变化，请核对后再编辑");
        }
        next = original ? items.map(i => i === original ? {...i, title} : i) :
          [...items, {id:draft.id, title, done:false, pinned:false}];
      }
      await invoke("save_todos", {items:next});
      todoItems = next;
      todoUndo = undo;
      if (draft && todoDraft === draft) updateTodoDraft(null);
      refreshWork("todos");
      return true;
    } catch (err) {
      const message = "待办保存失败 · " + (err?.message || err);
      if (draft) todoError = message;
      else setStatus(message + "，已恢复原列表", true);
      return false;
    } finally {
      todoWrite = null;
      todoView?.draw();
      syncDirty();
      paintSave();
    }
  })();
  todoView?.lock();
  syncDirty();
  paintSave();
  return todoWrite;
}

async function commitTodo() {
  if (todoWrite && !await todoWrite) return false;
  return !todoDraft || writeTodos(null, null, todoDraft);
}

async function saveAll() {
  finishNumber(document.activeElement);
  const [profile, todo] = await Promise.all([flushSave(), commitTodo()]);
  return profile && todo;
}

async function renderWorkPanel(form, program) {
  const box = document.createElement("section");
  box.className = "field work-panel";
  form.append(box);
  box.oninput = box.oncompositionend = (e) => e.stopPropagation();
  try {
    if (program === "ai_status") {
      box.innerHTML = '<div class="ai-overview"><strong>AI 接入</strong><button class="btn btn-subtle" type="button">管理接入</button></div><p id="aiSummary" role="status">正在检查…</p>';
      box.querySelector("button").onclick = openAiManager;
      checkAi();
      return;
    }
    await loadTodos();
    if (!box.isConnected) return;
    let editing = todoDraft?.original ? todoDraft.id : null, dragging = null;
    box.innerHTML = '<div class="todo-entry"><input class="text-input" maxlength="120" placeholder="添加待办，回车确认" aria-label="待办标题"><button class="btn btn-subtle">添加</button></div><div class="todo-list"></div><details><summary></summary><div></div></details><button class="btn btn-ghost" hidden>撤销删除</button><small>所有方案共用 · 回车或 Ctrl+S 确认，Esc 取消</small>';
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
    input.value = todoDraft?.text ?? "";
    if (editing) submit.textContent = "确认";
    input.oninput = () => {
      const original = todoItems.find(i => i.id === editing)?.title;
      const text = input.value;
      updateTodoDraft(text === (original ?? "") ? null : {
        id: editing || todoDraft?.id || crypto.randomUUID(), original, text,
      });
    };
    submit.onclick = async () => {
      if (await commitTodo() && !todoDraft) reset();
      if (input.isConnected) input.focus();
    };
    input.onkeydown = e => {
      if (e.isComposing) return;
      if (e.key === "Enter") { e.preventDefault(); submit.click(); }
      if (e.key === "Escape") { updateTodoDraft(null); reset(); }
    };
    restore.onclick = () => todoUndo && writeTodos(todoUndo);
    function requireConfirmed() {
      if (!todoDraft) return true;
      input.focus();
      setStatus("请先按回车确认待办，或按 Esc 取消", true);
      return false;
    }
    function draw() {
      list.replaceChildren();
      history.replaceChildren();
      box.inert = !!todoWrite;
      if (!todoDraft) reset();
      restore.hidden = !todoUndo;
      const items = todoItems;
      for (const item of [...items].sort((a,b) => Number(b.pinned)-Number(a.pinned))) {
        const row = document.createElement("div");
        row.className = "todo-row";
        row.innerHTML = '<input type="checkbox" aria-label="完成"><button class="todo-title"></button><button class="todo-pin"></button><button title="删除" aria-label="删除">×</button>';
        const [check, title, pin, del] = row.children;
        const toggle = key => writeTodos(items.map(i => i === item ? {...i,[key]:!i[key]} : i));
        check.checked = item.done;
        check.onchange = () => toggle("done");
        title.textContent = item.title;
        title.title = item.title + " · 点击编辑，拖动排序";
        title.onclick = () => {
          if (!requireConfirmed()) return;
          editing = item.id;
          input.value = item.title;
          submit.textContent = "确认";
          input.select();
        };
        pin.textContent = item.pinned ? "★" : "☆";
        pin.title = item.pinned ? "取消置顶" : "置顶";
        pin.hidden = item.done;
        pin.onclick = () => toggle("pinned");
        del.onclick = () => requireConfirmed() && writeTodos(items.filter(i => i !== item), items);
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
          writeTodos(next);
        };
        (item.done ? history : list).append(row);
      }
      details.hidden = !history.childElementCount;
      details.querySelector("summary").textContent = "已完成 (" + history.childElementCount + ")";
    }
    todoView = { draw, lock: () => { box.inert = true; } };
    draw();
  } catch (err) { box.textContent = String(err); }
}

function renderInspector() {
  todoView = null;
  const pg = currentPage();
  const form = $("inspectorForm");
  form.innerHTML = "";
  $("pageDurationInput").removeAttribute("aria-invalid");
  paintSave();
  originalSettings = { ...pg?.settings };
  $("deletePageBtn").disabled = state.profile.pages.length <= 1;
  document.querySelector(".inspector-meta").classList.toggle("hidden", !pg);
  $("clockOptions").classList.toggle("hidden", pg?.program !== "clock_weather");
  if (!pg) {
    $("inspectorDesc").textContent = "请点击左侧「＋ 添加内容」";
    $("focusBar").classList.add("hidden");
    return;
  }
  const schema = schemaFor(pg.program);
  $("inspectorDesc").textContent = "编辑第 " + (state.selectedIdx + 1) + " 页 · " +
    (schema ? schema.name : "未找到该内容程序的定义");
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
        const picked = await chooseMedia(f.label, false, pg.program === "gallery");
        if (picked && txt.isConnected) {
          txt.value = picked;
          captureEdit();
        }
      };
      const bd = document.createElement("button");
      bd.className = "btn btn-subtle";
      bd.textContent = "目录";
      bd.onclick = async () => {
        const picked = await chooseMedia(f.label, true, pg.program === "gallery");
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

    const control = fieldEl.querySelector("[data-key]");
    if (control) control.setAttribute("aria-label", f.label);
    if (control?.type === "number") {
      if (Number.isFinite(f.min)) control.min = f.min;
      if (Number.isFinite(f.max)) control.max = f.max;
      control.step = f.type === "int" ? "1" : "any";
      control.title = [f.min, f.max].filter(Number.isFinite).join(" – ");
    }
    fieldEl.querySelector(".color-picker")?.setAttribute("aria-label", "选择" + f.label);
    if (f.help) {
      const small = document.createElement("small");
      small.textContent = f.help;
      fieldEl.appendChild(small);
    }
    form.appendChild(fieldEl);
  }
}

function boundedValue(el, integer = false) {
  let n = el.valueAsNumber;
  if (integer) n = Math.round(n);
  if (el.min !== "") n = Math.max(Number(el.min), n);
  if (el.max !== "") n = Math.min(Number(el.max), n);
  return n;
}

function finishNumber(el) {
  const page = currentPage();
  if (!page || el?.type !== "number" || !el.closest(".inspector")) return;
  const field = schemaFor(page.program)?.fields.find(f => f.key === el.dataset.key);
  const saved = el === $("pageDurationInput") ? page.duration : page.settings[el.dataset.key] ?? field?.default;
  if (el.valueAsNumber !== saved) {
    el.value = saved ?? "";
    setStatus("已按允许的范围调整为 " + el.value);
  }
  el.removeAttribute("aria-invalid");
  paintSave();
}

function collectInspectorIntoCurrent() {
  const pg = currentPage();
  if (!pg) return;
  const schema = schemaFor(pg.program);
  pg.name = $("pageNameInput").value.trim() || pg.name;
  const duration = boundedValue($("pageDurationInput"));
  if (Number.isFinite(duration)) pg.duration = duration;
  pg.enabled = $("pageEnabledInput").checked;
  if (!pg.settings) pg.settings = {};

  if (schema) {
    // Keep omitted defaults implicit, including when an edit is reverted.
    for (const f of schema.fields) {
      const el = $("inspectorForm").querySelector(`[data-key="${f.key}"]`);
      if (!el || (el.type === "number" && !Number.isFinite(el.valueAsNumber))) continue;
      if (f.type === "bool") pg.settings[f.key] = !!el.checked;
      else if (el.type === "number") pg.settings[f.key] = boundedValue(el, f.type === "int");
      else pg.settings[f.key] = el.value;
      const implicit = pg.program === "ai_status" && f.key === "end_alerts" ? pg.settings.alerts ?? true : f.default;
      if (originalSettings && !(f.key in originalSettings) && pg.settings[f.key] === implicit) delete pg.settings[f.key];
    }
  }
}

function applyBrightnessPreviewFilter() {
  const v = Number($("brightnessSlider").value) || 0;
  $("brightnessValue").textContent = `${v}%`;
  $("brightnessSlider").style.setProperty("--level", v + "%");
  const level = state.following && showingFrame(state.status) && !sliding
    ? state.status.effective_brightness ?? v : v;
  const filter = 0.2 + 0.8 * (level / 100);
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
    // The edit preview supplies its own thumbnail. A live notification must
    // never replace the thumbnail of the selected editing target.
    if ((!state.following && i === state.selectedIdx) || (fresh && old.key === key)) return;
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
      if (index < 0 || (!state.following && index === state.selectedIdx) || thumbnailKey(state.profile.pages[index]) !== item.key || !urls[i]) {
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
let statusRequest = 0;
let followRevision = 0;

function showingFrame(st) {
  return !!(st.running && st.connected && !st.blanked && st.frame_revision);
}

function updatePlayingMarkers() {
  const st = state.status;
  const id = showingFrame(st) && !st.overlay ? st.displayed_page_id : null;
  for (const card of $("playlistContainer").children) {
    const playing = !!id && card.dataset.pageId === id;
    if (card.classList.contains("playing") === playing) continue;
    card.classList.toggle("playing", playing);
    if (playing) card.setAttribute("aria-current", "true");
    else card.removeAttribute("aria-current");
    card.querySelector(".playing-mark").hidden = !playing;
  }
}

function updateRunButton() {
  const empty = !state.status.running && !state.profile.pages.some(p => p.enabled);
  $("toggleRunBtn").disabled = !!state.status.unavailable || empty;
  $("toggleRunBtn").title = empty ? "请先启用至少一个轮播页面" : "";
  if (!state.status.running) $("toggleRunBtn").textContent = empty ? "请先启用页面" : "▶ 开始轮播";
}

function frameLabel(st) {
  if (st.unavailable) return "暂时无法读取小屏状态";
  if (!st.running) return "轮播已停止";
  if (!st.connected) return "等待小屏连接";
  if (st.blanked && st.no_pages) return "无启用页 · 已熄屏";
  if (st.blanked && st.waiting_content) return "等待可用内容 · 已熄屏";
  if (st.blanked) return st.brightness === 0 ? "亮度为零 · 已熄屏" : "护屏中 · 已熄屏";
  if (st.overlay) return "正在插播";
  if (!st.active_page_id && !st.frame_revision) return "没有参与轮播的页面";
  if (!showingFrame(st)) return "等待首帧";
  return st.displayed_page_name || "未命名页面";
}

function syncPreviewTitle() {
  const follow = state.following;
  const title = follow ? "轮播画面" : "正在编辑 · " + (currentPage()?.name || "空方案");
  if ($("previewTitle").textContent === title) return;
  for (const [button, active] of [[$("editPreviewBtn"), !follow], [$("followBtn"), follow]]) {
    button.classList.toggle("active", active);
    button.setAttribute("aria-pressed", String(active));
  }
  $("previewTitle").textContent = title;
  $("previewTitle").title = title;
  $("previewImg").alt = follow ? "小屏轮播画面" : "编辑预览";
}

function showPreviewEmpty(message) {
  $("previewImg").removeAttribute("src");
  $("previewEmpty").textContent = message;
  $("previewEmpty").classList.remove("hidden");
}

function setPreviewMode(follow) {
  if (state.following === follow) return;
  state.following = follow;
  followRevision = 0;
  previewRevision = previewUrl = null;
  ++previewRequest;
  clearTimeout(state.previewTimer);
  syncPreviewTitle();
  applyBrightnessPreviewFilter();
  const placeholder = !follow && thumbnails.get(currentPage()?.id)?.url;
  if (placeholder) {
    $("previewImg").src = placeholder;
    $("previewEmpty").classList.add("hidden");
  } else showPreviewEmpty(follow ? "等待读取轮播画面" : "正在生成预览");
}

function choosePreview(follow) {
  setPreviewMode(follow);
  tickPreview();
  refreshThumbnails();
  pollStatus();
}

document.addEventListener("visibilitychange", () => {
  clearTimeout(state.statusTimer);
  if (document.hidden) {
    ++statusRequest;
    if (state.dirty && !profileBusy) flushSave();
  } else {
    refreshThumbnails();
    pollStatus();
  }
  tickPreview();
});

async function tickPreview() {
  const request = ++previewRequest;
  clearTimeout(state.previewTimer);
  syncPreviewTitle();
  if (document.hidden || state.following) return;
  const pg = currentPage();
  if (!pg) {
    previewRevision = previewUrl = null;
    showPreviewEmpty("添加内容后即可预览");
    return;
  }
  try {
    const res = await invoke("get_preview_frame", { page: pg, revision: previewRevision });
    if (request !== previewRequest) return;
    if (res.data_url) {
      previewUrl = res.data_url;
      $("previewImg").src = previewUrl;
      $("previewEmpty").classList.add("hidden");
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
    if (request !== previewRequest) return;
    previewRevision = previewUrl = null;
    showPreviewEmpty("暂时无法生成预览，正在重试");
    state.previewTimer = setTimeout(tickPreview, 1000);
  }
}

async function pollStatus() {
  const request = ++statusRequest;
  clearTimeout(state.statusTimer);
  if (document.hidden) return;
  const follow = state.following;
  let delay = 1500;
  try {
    const { data_url, ...st } = await invoke("get_live_status", { revision: follow ? followRevision : null });
    if (request !== statusRequest) return;
    const old = state.status;
    state.status = st;
    if (!brightnessEdited && !sliding && !profileBusy && st.runtime_brightness != null &&
      Number($("brightnessSlider").value) !== st.runtime_brightness) {
      $("brightnessSlider").value = st.runtime_brightness;
      applyBrightnessPreviewFilter();
    }
    if (st.running) delay = follow ? (old.frame_revision !== st.frame_revision ? 120 : 400) : 650;
    if (follow && state.following) {
      if (!showingFrame(st)) {
        followRevision = 0;
        showPreviewEmpty(frameLabel(st));
      } else if (data_url) {
        followRevision = st.frame_revision;
        $("previewImg").src = data_url;
        $("previewEmpty").classList.add("hidden");
        const card = state.profile.pages.findIndex((p) => p.id === st.displayed_page_id);
        if (!st.overlay && card >= 0 && !state.dirty) {
          const img = $("thumb-" + card);
          if (img) img.src = data_url;
          const pg = state.profile.pages[card];
          thumbnails.set(pg.id, { key: thumbnailKey(pg), url: data_url, next: performance.now() + thumbnailInterval });
        }
      }
      if (old.effective_brightness !== st.effective_brightness) applyBrightnessPreviewFilter();
    }
    updatePlayingMarkers();
    $("followBtn").disabled = !st.running;
    $("followBtn").title = st.running ? "查看最近成功发送的画面" : "开始轮播后可跟随小屏";
    if (!st.running && state.following) {
      setPreviewMode(false);
      tickPreview();
    }
    const led = $("connLed");
    const bezelLed = $("bezelLed");
    const runBtn = $("toggleRunBtn");
    led.className = "status-led";
    bezelLed.classList.toggle("live", showingFrame(st));
    $("activeBroadcastLabel").textContent = "小屏 · " + frameLabel(st) +
      (showingFrame(st) && !st.overlay && st.locked ? "（已锁定）" : "") +
      (showingFrame(st) && st.effective_brightness < st.brightness ? " · 护屏降亮至 " + st.effective_brightness + "%" : "");
    $("activeBroadcastLabel").title = $("activeBroadcastLabel").textContent;

    updateRunButton();
    $("pageNav").classList.toggle("hidden", !st.running);
    for (const button of $("pageNav").children) button.disabled = st.no_pages || !st.active_page_id;
    $("pushOnceBtn").classList.toggle("hidden", !!st.running);
    $("pushPosterBtn").classList.toggle("hidden", !!st.running);
    $("testNotifyBtn").classList.toggle("hidden", !st.running);
    $("testNotifyBtn").disabled = !st.connected || !!st.blanked || !!st.no_pages;
    if (st.running) {
      runBtn.textContent = "■ 停止轮播";
      runBtn.classList.add("stop");
      if (st.blanked) {
        led.classList.add("cyan");
        $("connTitle").textContent = st.no_pages ? "无启用页" : st.waiting_content ? "等待内容" :
          st.brightness === 0 ? "亮度为零" : "护屏熄屏中";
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
    } else {
      runBtn.classList.remove("stop");
      if (st.error) {
        led.classList.add("err");
        $("connTitle").textContent = "待机 · 上次异常";
      } else {
        $("connTitle").textContent = "待机";
      }
      $("connSub").textContent = state.settings.port || "自动检测";
    }
    $("connSub").title = $("connSub").textContent;
    const lockBtn = $("lockPageBtn");
    lockBtn.classList.toggle("active", !!st.locked);
    lockBtn.textContent = st.locked ? "解锁页面" : "锁定页面";
    lockBtn.setAttribute("aria-pressed", String(!!st.locked));
  } catch (err) {
    if (request !== statusRequest) return;
    state.status = { ...state.status, connected: false, unavailable: true };
    $("connLed").className = "status-led warn";
    $("connTitle").textContent = "状态暂不可用";
    $("connSub").textContent = "正在重试";
    $("bezelLed").classList.remove("live");
    $("activeBroadcastLabel").textContent = frameLabel(state.status);
    $("toggleRunBtn").disabled = true;
    for (const button of $("pageNav").children) button.disabled = true;
    $("testNotifyBtn").disabled = true;
    updatePlayingMarkers();
    followRevision = 0;
    if (state.following) showPreviewEmpty(frameLabel(state.status));
  }
  refreshThumbnails(true);
  if (!document.hidden) state.statusTimer = setTimeout(pollStatus, delay);
}

async function saveSettingsSilent() {
  const res = await invoke("save_app_settings_cmd", { settings: state.settings });
  state.settings = res.settings;
  state.autostart = res.autostart;
  renderAutostart();
  const warnings = [];
  if (res.autostart_update_error) warnings.push("开机自启参数更新失败 · " + res.autostart_update_error);
  if (res.api_update_error || (res.settings.local_api_enabled && res.api_port !== res.settings.local_api_port)) {
    warnings.push("本地 API 未启动 · " + (res.api_update_error || "未监听指定端口") + "。请更换端口或重新保存。");
  }
  state.apiPort = res.api_port;
  return warnings.join(" ");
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
  $("addModal").showModal();
}

async function confirmAddProgram() {
  const s = schemaFor(state.catalogSelected?.type_id);
  if (!s) return;
  const settings = {};
  for (const f of s.fields) settings[f.key] = f.default;
  const before = snapshotEdit();
  state.profile.pages.push({
    id: `${s.type_id}_${Date.now()}`,
    name: s.name,
    program: s.type_id,
    duration: 8.0,
    enabled: true,
    settings,
  });
  state.selectedIdx = state.profile.pages.length - 1;
  $("addModal").close();
  liveStructure(before, `已添加内容程序 · ${s.name}`);
  $("playlistContainer").querySelector(".selected")?.scrollIntoView({ block: "nearest" });
}

function updateSettingsFields() {
  $("setLockAction").closest(".inline-fields").classList.toggle("hidden", !$("setLockDim").checked);
  $("setLockBright").closest("label").classList.toggle("hidden", $("setLockAction").value !== "dim");
  $("setIdleBright").closest("label").classList.toggle("hidden", Number($("setIdleMin").value) <= 0);
  $("setNightStart").closest(".inline-fields").classList.toggle("hidden", !$("setNightEnabled").checked);
  $("setApiPort").closest(".inline-fields").classList.toggle("hidden", !$("setApiEnabled").checked);
}

function validateSettings() {
  const fields = $("settingsModal").querySelectorAll('input[type="number"], #setNightStart, #setNightEnd');
  for (const el of fields) {
    const numeric = el.type === "number";
    const valid = numeric ? el.value !== "" && el.validity.valid :
      /^(?:[01]\d|2[0-3]):[0-5]\d$/.test(el.value.trim());
    if (valid) continue;
    if (el.closest(".hidden")) {
      const key = {setLockBright:"lock_brightness", setIdleBright:"idle_brightness",
        setNightStart:"night_start", setNightEnd:"night_end", setNightBright:"night_brightness",
        setApiPort:"local_api_port"}[el.id];
      el.value = state.settings[key] ?? (numeric ? el.id === "setApiPort" ? 18428 : 0 :
        el.id === "setNightStart" ? "23:00" : "07:00");
      continue;
    }
    $("settingsError").textContent = numeric
      ? "请填写 " + el.min + " 到 " + el.max + " 之间的整数"
      : "夜间时间请使用 24 小时制，例如 23:00";
    el.focus();
    return false;
  }
  $("settingsError").textContent = "";
  return true;
}

let settingsChanged = false;

async function exportPortable() {
  if (exporting || profileBusy) return;
  const result = $("exportResult");
  const report = (message, error = false) => {
    result.hidden = false;
    result.textContent = message;
    result.classList.toggle("err", error);
  };
  if (settingsChanged) {
    report("偏好有未保存的修改，请先点「保存并生效」，再导出。", true);
    return;
  }
  exporting = true;
  syncDirty();
  const dialog = $("settingsModal");
  dialog.inert = true;
  try {
    report("正在检查已保存的内容…");
    if (todoWrite && !await todoWrite) throw Error("待办仍在等待重试");
    if (!await flushSave()) throw Error("请先解决方案保存错误");
    if (!await flushDrafts()) throw Error(draftError || "请先解决草稿保存错误");
    report("请选择保存位置。写入后将自动校验文件。");
    const data = await invoke("export_portable");
    if (data) report(`已导出 ${data.profiles} 个方案、${data.images} 张素材 · ${data.path}`);
    else result.hidden = true;
  } catch (err) {
    report("未能导出 · " + (err?.message || err), true);
  } finally {
    dialog.inert = false;
    exporting = false;
    syncDirty();
  }
}

function openSettingsModal() {
  settingsChanged = false;
  $("dataHeading").textContent = state.portable ? "便携模式" : "本机数据";
  $("dataLocation").textContent = state.portable ? "数据保存在程序旁的 data 文件夹。请先退出程序，再复制整个文件夹。" : "将当前内容和程序一起打包，解压后即可使用。";
  $("dataLocation").title = state.root;
  $("exportResult").hidden = true;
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
  $("settingsError").textContent = s.local_api_enabled && state.apiPort !== s.local_api_port
    ? "本地 API 未启动，请检查端口后重新保存。" : "";
  updateSettingsFields();
  $("settingsModal").showModal();
  $("settingsModal").querySelector(".settings-body").scrollTop = 0;
}

async function handleAutostartToggle() {
  const desired = $("autostartToggle").checked;
  const previousEnabled = !!state.autostart.enabled;
  $("autostartToggle").disabled = true;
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
      $("autostartHint").textContent = "无法刷新开机自启状态 · " + (refreshErr?.message || refreshErr);
      return;
    }
    if (desired && err?.permission_denied && !state.autostart.enabled) {
      $("autostartErrText").textContent = err.message || "[WinError 5] 拒绝访问";
      $("autostartModal").showModal();
    } else {
      $("autostartHint").textContent = "开机自启设置失败 · " + (err?.message || err);
    }
  } finally {
    $("autostartToggle").disabled = !!(state.autostart.other_install || state.autostart.can_rebind);
  }
}

async function finishEditor(quit) {
  if (profileBusy || exporting || $("choiceDialog").open) return;
  if (quit && await choose("退出程序？", state.status.running ?
    "将保存方案并停止轮播。小屏保留最后一帧。" : "将保存方案并关闭编辑器和托盘菜单。", "退出程序", "", true) !== "accept") return;
  profileBusy = true;
  const shell = document.querySelector(".app-shell");
  shell.inert = true;
  try {
    if (todoWrite) await todoWrite;
    if (todoDraft) {
      const choice = await choose("待办尚未确认", "确认保存这条待办？“取消”会返回编辑器。",
        "保存待办", "放弃输入");
      if (choice === "cancel") return;
      if (choice === "discard") { updateTodoDraft(null); todoView?.draw(); }
      else if (!await commitTodo()) return;
    }
    if (!await flushSave()) {
      if (!quit) return;
      const hasDraft = await flushDrafts() && !!draftFile.profiles[state.profileStem];
      if (!hasDraft || await choose("方案保存失败", "当前修改已暂存到本机。下次打开此方案时可以恢复。",
        "保留草稿并退出", "", true) !== "accept") return;
    }
    if (draftPending && !await flushDrafts()) return;
    await dirtySignal;
    await invoke(quit ? "quit_studio" : "close_saved_editor");
  } catch (err) {
    setStatus("关闭失败 · " + (err?.message || err), true);
  } finally {
    profileBusy = false;
    shell.inert = false;
  }
}

function wireEvents() {
  $("exitBtn").onclick = () => finishEditor(true);
  $("playlistContainer").addEventListener("scrollend", () => refreshThumbnails());
  $("settingsModal").addEventListener("input", (event) => {
    if (event.target !== $("autostartToggle")) settingsChanged = true;
    updateSettingsFields();
  });
  $("settingsModal").addEventListener("cancel", e => { if (exporting) e.preventDefault(); });
  $("exportPortableBtn").onclick = exportPortable;
  $("rebindStartupBtn").onclick = async () => {
    if (!state.autostart.can_rebind) return;
    if (await choose("重新绑定开机自启？", "将当前用户的旧启动项改为这份程序。启动方式保持不变，移动程序后需再次绑定。",
      "重新绑定") !== "accept") return;
    $("rebindStartupBtn").disabled = true;
    try {
      state.autostart = await invoke("set_autostart", {enabled:true, method:"rebind"});
      renderAutostart();
    } catch (e) { $("autostartHint").textContent = e?.message || String(e); }
    finally { $("rebindStartupBtn").disabled = false; }
  };
  const connection = $("connection");
  document.addEventListener("pointerdown", (e) => {
    if (!connection.contains(e.target)) connection.open = false;
  });
  connection.ontoggle = () => { $("portResult").textContent = ""; };
  wireProfiles();
  $("diagnoseBtn").onclick = showDiagnostics;
  $("refreshDiag").onclick = showDiagnostics;
  const inspector = document.querySelector(".inspector");
  inspector.addEventListener("input", captureEdit);
  inspector.addEventListener("compositionend", captureEdit);
  inspector.addEventListener("focusout", e => finishNumber(e.target));
  inspector.addEventListener("change", ({ target }) => {
    if (!currentPage() || target.closest(".work-panel")) return;
    if (target === $("pageNameInput")) target.value = currentPage().name;
    finishNumber(target);
  });
  $("editPreviewBtn").onclick = () => choosePreview(false);
  $("followBtn").onclick = () => choosePreview(true);
  $("manageAiBtn").onclick = openAiManager;
  $("checkAiBtn").onclick = checkAi;
  window.__TAURI__.event?.listen("editor-quit-request", () => finishEditor(true));
  window.__TAURI__.event?.listen("editor-close-request", () => finishEditor(false));
  window.__TAURI__.event?.listen("ai-update", ({ payload }) => {
    const source = aiProviders.find((p) => p.id === payload.provider);
    if (source) {
      source.lastSeen = Date.now();
      aiActivityError = false;
      drawAi();
    }
    if (payload.changed) refreshWork("ai_status");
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
    $("autostartModal").close();
    try {
      const st = await invoke("set_autostart", { enabled: true, method: "startup_folder" });
      state.autostart = st;
      renderAutostart();
      $("autostartHint").textContent = "已通过启动文件夹快捷方式开启开机自启";
    } catch (err) {
      try {
        state.autostart = await invoke("get_autostart_status");
      } catch (_) {}
      renderAutostart();
      $("autostartHint").textContent = "启动文件夹设置失败 · " + (err?.message || err);
    }
  };
  $("prepareDragShortcutBtn").onclick = async () => {
    $("autostartModal").close();
    try {
      const msg = await invoke("prepare_drag_shortcut");
      $("autostartHint").textContent = msg;
    } catch (err) {
      $("autostartHint").textContent = String(err);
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
    const before = snapshotEdit();
    state.profile.pages.splice(state.selectedIdx, 1);
    state.selectedIdx = Math.min(state.selectedIdx, state.profile.pages.length - 1);
    liveStructure(before, "已删除页面");
  };


  $("toggleRunBtn").onclick = async () => {
    $("toggleRunBtn").disabled = true;
    try {
      if (state.status.running) {
        await invoke("stop_broadcast");
        setPreviewMode(false);
        tickPreview();
      } else {
        if (!state.profile.pages.some(p => p.enabled) || !await flushSave()) return;
        await invoke("start_broadcast", { port: state.settings.port || null });
        setPreviewMode(true);
      }
    } catch (err) {
      setStatus("轮播操作失败 · " + (err?.message || err), true);
    } finally {
      await pollStatus();
    }
  };

  $("pushOnceBtn").onclick = async () => {
    const pg = currentPage();
    if (!pg) return;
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

  $("brightnessSlider").oninput = () => {
    sliding = true;
    applyBrightnessPreviewFilter();
  };
  $("brightnessSlider").onpointerup = $("brightnessSlider").onpointercancel = () => {
    // Returning to the starting value produces no change event.
    sliding = false;
  };
  $("brightnessSlider").onchange = () => {
    sliding = false;
    brightnessEdited = true;
    const before = snapshotEdit();
    state.profile.brightness = Number($("brightnessSlider").value);
    scheduleEdit(before, $("brightnessSlider"), 0);
    if (!state.status.running) setStatus("下次上屏时使用所选亮度");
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
    const p = await chooseMedia("选择壁纸图片");
    if (p) {
      $("setWallpaper").value = p;
      settingsChanged = true;
    }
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
    if (!validateSettings()) return;
    $("saveSettingsBtn").disabled = true;
    const previous = { ...state.settings };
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
      const warning = await saveSettingsSilent();
      settingsChanged = false;
      refreshThumbnails();
      tickPreview();
      if (warning) {
        $("settingsError").textContent = "设置已写入。 " + warning;
        setStatus($("settingsError").textContent, true);
        return;
      }
      $("settingsModal").close();
      setStatus("偏好设置已保存并生效");
    } catch (err) {
      state.settings = previous;
      $("settingsError").textContent = "保存失败 · " + (err?.message || err);
    } finally {
      $("saveSettingsBtn").disabled = false;
    }
  };

  window.addEventListener("keydown", (e) => {
    if (document.querySelector("dialog[open]") || e.isComposing || profileBusy) return;
    if (e.ctrlKey && e.key.toLowerCase() === "s") {
      e.preventDefault();
      saveAll();
    } else if (e.ctrlKey && !e.shiftKey && e.key.toLowerCase() === "z" &&
      !e.target.closest("input, textarea, [contenteditable]")) {
      e.preventDefault();
      undoEdit();
    } else if (e.key === "Escape") {
      connection.open = false;
    }
  });

  window.addEventListener("focus", async () => {
    if ($("aiDialog").open || $("aiSummary")) checkAi();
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
  state.apiPort = data.api_port;
  state.ports = data.ports;
  state.autostart = data.autostart;
  state.status = data.status;
  state.root = data.app_root;
  state.portable = !!data.portable;
  state.version = data.version;
  signalledDirty = !!data.editor_dirty;
  await readDraftFile();
  drawDeferred();
  state.dirty = !!data.editor_dirty && !todoDraft;
  state.following = !!data.status.running;
  savedProfile = JSON.stringify(state.profile);
  await restoreDraft(state.dirty ? data.live_draft : null);
  syncDirty();
  paintSave();
  renderTopControls();
  renderEditor();
  pollStatus();
  setStatus("就绪");
}

init().catch((err) => setStatus("无法打开编辑器 · " + (err?.message || err), true));
