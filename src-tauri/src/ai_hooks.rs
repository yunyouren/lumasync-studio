use crate::work::Provider;
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf};

// A portable copy must not register a second set of global hooks, or
// remove hooks owned by the installed copy.
fn another_installation<'a>(provider: Provider, doc: &'a Value, command: &str) -> Option<(&'a str, &'a str)> {
    let key = if provider == Provider::Antigravity { "lumasync-studio" } else { "hooks" };
    let suffix = format!(" {}", provider.flag());
    for group in doc.get(key)?.as_object()?.values().filter_map(Value::as_array).flatten() {
        let nested = group.get("hooks").and_then(Value::as_array).into_iter().flatten();
        for item in std::iter::once(group).chain(nested) {
            let Some(cmd) = item.get("command").and_then(Value::as_str) else { continue };
            if cmd == command { continue; }
            let Some(path) = cmd.strip_suffix(&suffix) else { continue };
            let exe = path.strip_prefix("cmd.exe /d /c ").unwrap_or(path).trim_matches('"');
            if exe.rsplit(['/', '\\']).next().is_some_and(|n| n.eq_ignore_ascii_case("LumasyncStudio.exe")) {
                return Some((cmd, exe));
            }
        }
    }
    None
}

fn hook_command(provider: Provider, exe: &str) -> String {
    if exe.contains(' ') {
        format!(r#"cmd.exe /d /c "{exe}" {}"#, provider.flag())
    } else {
        format!("{exe} {}", provider.flag())
    }
}

// Rebuild only the exact hook groups we originally generated. Refuse mixed,
// customized or still-live targets, even if they changed after the UI check.
fn apply_change(provider: Provider, doc: &mut Value, command: &str, enable: Option<bool>,
    rebind: bool) -> Result<&'static str, String> {
    if let Some((old, exe)) = another_installation(provider, doc, command) {
        if old == hook_command(provider, exe) && crate::autostart::missing_studio(exe) {
            let mut next = doc.clone();
            if matches!(update(provider, &mut next, old, None), Ok("configured" | "partial")) {
                if enable.is_none() { return Ok("moved"); }
                if rebind && enable == Some(true) {
                    update(provider, &mut next, old, Some(false))?;
                    let result = update(provider, &mut next, command, Some(true))?;
                    *doc = next;
                    return Ok(result);
                }
            }
        }
    }
    if rebind { return Err("原路径已变化或仍在使用，未修改接入。请重新检查。".into()); }
    update(provider, doc, command, enable)
}

fn update(
    provider: Provider,
    doc: &mut Value,
    command: &str,
    enable: Option<bool>,
) -> Result<&'static str, String> {
    if another_installation(provider, doc, command).is_some() {
        return if enable.is_none() {
            Ok("other_install")
        } else {
            Err("接入指向另一份 Lumasync Studio，请从原程序管理，未修改配置".into())
        };
    }
    let object = doc.as_object_mut().ok_or("配置顶层需要是 JSON 对象")?;
    if provider == Provider::Antigravity {
        const KEY: &str = "lumasync-studio";
        let handler = json!({"type":"command","command":command,"timeout":2});
        let own = json!({"PreInvocation":[handler],"Stop":[handler]});
        if object.get(KEY).is_some_and(|entry| entry != &own) {
            return Err("已有同名 Antigravity 配置，已保留原设置".into());
        }
        match enable {
            Some(true) => {
                object.insert(KEY.into(), own);
            }
            Some(false) => {
                object.remove(KEY);
            }
            None => {}
        }
        return Ok(if object.contains_key(KEY) {
            "configured"
        } else {
            "off"
        });
    }
    let (events, timeout): (&[&str], u32) = match provider {
        Provider::Codex => (
            &[
                "UserPromptSubmit",
                "PermissionRequest",
                "PostToolUse",
                "Stop",
                "Interrupt",
                "SessionEnd",
            ],
            2,
        ),
        Provider::Gemini => (
            &[
                "BeforeAgent",
                "Notification",
                "AfterTool",
                "AfterAgent",
                "SessionEnd",
            ],
            2000,
        ),
        _ => unreachable!(),
    };
    let disabled = provider == Provider::Gemini
        && object
            .get("hooksConfig")
            .and_then(|v| v.get("enabled"))
            .and_then(Value::as_bool)
            == Some(false);
    if disabled && enable == Some(true) {
        return Err("Gemini 已禁用 Hooks，请先在 Gemini 中启用".into());
    }
    let hooks = object
        .entry("hooks")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or("hooks 格式异常，未修改")?;
    let mut count = 0;
    for &event in events {
        let own = json!({"hooks":[{"type":"command","command":command,"timeout":timeout}]});
        if !hooks.contains_key(event) && enable != Some(true) {
            continue;
        }
        let groups = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or("事件配置格式异常，未修改")?;
        // The command may be embedded in a user-customized group. It is not
        // ours to replace and installing again would deliver duplicate events.
        let customized = groups.iter().any(|group| {
            group != &own && group.get("hooks").and_then(Value::as_array).is_some_and(|items| {
                items.iter().any(|item| item.get("command").and_then(Value::as_str) == Some(command))
            })
        });
        if customized {
            return if enable.is_none() {
                Ok("custom")
            } else {
                Err("接入包含自定义配置，请在来源工具中管理，未修改配置".into())
            };
        }
        if enable == Some(false) && groups.contains(&own) {
            groups.retain(|g| g != &own);
            if groups.is_empty() {
                hooks.remove(event);
                continue;
            }
        }
        if enable == Some(true) && !groups.contains(&own) {
            groups.push(own.clone());
        }
        if groups.contains(&own) {
            count += 1
        }
    }
    if hooks.is_empty() && enable == Some(false) {
        object.remove("hooks");
    }
    Ok(if disabled && count == 0 {
        "hooks_disabled"
    } else if count == 0 {
        "off"
    } else if disabled {
        "disabled"
    } else if count < events.len() {
        "partial"
    } else {
        "configured"
    })
}

#[tauri::command]
pub fn ai_hooks(provider: Provider, enable: Option<bool>, rebind: Option<bool>) -> Result<&'static str, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = LOCK.lock().map_err(|_| "配置繁忙")?;
    let user = PathBuf::from(env::var_os("USERPROFILE").ok_or("未找到用户目录")?);
    let path = match provider {
        Provider::Codex => env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user.join(".codex"))
            .join("hooks.json"),
        Provider::Gemini => user.join(".gemini/settings.json"),
        Provider::Antigravity => user.join(".gemini/config/hooks.json"),
    };
    if enable == Some(true) {
        let home = path.parent().unwrap();
        if provider == Provider::Antigravity && user.join(".gemini").is_dir() {
            fs::create_dir_all(home).map_err(|e| e.to_string())?;
        }
        if !home.is_dir() {
            return Err("请先运行一次该工具，初始化用户目录".into());
        }
    }
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_str().ok_or("路径编码不支持")?;
    if !exe
        .chars()
        .all(|c| c.is_alphanumeric() || r"\:.-_ ".contains(c))
    {
        return Err("请使用不含特殊字符的程序路径".into());
    }
    let command = hook_command(provider, exe);
    change_file(&path, provider, &command, enable, rebind.unwrap_or(false))
        .map_err(|e| format!("{} · {e}", path.display()))
}

#[cfg(test)]
fn configure(path: &std::path::Path, provider: Provider, command: &str, enable: Option<bool>) -> Result<&'static str, String> {
    change_file(path, provider, command, enable, false)
}

fn change_file(
    path: &std::path::Path,
    provider: Provider,
    command: &str,
    enable: Option<bool>,
    rebind: bool,
) -> Result<&'static str, String> {
    let original = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err("无法读取配置，请检查当前用户的文件访问权限".into());
        }
        Err(e) => return Err(format!("读取配置失败 · {e}")),
    };
    let mut doc = match &original {
        Some(b) => serde_json::from_slice(b.strip_prefix(&[239, 187, 191]).unwrap_or(b))
            .map_err(|e| format!("原配置无法解析，未修改。{e}"))?,
        None => json!({}),
    };
    let before = enable.map(|_| doc.clone());
    let configured = apply_change(provider, &mut doc, command, enable, rebind)?;
    if before.as_ref() == Some(&doc) { return Ok(configured); }
    if enable.is_some() {
        let tmp = path.with_extension("json.lumasync.tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("无法创建临时配置文件 · {e}"))?;
        let result = (|| {
            use std::io::Write;
            file.write_all(&serde_json::to_vec_pretty(&doc).unwrap())?;
            file.sync_all()?;
            drop(file);
            if original.is_some() {
                if Some(fs::read(path)?) != original {
                    return Err(std::io::Error::other("配置已变化，请重试"));
                }
                fs::rename(&tmp, path)
            } else {
                fs::hard_link(&tmp, path)
            }
        })();
        let _ = fs::remove_file(tmp);
        result.map_err(|e| format!("无法写入配置 · {e}"))?;
    }
    Ok(configured)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_remove_and_timeout_units() {
        for provider in Provider::ALL {
            let original = json!({"other":{"theme":"dark"},"hooks":{"Stop":[{"hooks":[{"command":"other","type":"command"}]}]}});
            let mut doc = original.clone();
            for _ in 0..2 {
                assert_eq!(
                    update(provider, &mut doc, "studio", Some(true)).unwrap(),
                    "configured"
                )
            }
            match provider {
                Provider::Codex => assert_eq!(doc["hooks"]["Stop"].as_array().unwrap().len(), 2),
                Provider::Gemini => {
                    assert_eq!(doc["hooks"]["BeforeAgent"][0]["hooks"][0]["timeout"], 2000)
                }
                Provider::Antigravity => {
                    assert_eq!(doc["lumasync-studio"]["PreInvocation"][0]["timeout"], 2)
                }
            }
            assert_eq!(
                update(provider, &mut doc, "studio", Some(false)).unwrap(),
                "off"
            );
            assert_eq!(doc, original);
        }
    }

    #[test]
    fn other_installation_is_read_only() {
        for provider in Provider::ALL {
            let mut doc = json!({});
            let cmd = format!(r#"cmd.exe /d /c "C:\Program Files\LumasyncStudio.exe" {}"#, provider.flag());
            update(provider, &mut doc, &cmd, Some(true)).unwrap();
            let original = doc.clone();
            assert_eq!(update(provider, &mut doc, "portable", None).unwrap(), "other_install");
            for action in [true, false] {
                assert!(update(provider, &mut doc, "portable", Some(action)).is_err());
            }
            assert_eq!(doc, original);
        }
    }

    #[test]
    fn moved_standard_hooks_need_explicit_rebinding_and_preserve_custom_entries() {
        let base = std::env::current_exe().unwrap();
        let scratch = tempfile::tempdir_in(base.parent().unwrap()).unwrap();
        let old = scratch.path().join("Old location/LumasyncStudio.exe");
        let new = scratch.path().join("New location/LumasyncStudio.exe");
        for provider in Provider::ALL {
            let command = hook_command(provider, new.to_str().unwrap());
            let prev = hook_command(provider, old.to_str().unwrap());
            let mut doc = json!({"unrelated":42, "hooks":{"Stop":[{"hooks":[{"command":"other"}]}]}});
            update(provider, &mut doc, &prev, Some(true)).unwrap();
            let before = doc.clone();
            assert_eq!(apply_change(provider, &mut doc, &command, None, false).unwrap(), "moved");
            assert!(apply_change(provider, &mut doc, &command, Some(true), false).is_err());
            assert_eq!(doc, before);
            fs::create_dir_all(old.parent().unwrap()).unwrap();
            fs::write(&old, "still here").unwrap();
            assert!(apply_change(provider, &mut doc, &command, Some(true), true).is_err());
            assert_eq!(doc, before);
            fs::remove_file(&old).unwrap();
            assert_eq!(apply_change(provider, &mut doc, &command, Some(true), true).unwrap(), "configured");
            assert_eq!(doc["unrelated"], 42);
            assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["command"], "other");
            assert!(another_installation(provider, &doc, &command).is_none());
        }
    }

    #[test]
    fn custom_group_is_not_duplicated_or_deleted() {
        let original = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"studio","timeout":3}]}]}});
        let mut doc = original.clone();
        assert_eq!(update(Provider::Codex, &mut doc, "studio", None).unwrap(), "custom");
        for action in [true, false] {
            assert!(update(Provider::Codex, &mut doc, "studio", Some(action)).is_err());
            assert_eq!(doc, original);
        }
    }

    #[test]
    fn disabled_and_partial_are_not_connected() {
        let mut doc = json!({"hooksConfig":{"enabled":false}});
        assert_eq!(update(Provider::Gemini, &mut doc, "studio", None).unwrap(), "hooks_disabled");
        assert!(update(Provider::Gemini, &mut doc, "studio", Some(true)).is_err());
        doc["hooksConfig"]["enabled"] = json!(true);
        update(Provider::Gemini, &mut doc, "studio", Some(true)).unwrap();
        doc["hooks"].as_object_mut().unwrap().remove("BeforeAgent");
        assert_eq!(update(Provider::Gemini, &mut doc, "studio", None).unwrap(), "partial");
        doc["hooksConfig"]["enabled"] = json!(false);
        assert_eq!(update(Provider::Gemini, &mut doc, "studio", None).unwrap(), "disabled");
    }

    #[test]
    fn config_file_round_trip_and_invalid_file() {
        let path = env::current_exe()
            .unwrap()
            .with_file_name(format!("hooks-{}.json", std::process::id()));
        for provider in Provider::ALL {
            assert_eq!(
                configure(&path, provider, "studio", Some(true)).unwrap(),
                "configured"
            );
            assert_eq!(
                configure(&path, provider, "studio", None).unwrap(),
                "configured"
            );
            assert_eq!(
                configure(&path, provider, "studio", Some(false)).unwrap(),
                "off"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        }
        fs::write(&path, b"invalid").unwrap();
        assert!(configure(&path, Provider::Gemini, "studio", Some(true)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        fs::remove_file(path).unwrap();
    }
}
