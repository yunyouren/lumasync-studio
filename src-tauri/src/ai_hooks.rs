use crate::work::Provider;
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf};

fn update(
    provider: Provider,
    doc: &mut Value,
    command: &str,
    enable: Option<bool>,
) -> Result<&'static str, String> {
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
    Ok(if count == 0 {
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
pub fn ai_hooks(provider: Provider, enable: Option<bool>) -> Result<&'static str, String> {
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
    let command = if exe.contains(' ') {
        format!(r#"cmd.exe /d /c "{exe}" {}"#, provider.flag())
    } else {
        format!("{exe} {}", provider.flag())
    };
    configure(&path, provider, &command, enable)
}

fn configure(
    path: &std::path::Path,
    provider: Provider,
    command: &str,
    enable: Option<bool>,
) -> Result<&'static str, String> {
    let original = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let mut doc = match &original {
        Some(b) => serde_json::from_slice(b.strip_prefix(&[239, 187, 191]).unwrap_or(b))
            .map_err(|e| format!("原配置无法解析，未修改。{e}"))?,
        None => json!({}),
    };
    let configured = update(provider, &mut doc, &command, enable)?;
    if enable.is_some() && original.is_none() && enable == Some(false) {
        return Ok(configured);
    }
    if enable.is_some() {
        let tmp = path.with_extension("json.lumasync.tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        let result = (|| {
            use std::io::Write;
            file.write_all(&serde_json::to_vec_pretty(&doc).unwrap())?;
            file.sync_all()?;
            drop(file);
            if original.is_some() {
                if Some(fs::read(&path)?) != original {
                    return Err(std::io::Error::other("配置已变化，请重试"));
                }
                fs::rename(&tmp, &path)
            } else {
                fs::hard_link(&tmp, &path)
            }
        })();
        let _ = fs::remove_file(tmp);
        result.map_err(|e| e.to_string())?;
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
