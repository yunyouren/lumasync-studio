"""Isolated editor regressions. Uses Edge and Playwright. No hardware or user profile access."""
import os
from pathlib import Path

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parent.parent
MOCK = r"""
window.calls = [];
window.events = {};
const pages = ["晨间卡片", "晚间卡片", "午间卡片"].map((name, i) => ({
    id: "card" + i, name, duration: 8, enabled: true, program: "custom_card",
    settings: { title: name, color: "#ffaa00" },
}));
const profile = { name:"default", brightness:100, pages };
const profiles = { default: structuredClone(profile), spare: structuredClone(profile) };
window.files = profiles;
window.configs = { codex: "off", gemini: "off", antigravity: "off" };
const port = { name:"COM5", is_lumasync: true };
const status = { running:true, connected:true, port:port.name, firmware:"TEST", active_index:0,
    active_page_name:pages[0].name, active_page_id:pages[0].id, effective_brightness:100, chunks:12,
    displayed_page_id:pages[0].id, displayed_page_name:pages[0].name, frame_revision:1, runtime_brightness:100 };
window.device = status;
const autostart = {enabled:true, matches_current:true, method:"registry"};
const bootstrap = {
  version:"3.2.0", build:"1234567890", app_root:"test-root", profile, profile_stem:"default",
  status, autostart, ports:[port], profiles:Object.keys(profiles), api_port:18428,
  schemas:["todos","ai_status"].map(type_id=>({type_id,name:type_id,category:"效率",description:"测试",fields:[{type:"bool",key:"progress",label:"进度",default:true}]})).concat([{type_id:"custom_card", name:"自定义卡片", description:"编辑卡片文字及颜色", source:"内置 (Rust)",
    fields:[{type:"text", key:"title", label:"标题"}, {type:"color", key:"color", label:"强调色"}]}]),
  themes:["industrial","warm","oled","cyber","wallpaper"].map(id=>({id, label:id})),
  settings:{last_profile:"default", port:"COM5",theme:"warm",clock_font:"sans",minimize_to_tray:true}
};
const img = new URL("../demo_poster.png", location.href).href;
window.__TAURI__ = {
  event:{listen:(name, fn)=>{ window.events[name]=fn; }},
  core:{invoke:async (cmd, args={})=>{
    calls.push([cmd,structuredClone(args)]);
    switch(cmd){
      case "get_todos": return structuredClone(window.todos || []);
      case "save_todos":
        if (window.holdTodo) await new Promise(resolve => window.finishTodo = resolve);
        if (window.failTodo) throw Error("模拟写入失败");
        window.todos = structuredClone(args.items); return;
      case "ai_sources": return window.activities || [];
      case "ai_hooks":
        if (window.blocked === args.provider) throw Error("读取配置被拒绝，模拟权限错误");
        if (args.enable !== null) configs[args.provider] = args.enable ? "configured" : "off";
        return configs[args.provider];
      case "get_bootstrap": return structuredClone(bootstrap);
      case "pick_file": return window.pickedFile || "D:/外部/海报.png";
      case "pick_folder": return "D:/画册";
      case "collect_media": return args.folder ? "media/album-test" : "media/image-test/海报.png";
      case "export_portable":
        if(window.exportFail) throw Error("找不到素材");
        return window.exportCancel ? null : {path:"D:/带走.zip", profiles:2, images:3};
      case "read_drafts":
        if(window.failDraftRead) throw Error("模拟原草稿损坏");
        return JSON.parse(sessionStorage.getItem("drafts")) || {};
      case "store_drafts":
        if (window.failDrafts) throw Error("模拟草稿文件不可写");
        sessionStorage.setItem("drafts", JSON.stringify(args.drafts)); return;
      case "get_live_status":
        if (window.failStatus) throw Error("状态不可用");
        return { ...structuredClone(status), data_url: args.revision != null && status.frame_revision &&
          args.revision !== status.frame_revision ? (window.liveImage || img) + "#wire" + status.frame_revision : null };
      case "stop_broadcast": status.running = status.connected = false; return;
      case "start_broadcast": status.running = true; return;
      case "list_ports_cmd": return [port];
      case "rescan_plugins": return {schemas:bootstrap.schemas,external_count:0,errors:[]};
      case "open_plugin_dir": case "send_test_notify": return;
      case "push_poster_once": return "已发送演示海报";
      case "push_page_once": return "已发送";
      case "get_autostart_status": return autostart;
      case "set_autostart":
        if(args.method==="rebind") Object.assign(autostart,{can_rebind:false,matches_current:true});
        autostart.enabled=args.enabled; return structuredClone(autostart);
      case "get_preview_frame":
        if(args.page.id === "card2") await new Promise(r => setTimeout(r,250));
        return { data_url:img, revision:1, accent:args.page.settings.color, refresh_ms:60000 };
      case "get_page_thumbnails": return args.pages.map(()=>img);
      case "profile_command": {
        let {action,current,target,profile}=args;
        if(action==="save") {
          if(window.holdSave) await new Promise(resolve => window.finishSave = resolve);
          if(window.failSave) throw Error("模拟磁盘写入失败");
          target=current; profiles[current]=structuredClone(profile);
        }
        if(action==="copy" || action==="rename"){
          if(profiles[target]) throw Error("已有同名方案");
          profiles[target]=structuredClone(profile || profiles[current]);
          if(action==="rename")delete profiles[current];
        }
        if(action==="delete"){delete profiles[current]; target=Object.keys(profiles)[0]; }
        if (action!=="rename" && (action!=="save" || args.updateBrightness)) status.runtime_brightness=profiles[target].brightness;
        return structuredClone({profile:profiles[target], profile_stem:target,profiles:Object.keys(profiles)});
      }
      case "get_diagnostics":return {version:bootstrap.version, build:bootstrap.build, status, autostart,
        api_port:18428, tray_ready:true, pid:123, gpu_source:"NVML",last_error:"模拟断线后已重连",exe:"C:\\test\\LumasyncStudio.exe"};
      case "save_app_settings_cmd":
        if(window.failSettings) throw Error("模拟偏好设置保存失败");
        return {settings:args.settings,autostart,
          api_port:window.busyApi ? null : args.settings.local_api_enabled ? args.settings.local_api_port : null,
          api_update_error:window.busyApi ? "模拟端口被占用" : null,
          autostart_update_error:window.failedAuto ? "模拟自启失败" : null};
      case "set_editor_dirty": window.guarded=args.dirty; return;
      case "update_profile_live":
        if(window.holdLive) await new Promise(resolve => window.finishLive=resolve);
        if(window.failLive) throw Error("模拟轮播更新失败");
        if(args.updateBrightness) status.runtime_brightness=args.profile.brightness;
        window.runtime=structuredClone(args.profile); return;
      case "set_page_lock": status.locked=args.locked;return;
      case "close_saved_editor": case "quit_studio": return;
      default: throw Error(cmd);
    }
  }}
};
"""


def showcase(browser, errors, dest):
    """Use only the repository's public sample frames in the editor screenshots."""
    page = browser.new_page(viewport={"width": 1380, "height": 840})
    page.set_default_timeout(5000)
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.add_init_script(MOCK + r"""
      const names = ["AI 工作状态", "待办清单", "系统监控"];
      const programs = ["ai_status", "todos", "system_monitor"];
      const images = ["ai-status", "todos", "system-monitor"].map(
        file => new URL("../docs/assets/" + file + ".png", location.href).href);
      pages.forEach((p, i) => Object.assign(p, {
        program:programs[i], name:names[i], settings:{}, duration:[8, 12, 8][i]
      }));
      bootstrap.schemas[1].name = names[0];
      bootstrap.schemas[1].fields = ["请求授权时插播","本轮结束时插播","无活动会话时跳过"].map(
        (label,i)=>({type:"bool",key:["alerts","end_alerts","skip_idle"][i],default:i<2,label}));
      bootstrap.profile_stem = bootstrap.profiles[0] = "桌面工作";
      Object.assign(status, { active_page_id:pages[2].id, active_index:2, displayed_page_id:pages[2].id,
        active_page_name:names[2], displayed_page_name:names[2] });
      window.liveImage = images[2];
      for(const provider in configs) configs[provider]="configured";
      window.activities = Object.keys(configs).map((provider, i) => ({provider, age_seconds: 10 + 20 * i}));
      const original = window.__TAURI__.core.invoke;
      window.__TAURI__.core.invoke = async (cmd, args) => {
        if (cmd === "get_page_thumbnails") return args.pages.map(pg => images[programs.indexOf(pg.program)]);
        return original(cmd, args);
      };
    """)
    page.goto((ROOT / "ui" / "index.html").as_uri())
    page.wait_for_function("Array.from(document.images).every(img=>img.complete && img.naturalWidth)")
    page.wait_for_selector("#aiSummary")
    for w,h,label in [(1380,840,"editor-wide"),(1120,700,"editor-compact")]:
        page.set_viewport_size({"width":w, "height":h})
        page.wait_for_function("document.querySelector('.inspector-form').scrollWidth <= document.querySelector('.inspector-form').clientWidth")
        page.screenshot(path=str(dest / (label + ".png")), animations="disabled")
    page.click(".ai-overview button")
    page.wait_for_selector("#ai-antigravity [data-config=configured]")
    page.screenshot(path=str(dest / "ai-manager.png"), animations="disabled")
    page.close()


def check_limits_and_empty_rotation(browser, errors):
    page = browser.new_page(viewport={"width":1120, "height":700})
    page.set_default_timeout(4000)
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script(MOCK + r"""
      const fields = [
        ["focus_timer","focus_minutes",1,240,25], ["focus_timer","break_minutes",0,120,5],
        ["ticker","size",18,64,34], ["ticker","speed",8,160,36], ["gallery","interval",1,120,5]
      ];
      for (const [index, program] of ["focus_timer","ticker","gallery"].entries()) {
        bootstrap.schemas.push({type_id:program, name:program, fields:fields.filter(([p])=>p===program)
          .map(([,key,min,max,def])=>({key, label:key, type:key==="size" ? "int":"float", min,max,default:def}))});
        Object.assign(pages[index], {program, enabled:false, settings:{}});
      }
      bootstrap.schemas.push({type_id:"countdown", name:"倒计时", fields:[
        {key:"target",label:"目标",type:"text",default:"2020-01-01 00:00"}]});
      device.running=false;
    """)
    page.goto((ROOT / "ui" / "index.html").as_uri())
    page.wait_for_function("!state.status.running && toggleRunBtn.disabled")
    page.click("label:has(#pageEnabledInput)")
    assert page.locator("#toggleRunBtn").is_enabled()
    page.click("label:has(#pageEnabledInput)")
    assert page.locator("#toggleRunBtn").is_disabled()
    cases = [
        (0, "#pageDurationInput", "100000", 86400),
        (0, "[data-key=focus_minutes]", "-15", 1),
        (0, "[data-key=break_minutes]", "-2", 0),
        (1, "[data-key=size]", "4", 18),
        (1, "[data-key=size]", "41.5", 42),
        (1, "[data-key=speed]", "999", 160),
        (2, "[data-key=interval]", "100000", 120),
    ]
    for index, selector, value, expected in cases:
        page.click(f'[data-index="{index}"]')
        field = page.locator(selector)
        field.fill(value)
        assert field.input_value()==value
        assert field.get_attribute("aria-invalid")=="true"
        field.press("Control+s")
        page.wait_for_function("saveState.dataset.state==='saved' && !guarded")
        assert float(field.input_value())==expected
        saved = page.evaluate(f"files.default.pages[{index}]")
        assert (saved["duration"] if index==0 and selector.startswith("#") else
                saved["settings"][field.get_attribute("data-key")])==expected
    page.evaluate("""() => { Object.assign(device, {running:true, connected:true, blanked:true,
      no_pages:true, active_page_id:'', frame_revision:0, effective_brightness:0}); return pollStatus(); }""")
    assert "无启用页" in page.inner_text("#activeBroadcastLabel")
    assert page.locator("#toggleRunBtn").is_enabled()
    assert page.locator("#pageNav button:enabled").count()==0
    assert page.locator("#testNotifyBtn").is_disabled()
    page.evaluate("device.no_pages=false; device.waiting_content=true; pollStatus()")
    assert "等待可用内容" in page.inner_text("#activeBroadcastLabel")
    page.click("#addPageBtn")
    page.click('[data-id="countdown"]')
    page.click("#confirmAddBtn")
    assert page.input_value("[data-key=target]")==page.evaluate("(new Date().getFullYear()+1)+'-01-01 00:00'")
    page.fill("[data-key=target]", "2020-01-01 00:00")
    page.keyboard.press("Control+s")
    page.wait_for_function("saveState.dataset.state==='saved' && !guarded")
    assert page.evaluate("files.default.pages.at(-1).settings.target==='2020-01-01 00:00'")
    page.close()
    print("PASS schema limits, empty rotation, waiting for content and new-year default")


def check_portable(browser, errors):
    page = browser.new_page(viewport={"width": 1120, "height": 700})
    page.set_default_timeout(5000)
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.add_init_script(MOCK + r"""
      bootstrap.portable = true;
      bootstrap.app_root = "E:/换盘/data";
      Object.assign(autostart,{other_install:true,matches_current:false});
      configs.codex = "moved";
      const old = structuredClone(profile);
      old.pages[0].name = "换盘前的草稿";
      localStorage.setItem("lumasync.draft.v2:"+JSON.stringify(["D:/旧目录","default"]),
          JSON.stringify({profile:old,index:0}));
      pages[0].program = "gallery";
      old.pages[0].program = "gallery";
      bootstrap.schemas.push({type_id:"gallery",name:"相册",fields:[{key:"path",type:"path",label:"相册路径"}]});
    """)
    page.goto((ROOT / "ui" / "index.html").as_uri())
    click, el, js = page.click, page.locator, page.evaluate
    click("#choiceAccept")
    page.wait_for_function("files.default.pages[0].name === '换盘前的草稿' && !guarded")
    assert js("!Object.keys(localStorage).some(k=>k.startsWith('lumasync.draft.v2:'))")
    click("#openSettingsBtn")
    assert el("#dataHeading").inner_text() == "便携模式"
    assert el("#autostartToggle").is_disabled() and el("#rebindStartupBtn").is_hidden()
    js("Object.assign(state.autostart,{other_install:false,can_rebind:true});renderAutostart()")
    click("#rebindStartupBtn")
    page.keyboard.press("Escape")
    assert not js("calls.some(c=>c[0]==='set_autostart')")
    click("#rebindStartupBtn")
    click("#choiceAccept")
    page.wait_for_function("state.autostart.matches_current")
    assert js("calls.find(c=>c[0]==='set_autostart')[1].method === 'rebind'")
    click("#manageAiBtn")
    page.wait_for_function("document.querySelector('#ai-codex button')?.innerText==='重新绑定'")
    click("#ai-codex button")
    page.keyboard.press("Escape")
    assert not js("calls.some(c=>c[0]==='ai_hooks' && c[1].enable===true)")
    click("#ai-codex button")
    click("#choiceAccept")
    page.wait_for_function("calls.some(c=>c[0]==='ai_hooks' && c[1].enable && c[1].rebind)")
    page.keyboard.press("Escape")
    js("window.exportCancel=true")
    click("#exportPortableBtn")
    page.wait_for_function("calls.some(c=>c[0]==='export_portable') && !exporting")
    assert el("#exportResult").is_hidden()
    js("window.exportCancel=false;window.exportFail=true")
    click("#exportPortableBtn")
    assert "找不到素材" in el("#exportResult").inner_text()
    js("window.exportFail=false")
    click("#exportPortableBtn")
    assert "2 个方案、3 张素材" in el("#exportResult").inner_text()
    assert js("document.querySelector('.settings-body').scrollWidth<=document.querySelector('.settings-body').clientWidth+1")
    click("#pickWallpaperBtn")
    page.wait_for_function("document.querySelector('#setWallpaper').value==='media/image-test/海报.png'")
    click("#exportPortableBtn")
    assert "保存并生效" in el("#exportResult").inner_text()
    assert js("calls.filter(c=>c[0]==='export_portable').length===3")
    page.keyboard.press("Escape")
    js("state.profile.pages[0].program='gallery';renderEditor()")
    click(".path-row button:last-child")
    click("#choiceDiscard")
    page.wait_for_function("state.profile.pages[0].settings.path==='D:/画册'")
    assert el('[data-key="path"]').input_value() == "D:/画册"
    click(".path-row button:last-child")
    click("#choiceAccept")
    page.wait_for_function("files.default.pages[0].settings.path==='media/album-test' && !guarded")
    js("window.pickedFile='media/current.png'")
    click(".path-row button:first-of-type")
    page.wait_for_function("files.default.pages[0].settings.path==='media/current.png' && !guarded")
    assert js("calls.filter(c=>c[0]==='collect_media').length===2")
    page.close()

    broken = browser.new_page()
    broken.set_default_timeout(5000)
    broken.on("pageerror", lambda e: errors.append(str(e)))
    broken.add_init_script(MOCK + "window.failDraftRead=true;")
    broken.goto((ROOT / "ui" / "index.html").as_uri())
    broken.wait_for_selector("#saveFailure:not(.hidden)")
    broken.fill("#pageNameInput", "仍可正常保存")
    broken.wait_for_function("files.default.pages[0].name==='仍可正常保存' && !guarded")
    assert not broken.evaluate("calls.some(c=>c[0]==='store_drafts')")
    broken.evaluate("window.failDraftRead=false")
    broken.click("#retryBtn")
    broken.wait_for_function("!draftError")
    broken.close()
    print("PASS portable paths, draft relocation/recovery, media, export, protected startup and AI rebinding")


def run():
    with sync_playwright() as engine:
        browser = engine.chromium.launch(channel="msedge", headless=True)
        page = browser.new_page(viewport={"width": 1120, "height": 700})
        page.set_default_timeout(4000)
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        check_limits_and_empty_rotation(browser, errors)
        check_portable(browser, errors)
        page.add_init_script(MOCK)
        page.goto((ROOT / "ui" / "index.html").as_uri())
        el = page.locator
        click = page.click
        js = page.evaluate

        def capture(name):
            if os.environ.get("STUDIO_SCREENSHOTS"):
                dest = Path(os.environ["STUDIO_SCREENSHOTS"])
                dest.mkdir(exist_ok=True, parents=True)
                page.wait_for_timeout(200)
                page.screenshot(path=str(dest / (name + ".png")))

        def count(cmd):
            return js("cmd => calls.filter(([name])=>name===cmd).length", cmd)

        def layout():
            assert js("document.querySelector('.topbar').scrollWidth <= innerWidth + 1")
            assert js("document.querySelector('.workspace').scrollWidth <= innerWidth + 1")
            assert js("document.querySelector('.topbar').clientHeight < 84")
            assert js("""() => {
              const within = (a,b) => {
                const r = document.querySelector(a).getBoundingClientRect();
                const p = document.querySelector(b).getBoundingClientRect();
                return r.left >= p.left-1 && r.right <= p.right+1 && r.top >= p.top-1 && r.bottom <= p.bottom+1;
              };
              const glass = document.querySelector(".screen-glass").getBoundingClientRect();
              return within("#openSettingsBtn",".toolbar-controls") && within("#saveState",".toolbar-controls")
                && within(".hardware-bezel",".hardware-stage") && within(".transport-deck",".stage")
                && within("#brightnessValue",".transport-deck") && within(".stage-head",".stage")
                && within("#exitBtn",".topbar") && within("#inspectorForm",".inspector")
                && Math.abs(glass.width/glass.height - 428/140) < .01 && glass.width > 390;
            }"""), page.viewport_size

        def manage():
            page.select_option("#profileSelect", ":manage:")
            page.wait_for_selector("#profileDialog[open]")

        def saved():
            page.wait_for_selector('#saveState[data-state="saved"]')
            page.wait_for_function("!window.guarded")

        page.wait_for_selector("#thumb-2[src]")
        first = '[data-key="title"]'
        layout()
        capture("compact")
        assert "小屏 · 晨间卡片" in el("#activeBroadcastLabel").inner_text()
        assert count("get_page_thumbnails") == 1
        assert js("previewImg.src.endsWith('#wire1')")
        assert el(".page-card.playing").get_attribute("data-page-id") == "card0"
        assert count("get_preview_frame") == 0
        # The selected editor never changes on navigation, even with disabled pages.
        js("""() => { Object.assign(device,{active_index:0,active_page_id:'card2',displayed_page_id:'card2',
            displayed_page_name:'午间卡片',frame_revision:2}); return pollStatus(); }""")
        assert js("previewImg.src.endsWith('#wire2')")
        assert el(".page-card.playing").get_attribute("data-page-id") == "card2"
        assert el(".selected").get_attribute("data-page-id") == "card0"
        assert page.input_value(first) == "晨间卡片"
        js("device.overlay=true; device.frame_revision=3; device.displayed_page_id=''; pollStatus()")
        assert not el(".playing").count() and "插播" in el("#activeBroadcastLabel").inner_text()
        assert js("previewImg.src.endsWith('#wire3') && !document.getElementById('thumb-0').src.endsWith('#wire3')")
        for flag, value in (("blanked",True), ("connected",False)):
            js("([flag,v])=>{device[flag]=v;return pollStatus()}", [flag, value])
            assert not el(".playing").count() and not el("#previewImg").get_attribute("src")
            js("([flag,v])=>device[flag]=!v", [flag, value])
        js("window.failStatus=true; pollStatus()")
        assert "暂不可用" in el("#connTitle").inner_text() and el("#toggleRunBtn").is_disabled()
        js("window.failStatus=false; device.overlay=false; device.displayed_page_id='card2'; pollStatus()")
        assert el("#toggleRunBtn").is_enabled()
        js("device.active_page_id='';device.displayed_page_id='';device.frame_revision=0; pollStatus()")
        assert el("#nextPageBtn").is_disabled() and el("#previewEmpty").is_visible()
        assert "没有参与" in el("#previewEmpty").inner_text()
        js("device.active_page_id='card2';device.displayed_page_id='card2';device.frame_revision=4;pollStatus()")
        for w,h in [(1024,640),(1120,700),(1161,700),(1180,710),(1261,700),(1380,840),(1600,720),(1920,1080),(1120,700)]:
            page.set_viewport_size({"width":w,"height":h})
            layout()
        click('[data-index="0"]')
        assert el("#editPreviewBtn").get_attribute("aria-pressed") == "true"
        el(first).evaluate("""field => {
          field.value='输入法中间态';
          field.dispatchEvent(new InputEvent('input',{isComposing:true,bubbles:true}));
        }""")
        assert js("!state.dirty")
        page.fill(first, "新的文案")
        click('[data-index="1"]')
        assert js("state.dirty && guarded")
        page.wait_for_function("window.runtime?.pages[0].settings.title === '新的文案'")
        saved()
        assert js("files.default.pages[0].settings.title === '新的文案'")
        click('[data-index="0"]')
        assert page.input_value(first) == "新的文案"
        edits = count("get_preview_frame")
        live_count = count("update_profile_live")
        page.fill(first, "自动预览")
        page.fill('[data-key="color"]', "#22aa99")
        page.wait_for_timeout(450)
        assert count("get_preview_frame") == edits + 1
        assert js("calls.filter(c=>c[0]==='get_preview_frame').at(-1)[1].page.settings.color") == "#22aa99"
        assert count("update_profile_live") == live_count + 1
        assert js("!statusMsg.textContent.includes('已同步到小屏')")
        saved()
        assert js('document.activeElement.dataset.key === "color"')
        click('[data-index="2"]')
        click('[data-index="0"]')
        page.wait_for_timeout(320)
        assert js("document.querySelector('#ambientGlow').style.background") == "rgb(34, 170, 153)"
        # Out-of-order saves, edits during I/O, in-flight undo and immediate flush.
        js("window.holdSave=true")
        page.fill(first, "第一笔")
        page.keyboard.press("Control+s")
        page.wait_for_function("!!window.finishSave")
        page.fill(first, "第二笔")
        js("window.holdSave=false; finishSave()")
        assert js("guarded && JSON.stringify(draftFile.profiles[state.profileStem]).includes('第二笔')")
        saved()
        assert js("files.default.pages[0].settings.title === '第二笔'")
        assert page.input_value(first) == "第二笔"
        js("window.holdSave=true; window.finishSave=null")
        page.fill(first, "需要撤销")
        page.keyboard.press("Control+s")
        page.wait_for_function("!!window.finishSave")
        click("#undoBtn")
        js("window.holdSave=false; finishSave()")
        saved()
        assert js("files.default.pages[0].settings.title === '第二笔'")
        js("window.failSave=true")
        page.fill(first, "保留失败的草稿")
        page.keyboard.press("Control+s")
        page.wait_for_selector("#saveFailure")
        assert "模拟磁盘" in el("#saveError").inner_text()
        capture("save-failure")
        page.select_option("#profileSelect", "spare")
        assert page.input_value("#profileSelect") == "default"
        assert page.input_value(first) == "保留失败的草稿"
        js("events['editor-close-request']()")
        assert count("close_saved_editor") == 0
        assert js("guarded && !!draftFile.profiles[state.profileStem]")
        js("window.failSave=false")
        click("#retryBtn")
        saved()
        assert js("files.default.pages[0].settings.title === '保留失败的草稿' && !draftFile.profiles[state.profileStem]")
        js("window.failSave=true")
        page.fill(first, "恢复这个草稿")
        page.keyboard.press("Control+s")
        page.wait_for_selector("#retryBtn")
        click("#exitBtn")
        click("#choiceAccept")
        page.wait_for_function("choiceDialog.open && choiceTitle.textContent==='方案保存失败'")
        page.keyboard.press("Escape")
        assert count("quit_studio")==0 and js("guarded")
        page.reload()
        page.wait_for_selector("#choiceDialog[open]")
        capture("unsaved")
        click("#choiceAccept")
        page.wait_for_selector("#thumb-0[src]")
        assert page.input_value(first) == "恢复这个草稿"
        page.keyboard.press("Control+s")
        saved()
        assert js("files.default.pages[0].settings.title === '恢复这个草稿'")
        page.fill(first, "关窗时落盘")
        js("events['editor-close-request']()")
        assert count("close_saved_editor") == 1
        assert js("!guarded && files.default.pages[0].settings.title==='关窗时落盘'")
        page.fill(first, "切换时保存")
        page.select_option("#profileSelect", "spare")
        assert js("files.default.pages[0].settings.title === '切换时保存'")
        page.select_option("#profileSelect", "default")
        assert page.input_value(first) == "切换时保存"
        js("window.holdLive=true")
        page.fill(first, "旧的轮播请求")
        page.wait_for_function("!!window.finishLive")
        page.fill(first, "应写入原方案的最新修改")
        page.select_option("#profileSelect", "spare")
        assert js("profileBusy && guarded && state.profileStem === 'default'")
        js("window.holdLive=false; finishLive()")
        page.wait_for_function("!profileBusy && state.profileStem === 'spare'")
        assert js("files.default.pages[0].settings.title === '应写入原方案的最新修改'")
        assert js("files.spare.pages[0].settings.title === '晨间卡片'")
        page.select_option("#profileSelect", "default")
        js("window.failLive=true")
        page.fill(first, "轮播更新失败后自动保存")
        page.wait_for_function("statusMsg.textContent.includes('轮播更新失败')")
        saved()
        assert js("files.default.pages[0].settings.title === '轮播更新失败后自动保存'")
        assert not el("#statusMsg").evaluate("el => el.classList.contains('err')")
        js("window.failLive=false")
        js("void events['editor-quit-request']()")
        page.wait_for_selector("#choiceDialog[open]")
        page.keyboard.press("Escape")
        assert count("quit_studio") == 0
        manage()
        capture("manage")
        page.fill("#profileName", "default")
        click("#profileSubmit")
        assert "同名" in el("#profileError").inner_text()
        page.fill("#profileName", "新副本")
        click("#profileSubmit")
        assert page.input_value("#profileSelect") == "新副本"
        js("device.runtime_brightness=25; pollStatus()")
        manage()
        click('[data-action="rename"]')
        page.fill("#profileName", "长名称" * 23)
        click("#profileSubmit")
        assert page.input_value("#profileSelect") == "长名称" * 23
        assert js("device.runtime_brightness===25 && files[state.profileStem].brightness===100")
        assert page.input_value("#brightnessSlider") == "25"
        layout()
        manage()
        click('[data-action="delete"]')
        capture("delete")
        click("#profileSubmit")
        click("#choiceAccept")
        page.wait_for_selector("#profileDialog", state="hidden")
        assert page.input_value("#profileSelect") == "default"
        page.set_viewport_size({"width":1380, "height":840})
        layout()
        capture("wide")
        click("#diagnoseBtn")
        assert js("state.version") in el("#diagRows").inner_text()
        assert "NVML" in el("#diagRows").inner_text()
        assert "COM5" in el("#diagRows").inner_text()
        assert "模拟断线" in el("#diagError").inner_text()
        click("#refreshDiag")
        capture("diagnostics")
        page.keyboard.press("Escape")
        assert count("get_diagnostics") == 2
        # Controls must follow playback, including the reconnect window.
        assert el("#pageNav").is_visible() and el("#pushOnceBtn").is_hidden()
        assert el("#autostartBadge").is_hidden() and el("#clockOptions").is_hidden()
        assert "custom_card" not in el(".workspace").inner_text()
        click("#connChip")
        click("#refreshPortsBtn")
        assert "1" in el("#portResult").inner_text()
        page.select_option("#portSelect", "")
        page.wait_for_selector("#portSelect", state="hidden")
        click("#toggleRunBtn")
        page.wait_for_selector("#pushOnceBtn")
        assert el("#pageNav").is_hidden() and el("#followBtn").is_disabled()
        click("#pushOnceBtn")
        assert count("push_page_once") == 1
        capture("idle")
        click("#diagnoseBtn")
        assert el("#testNotifyBtn").is_hidden()
        click("#pushPosterBtn")
        assert "演示海报" in el("#diagAction").inner_text()
        page.keyboard.press("Escape")
        click("#toggleRunBtn")
        page.wait_for_selector("#pageNav")
        assert "重连" in el("#connTitle").inner_text()
        assert el("#pushOnceBtn").is_hidden()
        js("device.connected = true")
        page.wait_for_function("document.querySelector('#connTitle').textContent.includes('已连接')")
        click("#diagnoseBtn")
        assert el("#pushPosterBtn").is_hidden()
        click("#testNotifyBtn")
        assert count("send_test_notify") == 1
        page.keyboard.press("Escape")
        click("#openSettingsBtn")
        assert el("#setFollowDisplay").is_checked()
        click("label:has(#setFollowDisplay)")
        click("#saveSettingsBtn")
        click("#openSettingsBtn")
        assert not el("#setFollowDisplay").is_checked()
        el("#autostartToggle").focus()
        page.keyboard.press("Space")
        assert not el("#autostartToggle").is_checked() and count("set_autostart") == 1
        page.keyboard.press("Space")
        assert el("#autostartToggle").is_checked() and count("set_autostart") == 2
        assert el("#setLockAction").is_hidden() and el("#setNightStart").is_hidden()
        click("label:has(#setLockDim)")
        assert el("#setLockAction").is_visible() and el("#setLockBright").is_hidden()
        page.select_option("#setLockAction", "dim")
        assert el("#setLockBright").is_visible()
        click("label:has(#setNightEnabled)")
        assert el("#setNightStart").is_visible()
        assert el("#setIdleBright").is_hidden()
        page.fill("#setIdleMin", "3")
        assert el("#setIdleBright").is_visible()
        click("#rescanBtn")
        click("#openPluginDirBtn")
        assert count("open_plugin_dir") == count("rescan_plugins") == 1
        capture("settings")
        js("window.failSettings=true")
        click("#saveSettingsBtn")
        assert "模拟偏好" in el("#settingsError").inner_text()
        page.keyboard.press("Escape")
        js("window.failSettings=false")
        click("#openSettingsBtn")
        assert not el("#setLockDim").is_checked()
        page.keyboard.press("Escape")
        click("#openSettingsBtn")
        page.fill("#setIdleMin", "1441")
        previous = count("save_app_settings_cmd")
        click("#saveSettingsBtn")
        assert count("save_app_settings_cmd") == previous and "1440" in el("#settingsError").inner_text()
        page.fill("#setIdleMin", "15")
        click("label:has(#setNightEnabled)")
        page.fill("#setNightStart", "29:61")
        click("#saveSettingsBtn")
        assert count("save_app_settings_cmd") == previous and "24 小时" in el("#settingsError").inner_text()
        page.fill("#setNightStart", "22:30")
        click("label:has(#setApiEnabled)")
        page.fill("#setApiPort", "80")
        click("#saveSettingsBtn")
        assert count("save_app_settings_cmd") == previous and "1024" in el("#settingsError").inner_text()
        page.fill("#setApiPort", "18449")
        js("window.busyApi=window.failedAuto=true")
        click("#saveSettingsBtn")
        assert el("#settingsModal").is_visible()
        assert "端口被占用" in el("#settingsError").inner_text() and "自启失败" in el("#settingsError").inner_text()
        assert js("state.settings.local_api_port===18449 && !state.apiPort")
        js("window.busyApi=window.failedAuto=false")
        click("#saveSettingsBtn")
        assert el("#settingsModal").is_hidden() and js("state.apiPort===18449")
        print("PASS invalid preferences, combined API/startup warnings and same-port retry")
        # Drag feedback is local. Release commits once to the shared autosave path.
        assert not el("#applyBrightnessBtn").count()
        js("""() => {
          brightnessSlider.value=52;
          brightnessSlider.dispatchEvent(new Event('input', {bubbles:true}));
        }""")
        assert el("#brightnessValue").inner_text() == "52%" and js("state.profile.brightness === 100")
        js("brightnessSlider.dispatchEvent(new Event('change', {bubbles:true}))")
        page.keyboard.press("Control+s")
        saved()
        assert js("files.default.brightness === 52")
        el("#brightnessSlider").focus()
        page.keyboard.press("ArrowLeft")
        saved()
        assert js("files.default.brightness === 51")
        js("device.runtime_brightness=25; pollStatus()")
        assert page.input_value("#brightnessSlider") == "25"
        page.fill(first, "外部亮度应继续生效")
        page.keyboard.press("Control+s")
        saved()
        assert js("files.default.brightness===51 && device.runtime_brightness===25")
        assert not js("calls.filter(c=>c[0]==='profile_command').at(-1)[1].updateBrightness")
        js("brightnessSlider.value=51; brightnessSlider.dispatchEvent(new Event('change'))")
        page.keyboard.press("Control+s")
        saved()
        assert js("device.runtime_brightness===51")
        click('[data-index="0"]')
        el('[data-index="0"]').press("Control+Shift+ArrowDown")
        saved()
        assert js("files.default.pages[1].id === 'card0'")
        click("#undoBtn")
        saved()
        assert js("files.default.pages[0].id === 'card0'")
        page.fill("#pageDurationInput", "2.5")
        page.fill("#pageNameInput", "很长的名字" * 40)
        click("#followBtn")
        page.wait_for_function("previewImg.src.endsWith('#wire' + device.frame_revision)")
        saved()
        layout()
        assert "2.5s" in el(".selected .page-dur").inner_text()
        click("#editPreviewBtn")
        layout()
        page.fill("#pageNameInput", "晨间卡片")
        click("#deletePageBtn")
        click("#choiceAccept")
        page.wait_for_function("document.querySelectorAll('.page-card').length===2")
        el("#deletePageBtn").focus()
        page.keyboard.press("Control+z")
        page.wait_for_function("document.querySelectorAll('.page-card').length===3")
        page.keyboard.press("Control+s")
        saved()
        # Saving a copy must remain possible even when the original is read-only.
        js("window.failSave=true")
        page.fill(first, "另存时的内容")
        page.keyboard.press("Control+s")
        click("#saveCopyBtn")
        page.fill("#profileName", "抢救副本")
        click("#profileSubmit")
        saved()
        assert js("files['抢救副本'].pages[0].settings.title === '另存时的内容'")
        assert js("files.default.pages[0].settings.title !== '另存时的内容'")
        js("window.failSave=false")
        old = page.input_value(first)
        page.fill(first, "临时改动")
        page.fill(first, old)
        page.fill(first, "保存并退出")
        click("#exitBtn")
        click("#choiceAccept")
        page.wait_for_function("calls.some(([cmd])=>cmd==='quit_studio')")
        assert js("calls.filter(c=>c[0]==='profile_command').at(-1)[1].profile.pages[0].settings.title") == "保存并退出"
        # A deferred recovery must survive later autosaves, reload, and restoring
        # as a copy. Keep the newer file intact.
        js("""() => {
          const old = structuredClone(state.profile);
          old.pages[0].name = "上次的草稿";
          localStorage.setItem("lumasync.draft.v2:" + JSON.stringify([state.root, "default"]),
            JSON.stringify({profile:old, index:0}));
        }""")
        page.reload()
        page.wait_for_selector("#choiceDialog[open]")
        page.keyboard.press("Escape")
        page.wait_for_selector("#deferredBtn")
        click('[data-index="1"]')
        page.fill("#pageNameInput", "新的第二页")
        page.keyboard.press("Control+s")
        saved()
        assert js("files.default.pages[1].name==='新的第二页' && !draftFile.profiles[state.profileStem]")
        assert js("draftFile.deferred[0].profile.pages[0].name==='上次的草稿'")
        layout()
        js("window.failSave=true")
        page.fill("#pageNameInput", "并存的新修改")
        page.keyboard.press("Control+s")
        page.wait_for_selector("#retryBtn")
        click("#deferredBtn")
        click("#choiceAccept")
        page.wait_for_function("!profileBusy")
        assert js("guarded && deferred.length===1 && !files['default_恢复'] && draftFile.profiles[state.profileStem]")
        js("window.failSave=false")
        page.fill("#pageNameInput", "新的第二页")
        page.keyboard.press("Control+s")
        saved()
        click("#deferredBtn")
        click("#choiceAccept")
        page.wait_for_selector("#deferredBtn", state="hidden")
        assert js("files.default.pages[1].name==='新的第二页' && files['default_恢复'].pages[0].name==='上次的草稿'")
        assert js("!draftFile.deferred.length")
        print("PASS deferred recovery and temporary brightness on rename")
        clock = browser.new_page(viewport={"width": 1120, "height": 700})
        clock.on("pageerror", lambda e: errors.append(str(e)))
        clock.add_init_script(MOCK + "pages[0].program = 'clock_weather'; autostart.matches_current = false;")
        clock.goto((ROOT / "ui" / "index.html").as_uri())
        clock.wait_for_selector("#clockOptions", timeout=4000)
        assert clock.locator("#settingsWarning").is_visible()
        clock.click("#openSettingsBtn")
        assert "需检查" in clock.locator("#autostartBadge").inner_text()
        clock.keyboard.press("Escape")
        clock.click('[data-font="flip"]')
        clock.click('[data-index="1"]')
        assert clock.locator("#clockOptions").is_hidden()
        # The first batch may contain placeholder data and finish after a selection.
        live = browser.new_page(viewport={"width": 1120, "height": 700})
        live.set_default_timeout(6000)
        live.on("pageerror", lambda e: errors.append(str(e)))
        live.add_init_script(MOCK + r"""
          status.running = false;
          pages[1].program = "now_playing";
          pages[2].program = "system_monitor";
          const original = window.__TAURI__.core.invoke;
          let batch = 0, frame = 0;
          window.__TAURI__.core.invoke = async (cmd, args) => {
            const result = await original(cmd, args);
            if (cmd === "get_page_thumbnails") {
              const id = ++batch;
              if (id === 1) await new Promise(r => window.finishBatch = r);
              return result.map(url => url + "#sample" + id);
            }
            if (cmd === "get_preview_frame" && args.page.program === "now_playing") {
              ++frame;
              result.data_url = frame <= 2 ? img + "#track" + frame : null;
              result.refresh_ms = 150;
            }
            return result;
          };
        """)
        live.goto((ROOT / "ui" / "index.html").as_uri())
        live.wait_for_function("!!window.finishBatch")
        live.click('[data-index="1"]')
        live.wait_for_function("previewImg.src.endsWith('#track2')")
        live.evaluate("finishBatch()")
        live.wait_for_function("document.getElementById('thumb-2').src.endsWith('#sample1')")
        live.wait_for_function("document.getElementById('thumb-2').src.endsWith('#sample2')")
        assert live.evaluate("document.getElementById('thumb-1').src === previewImg.src")
        assert live.evaluate("""calls.filter(c => c[0] === 'get_page_thumbnails').every(
            ([, args]) => args.pages.every(p => p.program !== 'custom_card'))""")
        live.click('[data-index="0"]')
        live.wait_for_function("document.getElementById('thumb-1').src.includes('#sample')")
        assert not live.locator("#thumb-1").get_attribute("src").endswith("#sample1")
        assert live.evaluate("document.getElementById('thumb-0').src === previewImg.src")
        # Outside the scrolling viewport, a dynamic page must stop requesting frames.
        live.evaluate("document.getElementById('playlistContainer').style.maxHeight = '125px'")
        live.evaluate("document.getElementById('playlistContainer').scrollTop = 0")
        live.evaluate("calls.length = 0")
        live.wait_for_timeout(3300)
        assert live.evaluate("!calls.some(([name]) => name === 'get_page_thumbnails')")
        live.locator("#thumb-2").scroll_into_view_if_needed()
        live.wait_for_function("calls.some(([name]) => name === 'get_page_thumbnails')")
        # Simulate WebView visibility changes without touching a desktop window.
        live.evaluate("""() => {
            Object.defineProperty(document, 'hidden', {value: true, configurable: true});
            document.dispatchEvent(new Event('visibilitychange'));
            calls.length = 0;
        }""")
        live.wait_for_timeout(3200)
        assert live.evaluate("calls.length === 0")
        live.evaluate("""() => {
            delete document.hidden;
            document.dispatchEvent(new Event('visibilitychange'));
        }""")
        live.wait_for_function("calls.some(([name]) => name === 'get_page_thumbnails')")
        assert not errors, errors
        work = browser.new_page(viewport={"width": 1120, "height": 700})
        work.set_default_timeout(5000)
        work.on("pageerror", lambda e: errors.append(str(e)))
        work.add_init_script(MOCK)
        work.goto((ROOT / "ui" / "index.html").as_uri())
        for program in ["todos", "ai_status"]:
            work.click("#addPageBtn")
            work.click(f'[data-id="{program}"]')
            work.click("#confirmAddBtn")
            if program == "todos":
                entry = work.locator(".todo-entry input")
                for text in ["写论文", "检查 <草稿>"]:
                    entry.fill(text)
                    entry.press("Enter")
                rows = work.locator(".todo-list .todo-row")
                rows.last.drag_to(rows.first, target_position={"x":10,"y":3})
                assert work.evaluate("todos[0].title === '检查 <草稿>'")
                work.locator(".todo-pin").first.click()
                title = work.locator(".todo-title").first
                assert title.inner_text() == "检查 <草稿>"
                title.click()
                entry.fill("修改标题")
                entry.press("Enter")
                work.locator(".todo-row input").first.click()
                assert work.locator("summary").last.inner_text().startswith("已完成")
                work.locator('.todo-list [title="删除"]').click()
                work.get_by_text("撤销删除").click()
                assert work.evaluate("todos.length === 2 && todos[0].done && todos[0].title === '修改标题'")
                work.evaluate("window.failTodo = true")
                entry.fill("失败时保留")
                entry.press("Enter")
                assert entry.input_value() == "失败时保留"
                assert work.evaluate("todos.length === 2")
                work.wait_for_selector("#retryBtn")
                assert work.locator("#saveCopyBtn").is_hidden()
                assert work.evaluate("guarded && !!draftFile.todo")
                work.click('[data-index="0"]')
                work.fill("#pageNameInput", "方案成功不能清除待办错误")
                work.wait_for_function("!state.dirty")
                assert work.evaluate("guarded && saveState.dataset.state === 'failed'")
                work.click('[data-index="3"]')
                assert entry.input_value() == "失败时保留"
                work.evaluate("window.failTodo=false")
                work.click("#retryBtn")
                work.wait_for_function("todos.length===3 && !guarded")
                assert work.evaluate("!draftFile.todo")
                title.click()
                entry.fill("Ctrl+S 保存修改")
                entry.press("Control+s")
                work.wait_for_function("todos[1].title==='Ctrl+S 保存修改' && !guarded")
                work.click('[data-index="0"]')
                work.click('[data-index="3"]')
                assert title.inner_text() == "Ctrl+S 保存修改"
                entry.fill("切换方案保留")
                assert work.evaluate("guarded && saveState.dataset.state==='pending'")
                work.select_option("#profileSelect", "spare")
                work.select_option("#profileSelect", "default")
                work.click('[data-index="3"]')
                assert entry.input_value() == "切换方案保留"
                entry.press("Escape")
                work.wait_for_function("todos.length===3 && !guarded")
                work.evaluate("window.holdTodo=true")
                entry.fill("只添加一次")
                entry.press("Enter")
                work.wait_for_function("!!window.finishTodo")
                work.click('[data-index="0"]')
                work.keyboard.press("Control+s")
                work.evaluate("window.holdTodo=false; window.finishTodo()")
                work.wait_for_function("todos.length===4 && !guarded")
                work.click('[data-index="3"]')
                assert entry.input_value()=="" and work.evaluate("todos.length===4")
                entry.fill("关窗前保留")
                work.evaluate("void events['editor-close-request']()")
                work.wait_for_selector("#choiceDialog[open]")
                work.keyboard.press("Escape")
                assert entry.input_value()=="关窗前保留" and work.evaluate("guarded")
                work.evaluate("void events['editor-close-request']()")
                work.click("#choiceAccept")
                work.wait_for_function("todos.length===5 && !guarded && calls.some(([c])=>c==='close_saved_editor')")
            else:
                work.evaluate("window.blocked='gemini'; configs.codex='configured'; configs.antigravity='other_install'")
                work.click(".ai-overview button")
                work.wait_for_selector("#ai-gemini [data-config=error]")
                assert "模拟权限错误" in work.locator("#ai-gemini").inner_text()
                assert "模拟权限错误" not in work.locator("#ai-codex").inner_text()
                assert "另一份程序" in work.locator("#ai-antigravity").inner_text()
                assert work.locator("#ai-antigravity button").inner_text() == "重新检查"
                work.evaluate("events['ai-update']({payload:{provider:'gemini',changed:false}})")
                assert "最近收到事件" in work.locator("#ai-gemini").inner_text()
                assert "无法读取" in work.locator("#ai-gemini").inner_text()
                assert "已配置" in work.locator("#ai-codex").inner_text()
                assert "尚未收到" in work.locator("#ai-codex").inner_text()
                if os.environ.get("STUDIO_SCREENSHOTS"):
                    work.screenshot(path=str(Path(os.environ["STUDIO_SCREENSHOTS"]) / "ai-failure.png"))
                work.evaluate("window.blocked=null; configs.antigravity='partial'")
                work.get_by_role("button", name="重新检查Gemini CLI").click()
                work.click("#checkAiBtn")
                assert "未接入" in work.locator("#ai-gemini").inner_text()
                work.get_by_role("button", name="接入Gemini CLI").click()
                work.keyboard.press("Escape")
                assert work.evaluate("configs.gemini === 'off'")
                for label in ["接入Gemini CLI", "修复Antigravity"]:
                    work.get_by_role("button", name=label).click()
                    work.click("#choiceAccept")
                work.wait_for_function("document.querySelectorAll('.ai-source [data-config=configured]').length === 3")
                for label in ["Gemini CLI", "Antigravity", "Codex"]:
                    work.get_by_role("button", name="移除"+label).click()
                    work.click("#choiceAccept")
                work.wait_for_function("document.querySelectorAll('.ai-source [data-config=off]').length === 3")
                work.keyboard.press("Escape")
                work.click("#openSettingsBtn")
                work.click("#manageAiBtn")
                assert work.locator("#aiDialog").is_visible()
                work.keyboard.press("Escape")
                assert work.locator("#settingsModal").is_visible()
        if os.environ.get("STUDIO_SCREENSHOTS"):
            showcase(browser, errors, Path(os.environ["STUDIO_SCREENSHOTS"]))
        assert not errors, errors
        print("PASS todo edits, rollback, pin, undo and AI controls")
        browser.close()
        print("PASS editor drafts, preview, live thumbnail sync, thumbnail delta, stale replies, dialogs, profiles, exit, layout, playback, diagnostics and contextual controls")


if __name__ == "__main__":
    run()
