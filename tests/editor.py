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
const port = { name:"COM5", is_lumasync: true };
const status = { running:true, connected:true, port:port.name, firmware:"TEST", active_index:0,
    active_page_name:pages[0].name, effective_brightness:100, chunks:12 };
window.device = status;
const autostart = {enabled:true, matches_current:true, method:"registry"};
const bootstrap = {
  version:"3.1.0", build:"1234567890", app_root:"test-root", profile, profile_stem:"default",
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
        if (window.failTodo) throw Error("模拟写入失败");
        window.todos = structuredClone(args.items); return;
      case "ai_sources": return [];
      case "ai_hooks": return args.enable ? "configured" : "off";
      case "get_bootstrap": return structuredClone(bootstrap);
      case "get_live_status": return structuredClone(status);
      case "stop_broadcast": status.running = status.connected = false; return;
      case "start_broadcast": status.running = true; return;
      case "list_ports_cmd": return [port];
      case "rescan_plugins": return {schemas:bootstrap.schemas,external_count:0,errors:[]};
      case "open_plugin_dir": case "send_test_notify": return;
      case "push_poster_once": return "已发送演示海报";
      case "push_page_once": return "已发送";
      case "get_autostart_status": return autostart;
      case "get_preview_frame":
        if(args.page.id === "card2") await new Promise(r => setTimeout(r,250));
        return { data_url:img, revision:1, accent:args.page.settings.color, refresh_ms:60000 };
      case "get_page_thumbnails": return args.pages.map(()=>img);
      case "profile_command": {
        let {action,current,target,profile}=args;
        if(action==="save") { target=current; profiles[current]=profile; }
        if(action==="copy" || action==="rename"){
          if(profiles[target]) throw Error("已有同名方案");
          profiles[target]=structuredClone(profile || profiles[current]);
          if(action==="rename")delete profiles[current];
        }
        if(action==="delete"){delete profiles[current]; target=Object.keys(profiles)[0]; }
        return structuredClone({profile:profiles[target], profile_stem:target,profiles:Object.keys(profiles)});
      }
      case "get_diagnostics":return {version:bootstrap.version, build:bootstrap.build, status, autostart,
        api_port:18428, tray_ready:true, pid:123, gpu_source:"NVML",last_error:"模拟断线后已重连",exe:"C:\\test\\LumasyncStudio.exe"};
      case "save_app_settings_cmd":return {settings:args.settings,autostart,api_port:18428};
      case "set_editor_dirty": case "update_profile_live": case "quit_studio": return;
      default: throw Error(cmd);
    }
  }}
};
"""


def run():
    with sync_playwright() as engine:
        browser = engine.chromium.launch(channel="msedge", headless=True)
        page = browser.new_page(viewport={"width": 1120, "height": 700})
        page.set_default_timeout(4000)
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))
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
            assert js("document.querySelector('.autostart-pill').getBoundingClientRect().right <= document.querySelector('.conn-chip').getBoundingClientRect().left")

        page.wait_for_selector("#thumb-2[src]")
        layout()
        capture("compact")
        assert "小屏当前显示 · 晨间卡片" in el("#activeBroadcastLabel").inner_text()
        assert count("get_page_thumbnails") == 1
        first = '[data-key="title"]'
        # Switch before the 300 ms preview debounce, even on a busy build machine.
        el(first).evaluate("""field => {
            field.value = '新的文案';
            field.dispatchEvent(new Event('input', {bubbles:true}));
            document.querySelector('[data-index="1"]').click();
        }""")
        click('[data-index="0"]')
        assert page.input_value(first) == "新的文案"
        assert count("update_profile_live") == 0
        assert count("get_page_thumbnails") == 2
        assert js("calls.filter(c=>c[0]==='get_page_thumbnails').at(-1)[1].pages.length") == 1
        edits = count("get_preview_frame")
        page.fill(first, "自动预览")
        page.fill('[data-key="color"]', "#22aa99")
        page.wait_for_timeout(460)
        assert count("get_preview_frame") == edits + 1
        assert js("calls.filter(c=>c[0]==='get_preview_frame').at(-1)[1].page.settings.color") == "#22aa99"
        assert count("update_profile_live") == 0
        click('[data-index="2"]')
        click('[data-index="0"]')
        page.wait_for_timeout(320)
        assert js("document.querySelector('#ambientGlow').style.background") == "rgb(34, 170, 153)"
        page.select_option("#profileSelect", "spare")
        click('#choiceDialog button[value="cancel"]')
        assert page.input_value("#profileSelect") == "default"
        assert page.input_value(first) == "自动预览"
        page.reload()
        click("#choiceAccept")
        page.wait_for_selector("#thumb-0[src]")
        assert page.input_value(first) == "自动预览"
        js("void events['editor-quit-request']()")
        page.wait_for_selector("#choiceDialog[open]")
        capture("unsaved")
        page.keyboard.press("Escape")
        assert count("quit_studio") == 0
        page.keyboard.press("Control+s")
        page.wait_for_selector("#dirtyBadge.hidden", state="attached")
        click("#saveAsBtn")
        capture("manage")
        page.fill("#profileName", "default")
        click("#profileSubmit")
        assert "同名" in el("#profileError").inner_text()
        page.fill("#profileName", "新副本")
        click("#profileSubmit")
        assert page.input_value("#profileSelect") == "新副本"
        click("#saveAsBtn")
        click('[data-action="rename"]')
        page.fill("#profileName", "长名称" * 23)
        click("#profileSubmit")
        assert page.input_value("#profileSelect") == "长名称" * 23
        layout()
        click("#saveAsBtn")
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
        assert "3.1.0" in el("#diagRows").inner_text()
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
        assert el("#pageNav").is_hidden()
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
        page.keyboard.press("Escape")
        old = page.input_value(first)
        page.fill(first, "临时改动")
        page.fill(first, old)
        page.fill(first, "保存并退出")
        click("#exitBtn")
        click("#choiceAccept")
        page.wait_for_function("calls.some(([cmd])=>cmd==='quit_studio')")
        assert js("calls.filter(c=>c[0]==='profile_command').at(-1)[1].profile.pages[0].settings.title") == "保存并退出"
        clock = browser.new_page(viewport={"width": 1120, "height": 700})
        clock.on("pageerror", lambda e: errors.append(str(e)))
        clock.add_init_script(MOCK + "pages[0].program = 'clock_weather'; autostart.matches_current = false;")
        clock.goto((ROOT / "ui" / "index.html").as_uri())
        clock.wait_for_selector("#clockOptions", timeout=4000)
        assert "需检查" in clock.locator("#autostartBadge").inner_text()
        clock.click('[data-font="flip"]')
        clock.click('[data-index="1"]')
        assert clock.locator("#clockOptions").is_hidden()
        # The first batch may contain placeholder data and finish after a selection.
        live = browser.new_page(viewport={"width": 1120, "height": 700})
        live.set_default_timeout(6000)
        live.on("pageerror", lambda e: errors.append(str(e)))
        live.add_init_script(MOCK + r"""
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
            else:
                for label in ["Gemini CLI", "Antigravity", "Codex"]:
                    work.get_by_role("button", name="接入"+label).click()
                work.evaluate("events['ai-update']({payload:'gemini'})")
                assert work.locator('[data-provider="gemini"]').inner_text() == "已收事件"
                assert work.locator('[data-provider="codex"]').inner_text() == "已配置"
                for label in ["Gemini CLI", "Antigravity", "Codex"]:
                    work.get_by_role("button", name="移除"+label).click()
                assert work.locator(".ai-source [data-config=off]").count() == 3
        assert not errors, errors
        print("PASS todo edits, rollback, pin, undo and AI controls")
        browser.close()
        print("PASS editor drafts, preview, live thumbnail sync, thumbnail delta, stale replies, dialogs, profiles, exit, layout, playback, diagnostics and contextual controls")


if __name__ == "__main__":
    run()
