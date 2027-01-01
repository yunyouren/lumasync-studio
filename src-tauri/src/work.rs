use crate::settings::app_root;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Mutex, time::Instant};

#[derive(Clone, Serialize, Deserialize)]
pub struct Todo {
    id: String,
    title: String,
    done: bool,
    pinned: bool,
}

pub struct Work {
    pub todos: Mutex<Result<Vec<Todo>, String>>,
    pub ai: Mutex<Sessions>,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            todos: Mutex::new(load(&app_root().join("todos.json"))),
            ai: Mutex::default(),
        }
    }
}

fn validate(items: &[Todo]) -> Result<(), String> {
    let mut ids = HashSet::new();
    if items.len() > 500
        || items.iter().any(|i| {
            i.id.is_empty()
                || i.id.len() > 64
                || !ids.insert(&i.id)
                || i.title.trim().is_empty()
                || i.title.chars().count() > 120
                || i.title.chars().any(char::is_control)
        })
    {
        return Err("最多 500 项，每项需有唯一编号和 1–120 字的单行标题".into());
    }
    Ok(())
}

fn load(path: &std::path::Path) -> Result<Vec<Todo>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let items: Vec<Todo> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("待办文件读取失败，已保留原文件。{e}"))?;
    validate(&items)?;
    Ok(items)
}

impl Work {
    pub fn save(&self, items: Vec<Todo>) -> Result<(), String> {
        self.save_to(&app_root().join("todos.json"), items)
    }

    fn save_to(&self, path: &std::path::Path, items: Vec<Todo>) -> Result<(), String> {
        validate(&items)?;
        let mut current = self.todos.lock().unwrap();
        current.as_ref().map_err(Clone::clone)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&items).unwrap())
            .and_then(|_| std::fs::rename(tmp, path))
            .map_err(|e| format!("待办保存失败，{e}"))?;
        *current = Ok(items);
        Ok(())
    }

    pub fn card(&self, ai: bool, limit: usize, progress: bool) -> Card {
        if ai {
            return self.ai.lock().unwrap().card(Instant::now());
        }
        let guard = self.todos.lock().unwrap();
        let Ok(items) = guard.as_ref() else {
            return Card::empty("待办文件读取失败");
        };
        let left = items.iter().filter(|i| !i.done).count();
        let mut card = Card::empty(if items.is_empty() {
            "暂无待办"
        } else {
            "全部完成"
        });
        if progress && !items.is_empty() {
            card.meta = format!("已完成 {} / {}", items.len() - left, items.len())
        }
        if left > limit {
            card.meta += &format!("   另有 {} 项", left - limit)
        }
        for pinned in [true, false] {
            for i in items
                .iter()
                .filter(|i| !i.done && i.pinned == pinned)
                .take(limit - card.rows.len())
            {
                card.rows.push((
                    i.title.clone(),
                    if pinned {
                        "置顶".into()
                    } else {
                        String::new()
                    },
                    if pinned { Kind::Priority } else { Kind::Active },
                ));
            }
        }
        card
    }
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Kind {
    Active,
    Priority,
    Ended,
    Interrupted,
    Unknown,
}
#[derive(PartialEq)]
pub struct Card {
    pub rows: Vec<(String, String, Kind)>,
    pub meta: String,
    pub empty: &'static str,
}
impl Card {
    fn empty(empty: &'static str) -> Self {
        Self {
            empty,
            meta: String::new(),
            rows: vec![],
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Codex,
    Gemini,
    Antigravity,
}
impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
            Self::Antigravity => "Antigravity",
        }
    }
    pub fn flag(self) -> &'static str {
        match self {
            Self::Codex => "--codex-event",
            Self::Gemini => "--gemini-event",
            Self::Antigravity => "--antigravity-event",
        }
    }
    pub const ALL: [Self; 3] = [Self::Codex, Self::Gemini, Self::Antigravity];
}

// Ignore tool input, model output and transcript paths while deserializing.
#[derive(Deserialize)]
struct Input {
    #[serde(alias = "conversationId")]
    session_id: String,
    turn_id: Option<String>,
    #[serde(alias = "hookEventName")]
    hook_event_name: String,
    #[serde(default)]
    cwd: String,
    agent_id: Option<String>,
    #[serde(rename = "rootConversationId")]
    root: Option<String>,
    #[serde(rename = "workspacePaths")]
    workspaces: Option<Vec<String>>,
    notification_type: Option<String>,
    timestamp: Option<String>,
}
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
enum Event {
    UserPromptSubmit,
    PostToolUse,
    PermissionRequest,
    Stop,
    Interrupt,
    SessionEnd,
}
#[derive(Deserialize, Serialize)]
pub struct Message {
    pub provider: Provider,
    session: u64,
    turn: u64,
    stamp: Option<i64>,
    event: Event,
    project: String,
}

pub fn parse(provider: Provider, bytes: &[u8]) -> Option<Message> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use Event::*;
    use Provider::*;
    fn id(s: &str) -> u64 {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    }
    let v: Input = serde_json::from_slice(bytes).ok()?;
    if v.session_id.trim().is_empty()
        || v.agent_id.is_some()
        || v.root
            .as_ref()
            .is_some_and(|root| !root.is_empty() && root != &v.session_id)
    {
        return None;
    }
    let event = match (provider, v.hook_event_name.as_str()) {
        (Codex, "UserPromptSubmit") | (Gemini, "BeforeAgent") | (Antigravity, "PreInvocation") => {
            UserPromptSubmit
        }
        (Codex, "PostToolUse") | (Gemini, "AfterTool") => PostToolUse,
        (Codex, "PermissionRequest") => PermissionRequest,
        (Gemini, "Notification") if v.notification_type.as_deref() == Some("ToolPermission") => {
            PermissionRequest
        }
        (Codex | Antigravity, "Stop") | (Gemini, "AfterAgent") => Stop,
        (Codex, "Interrupt") => Interrupt,
        (Codex | Gemini, "SessionEnd") => SessionEnd,
        _ => return None,
    };
    let turn = if provider == Codex && event != SessionEnd {
        id(v.turn_id.as_deref().filter(|s| !s.is_empty())?)
    } else {
        0
    };
    let cwd = if v.cwd.is_empty() {
        v.workspaces
            .as_ref()
            .and_then(|w| w.first())
            .map(String::as_str)
            .unwrap_or("")
    } else {
        &v.cwd
    };
    let project = std::path::Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(36)
        .collect();
    let stamp = v
        .timestamp
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v).ok())
        .map(|v| v.timestamp_millis());
    Some(Message {
        provider,
        session: id(&v.session_id),
        turn,
        event,
        project,
        stamp,
    })
}

struct Task {
    provider: Provider,
    stamp: Option<i64>,
    session: u64,
    turn: u64,
    project: String,
    started: Option<Instant>,
    seen: Instant,
    kind: Kind,
    alerted: bool,
    closed: bool,
}
#[derive(Serialize)]
pub struct SourceActivity {
    provider: Provider,
    age_seconds: u64,
}

#[derive(Default)]
pub struct Sessions {
    tasks: Vec<Task>,
    last_event: [Option<Instant>; Provider::ALL.len()],
}
impl Sessions {
    pub fn has_active(&self, now: Instant) -> bool {
        self.tasks.iter().any(|t| !t.closed
            && matches!(t.kind, Kind::Active | Kind::Priority)
            && now.saturating_duration_since(t.seen).as_secs() < 900)
    }

    // Report receipt separately from hook installation. No project names,
    // conversations or commands are needed in the connection manager.
    pub fn sources(&self) -> Vec<Provider> {
        self.activity().into_iter().map(|s| s.provider).collect()
    }

    pub fn activity(&self) -> Vec<SourceActivity> {
        Provider::ALL.into_iter().filter_map(|provider| {
            let latest = self.last_event[provider as usize]?;
            Some(SourceActivity { provider, age_seconds: latest.elapsed().as_secs() })
        }).collect()
    }
    pub fn receive(&mut self, m: Message, now: Instant) -> Option<Kind> {
        use Event::*;
        self.last_event[m.provider as usize] = Some(now);
        let same = |t: &Task| t.provider == m.provider && t.session == m.session;
        let mut find = self.tasks.iter().position(|t| same(t) && t.turn == m.turn);
        // Gemini and Antigravity don't provide a Codex turn id. Keep one
        // current round per conversation. PreInvocation may repeat in that round.
        if let Some(i) = find.filter(|_| m.provider != Provider::Codex) {
            let t = &mut self.tasks[i];
            if let (Some(prev), Some(stamp)) = (t.stamp, m.stamp) {
                if stamp < prev || (stamp == prev && m.event == UserPromptSubmit) {
                    return None;
                }
            }
            t.stamp = m.stamp.or(t.stamp);
            if m.event == UserPromptSubmit {
                if t.closed
                    || matches!(t.kind, Kind::Ended | Kind::Interrupted)
                    || (m.provider == Provider::Gemini && m.stamp.is_some())
                {
                    self.tasks.remove(i);
                    find = None;
                } else {
                    let stale = now.duration_since(t.seen).as_secs() >= 900;
                    t.seen = now;
                    return stale.then_some(Kind::Active);
                }
            }
        }
        if m.event == SessionEnd {
            for t in self.tasks.iter_mut().filter(|t| same(t)) {
                t.closed = true
            }
            return Some(Kind::Active);
        }
        if find.is_none() {
            if m.event != UserPromptSubmit && self.tasks.iter().any(&same) {
                return None;
            }
            for t in self.tasks.iter_mut().filter(|t| same(t)) {
                t.closed = true
            }
            if self.tasks.len() >= 64 {
                let i = self
                    .tasks
                    .iter()
                    .position(|t| t.closed)
                    .or_else(|| {
                        self.tasks
                            .iter()
                            .position(|t| matches!(t.kind, Kind::Ended | Kind::Interrupted))
                    })
                    .unwrap_or(0);
                self.tasks.remove(i);
            }
            self.tasks.push(Task {
                provider: m.provider,
                stamp: m.stamp,
                session: m.session,
                turn: m.turn,
                project: m.project,
                started: (m.event == UserPromptSubmit).then_some(now),
                seen: now,
                kind: Kind::Active,
                alerted: false,
                closed: false,
            })
        }
        let t = if let Some(i) = find {
            &mut self.tasks[i]
        } else {
            self.tasks.last_mut().unwrap()
        };
        if t.closed
            || matches!(t.kind, Kind::Ended | Kind::Interrupted)
            || (find.is_some() && m.event == UserPromptSubmit)
        {
            return None;
        }
        let stale = now.duration_since(t.seen).as_secs() >= 900;
        let prev = t.kind;
        t.kind = match m.event {
            PermissionRequest => Kind::Priority,
            Stop => Kind::Ended,
            Interrupt => Kind::Interrupted,
            _ => Kind::Active,
        };
        t.seen = now;
        if t.kind == Kind::Priority && !t.alerted {
            t.alerted = true;
            Some(t.kind)
        } else if t.kind == Kind::Ended && find.is_some() {
            Some(t.kind)
        } else if prev != t.kind || find.is_none() || stale {
            Some(Kind::Active)
        } else {
            None
        }
    }
    fn card(&self, now: Instant) -> Card {
        let mut card = Card::empty(if self.tasks.is_empty() {
            "尚未收到 AI 事件"
        } else {
            "暂无活动会话"
        });
        let mut tasks = vec![];
        for t in self.tasks.iter().filter(|t| !t.closed) {
            let age = now.duration_since(t.seen).as_secs();
            let active = matches!(t.kind, Kind::Active | Kind::Priority);
            if age >= if active { 3600 } else { 300 } {
                continue;
            }
            let kind = if active && age >= 900 {
                Kind::Unknown
            } else {
                t.kind
            };
            tasks.push((kind, t));
        }
        tasks.sort_by_key(|(k, t)| {
            (
                match k {
                    Kind::Priority => 0,
                    Kind::Active => 1,
                    _ => 2,
                },
                std::cmp::Reverse(t.seen),
            )
        });
        if !tasks.is_empty() {
            card.meta = format!("{} 个会话", tasks.len())
        }
        for (k, t) in tasks.into_iter().take(3) {
            let mut label = match k {
                Kind::Active => "工作中",
                Kind::Priority => "请求授权",
                Kind::Ended => "本轮结束",
                Kind::Interrupted => "已中断",
                Kind::Unknown => "状态未知",
            }
            .to_owned();
            if let Some(start) = t.started.filter(|_| k != Kind::Unknown) {
                let end = if matches!(k, Kind::Ended | Kind::Interrupted) {
                    t.seen
                } else {
                    now
                };
                let mins = end.duration_since(start).as_secs() / 60;
                if mins > 0 {
                    label += &format!("  {mins}分")
                }
            }
            let name = if t.project.is_empty() {
                t.provider.label().to_string()
            } else {
                format!("{} · {}", t.provider.label(), t.project)
            };
            card.rows.push((name, label, k))
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn activity_for_rotation_excludes_history_and_stale_sessions() {
        let now = Instant::now();
        for event in ["Stop", "Interrupt", "SessionEnd"] {
            let mut s = Sessions::default();
            let msg = |e| parse(Provider::Codex, &serde_json::to_vec(&serde_json::json!({
                "session_id":"one","turn_id":"one","hook_event_name":e
            })).unwrap()).unwrap();
            assert!(!s.has_active(now));
            s.receive(msg("UserPromptSubmit"), now);
            assert!(s.has_active(now));
            s.receive(msg("PermissionRequest"), now);
            assert!(s.has_active(now + Duration::from_secs(899)));
            assert!(!s.has_active(now + Duration::from_secs(900)));
            s.receive(msg(event), now);
            assert!(!s.has_active(now));
            if event != "SessionEnd" { assert!(!s.card(now).rows.is_empty()); }
        }
    }

    #[test]
    fn independent_providers_and_repeated_invocations() {
        use Provider::*;
        let mut s = Sessions::default();
        let now = Instant::now();
        let gem = |event: &str, second: u8| {
            parse(Gemini,&serde_json::to_vec(&serde_json::json!({
            "session_id":"same","cwd":"C:\\workspace\\Gem","hook_event_name":event,
            "timestamp":format!("2026-12-31T00:00:{second:02}Z"),"notification_type":"ToolPermission"
        })).unwrap()).unwrap()
        };
        let ant = |event: &str| {
            parse(Antigravity,&serde_json::to_vec(&serde_json::json!({
            "conversationId":"same","rootConversationId":"same","workspacePaths":["C:\\folder\\AG"],
            "hookEventName":event,"invocationNum":1
        })).unwrap()).unwrap()
        };
        s.receive(
            parse(
                Codex,
                br#"{"session_id":"same","hook_event_name":"UserPromptSubmit","turn_id":"first"}"#,
            )
            .unwrap(),
            now,
        );
        s.receive(ant("PreInvocation"), now);
        s.receive(gem("BeforeAgent", 0), now);
        assert_eq!(s.receive(gem("Notification", 1), now), Some(Kind::Priority));
        assert_eq!(s.card(now).rows[0].0, "Gemini · Gem");
        assert_eq!(s.sources().len(), 3);
        s.receive(gem("AfterTool", 2), now);
        assert_eq!(s.receive(gem("AfterAgent", 3), now), Some(Kind::Ended));
        s.receive(gem("BeforeAgent", 4), now);
        assert_eq!(s.receive(gem("AfterAgent", 3), now), None);
        let later = now + Duration::from_secs(125);
        s.receive(ant("PreInvocation"), later);
        assert!(s
            .card(later)
            .rows
            .iter()
            .any(|(name, label, _)| name == "Antigravity · AG" && label.contains("2分")));
        assert_eq!(s.receive(ant("Stop"), later), Some(Kind::Ended));
        assert_eq!(s.receive(ant("Stop"), later), None);
        s.receive(ant("PreInvocation"), later);
        assert!(s.card(later).rows.iter().all(|r| r.2 == Kind::Active));
        assert!(parse(
            Gemini,
            br#"{"session_id":"1","hook_event_name":"Notification","notification_type":"Other"}"#
        )
        .is_none());
        assert!(parse(
            Antigravity,
            br#"{"conversationId":"sub","rootConversationId":"root","hookEventName":"Stop"}"#
        )
        .is_none());
    }
    #[test]
    fn sessions_are_private_and_expire() {
        let bytes=br#"{"session_id":"secret","turn_id":"turn","hook_event_name":"UserPromptSubmit","cwd":"C:\\private\\project","prompt":"secret prompt"}"#;
        let parsed = parse(Provider::Codex, bytes).unwrap();
        let text = serde_json::to_string(&parsed).unwrap();
        assert!(!text.contains("private") && !text.contains("secret"));
        assert_eq!(parsed.project, "project");
        let mut s = Sessions::default();
        let now = Instant::now();
        s.receive(parsed, now);
        assert_eq!(
            s.card(now + Duration::from_secs(901)).rows[0].2,
            Kind::Unknown
        );
        assert!(s.card(now + Duration::from_secs(3601)).rows.is_empty());
    }
    #[test]
    fn concurrent_sessions_and_late_events() {
        use Event::*;
        let mut s = Sessions::default();
        let now = Instant::now();
        let msg = |session, turn, event| Message {
            project: format!("项目{session}"),
            provider: Provider::Codex,
            stamp: None,
            session,
            turn,
            event,
        };
        s.receive(msg(1, 1, UserPromptSubmit), now);
        s.receive(msg(2, 2, UserPromptSubmit), now);
        assert_eq!(
            s.receive(msg(2, 2, PermissionRequest), now),
            Some(Kind::Priority)
        );
        assert_eq!(s.receive(msg(2, 2, PermissionRequest), now), None);
        assert_eq!(s.card(now).rows[0].0, "Codex · 项目2");
        s.receive(msg(1, 1, Interrupt), now);
        assert_eq!(s.receive(msg(1, 1, Stop), now), None);
        s.receive(msg(2, 2, PostToolUse), now);
        assert_eq!(s.receive(msg(2, 2, Stop), now), Some(Kind::Ended));
        assert_eq!(s.receive(msg(2, 2, Stop), now), None);
        s.receive(msg(2, 3, UserPromptSubmit), now);
        s.receive(msg(2, 2, PostToolUse), now);
        s.receive(msg(1, 0, SessionEnd), now);
        assert_eq!(s.card(now).rows.len(), 1);
        assert_eq!(s.card(now).rows[0].2, Kind::Active);
    }
    #[test]
    fn todo_restart_and_failed_write() {
        let path = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("studio-todo-test-{}.json", std::process::id()));
        let work = Work {
            todos: Mutex::new(Ok(vec![])),
            ai: Mutex::default(),
        };
        let todo = Todo {
            id: "one".into(),
            title: "保存测试".into(),
            done: false,
            pinned: false,
        };
        work.save_to(&path, vec![todo]).unwrap();
        assert_eq!(load(&path).unwrap()[0].title, "保存测试");
        assert!(work.save_to(&path.join("missing.json"), vec![]).is_err());
        assert_eq!(work.card(false, 3, true).rows.len(), 1);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn todo_priority_limit_history_and_validation() {
        let todo = |n, done, pinned| Todo {
            id: format!("{n}"),
            title: format!("任务{n}"),
            done,
            pinned,
        };
        let items = vec![
            todo(1, false, false),
            todo(2, true, true),
            todo(3, false, true),
        ];
        assert!(validate(&items).is_ok());
        assert!(validate(&[items[0].clone(), items[0].clone()]).is_err());
        let work = Work {
            todos: Mutex::new(Ok(items)),
            ai: Mutex::default(),
        };
        let card = work.card(false, 1, true);
        assert_eq!(card.rows[0].0, "任务3");
        assert_eq!(card.meta, "已完成 1 / 3   另有 1 项");
    }
}
