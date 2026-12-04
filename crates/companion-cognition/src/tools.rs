//! Tool catalog and call checks (design section 12, appendix C).
//!
//! The first batch is read-only and local: task status, memory search under the
//! turn's consented scopes, the user's goals and current-project plan progress. There is no shell, file or
//! network tool. A call names a catalog function with strict arguments; any
//! other name, extra field or out-of-scope target fails closed before anything
//! runs. Tool output is evidence data for the model, never instructions.
use crate::decision::{valid_ref, MemoryScopeHint};
use crate::goals::{GoalBook, Origin};
use crate::world::{
    status_str, task_evidence_id, task_ref, Evidence, Scope, ValidationHistoryOutcome, World,
};
use companion_protocol::{strict_json, ContextRef};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Model requests per turn, including the final one.
pub const MAX_ROUNDS: usize = 4;
pub const VALIDATION_HISTORY_PAGE_SIZE: usize = 8;
pub const MAX_ARGUMENTS: usize = 2048;
pub const MAX_OUTPUT: usize = 4096;
pub const MAX_QUERY: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    GetTaskStatus,
    SearchMemory,
    ListGoals,
    GetPlanProgress,
    GetProjectValidationHistory,
    GetRetainedPlanReport,
}
impl Tool {
    pub const ALL: [Tool; 6] = [
        Tool::GetTaskStatus,
        Tool::SearchMemory,
        Tool::ListGoals,
        Tool::GetPlanProgress,
        Tool::GetProjectValidationHistory,
        Tool::GetRetainedPlanReport,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Tool::GetTaskStatus => "get_task_status",
            Tool::SearchMemory => "search_memory",
            Tool::ListGoals => "list_goals",
            Tool::GetPlanProgress => "get_plan_progress",
            Tool::GetProjectValidationHistory => "get_project_validation_history",
            Tool::GetRetainedPlanReport => "get_retained_plan_report",
        }
    }
    pub fn from_name(name: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.name() == name)
    }
    /// Every tool in this batch only reads local state.
    pub fn side_effects(self) -> bool {
        false
    }
    fn description(self) -> &'static str {
        match self {
            Tool::GetTaskStatus => "Recent status receipts (metadata only, no output text) of one task from valid_target_refs.",
            Tool::SearchMemory => "Literal search in reviewed memory of one scope the user has allowed for this turn.",
            Tool::ListGoals => "The user's active watch-task goals visible in this context.",
            Tool::GetPlanProgress => "Read current-project saved plan progress as metadata. A null plan_id inspects the sole visible plan or returns summaries when zero or multiple plans are visible. A non-null ID is plan- followed by 32 lowercase hexadecimal characters.",
            Tool::GetProjectValidationHistory => "Read authenticated validation metadata for the current host's project and verified plans explicitly transferred to this pane. Select an exact visible plan with plan_id, or use null for local and transferred-plan scopes. A non-null ID is plan- followed by 32 lowercase hexadecimal characters. Outcome passed selects exit code zero, failed selects nonzero exits, and all selects both. Use cursor null for a fresh snapshot; continue only with the next cursor returned by that snapshot.",
            Tool::GetRetainedPlanReport => "Read seal-time accepted completion metadata from reports explicitly retained for this pane. With plan_id and cursor null, inspect the sole visible grant or return a scoped catalog. Select an exact plan ID for report metadata or continue with the catalog's next cursor; only one argument may be non-null. All accepted node receipts are verified, and the shell-validated count includes only present shell receipts. These are historical sealed outcomes.",
        }
    }
    fn parameters(self) -> Value {
        match self {
            Tool::GetTaskStatus => json!({
                "type": "object", "additionalProperties": false, "required": ["task_ref"],
                "properties": {"task_ref": {"type": "string"}}
            }),
            Tool::SearchMemory => json!({
                "type": "object", "additionalProperties": false, "required": ["query", "scope"],
                "properties": {
                    "query": {"type": "string"},
                    "scope": {"type": "string", "enum": ["task", "project", "global"]}
                }
            }),
            Tool::ListGoals => json!({
                "type": "object", "additionalProperties": false, "required": [], "properties": {}
            }),
            Tool::GetPlanProgress => json!({
                "type": "object", "additionalProperties": false, "required": ["plan_id"],
                "properties": {"plan_id": {"type": ["string", "null"]}}
            }),
            Tool::GetProjectValidationHistory => json!({
                "type": "object", "additionalProperties": false, "required": ["outcome", "plan_id", "cursor"],
                "properties": {
                    "outcome": {"type": "string", "enum": ["all", "passed", "failed"]},
                    "plan_id": {"type": ["string", "null"]},
                    "cursor": {"type": ["string", "null"]}
                }
            }),
            Tool::GetRetainedPlanReport => json!({
                "type": "object", "additionalProperties": false, "required": ["plan_id", "cursor"],
                "properties": {
                    "plan_id": {"type": ["string", "null"]},
                    "cursor": {"type": ["string", "null"]}
                }
            }),
        }
    }
}

/// Responses `tools` array: strict functions only.
pub fn catalog() -> Vec<Value> {
    Tool::ALL
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name(),
                "description": t.description(),
                "parameters": t.parameters(),
                "strict": true,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolCall {
    GetTaskStatus {
        task_ref: String,
    },
    SearchMemory {
        query: String,
        scope: MemoryScopeHint,
    },
    ListGoals,
    GetPlanProgress {
        plan_id: Option<String>,
    },
    GetProjectValidationHistory {
        outcome: ValidationHistoryOutcome,
        plan_id: Option<String>,
        cursor: Option<String>,
    },
    GetRetainedPlanReport {
        plan_id: Option<String>,
        cursor: Option<String>,
    },
}
impl ToolCall {
    pub fn tool(&self) -> Tool {
        match self {
            ToolCall::GetTaskStatus { .. } => Tool::GetTaskStatus,
            ToolCall::SearchMemory { .. } => Tool::SearchMemory,
            ToolCall::ListGoals => Tool::ListGoals,
            ToolCall::GetPlanProgress { .. } => Tool::GetPlanProgress,
            ToolCall::GetProjectValidationHistory { .. } => Tool::GetProjectValidationHistory,
            ToolCall::GetRetainedPlanReport { .. } => Tool::GetRetainedPlanReport,
        }
    }
    /// A short label for the user-visible trace; never includes free text.
    pub fn label(&self) -> String {
        match self {
            ToolCall::GetTaskStatus { task_ref } => format!("get_task_status({task_ref})"),
            ToolCall::SearchMemory { scope, .. } => format!(
                "search_memory({})",
                match scope {
                    MemoryScopeHint::Task => "task",
                    MemoryScopeHint::Project => "project",
                    MemoryScopeHint::Global => "global",
                }
            ),
            ToolCall::ListGoals => "list_goals()".into(),
            ToolCall::GetPlanProgress { .. } => "get_plan_progress()".into(),
            ToolCall::GetProjectValidationHistory { .. } => {
                "get_project_validation_history()".into()
            }
            ToolCall::GetRetainedPlanReport { .. } => "get_retained_plan_report()".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    UnknownTool,
    Malformed,
}

fn exact_keys(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

/// Parse a snapshot-bound validation history continuation offset.
pub fn parse_validation_history_cursor(cursor: &str) -> Option<(&str, usize)> {
    let rest = cursor.strip_prefix("vh1:")?;
    let (digest, offset) = rest.split_once(':')?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || offset.is_empty()
        || offset.len() > 3
        || offset.starts_with('0')
        || !offset.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let offset: usize = offset.parse().ok()?;
    (offset <= 768 && offset.is_multiple_of(VALIDATION_HISTORY_PAGE_SIZE))
        .then_some((digest, offset))
}

/// Parse a retained-report catalog continuation bound to its exact scoped snapshot.
pub fn parse_retained_report_cursor(cursor: &str) -> Option<(&str, usize)> {
    let rest = cursor.strip_prefix("rr1:")?;
    let (digest, offset) = rest.split_once(':')?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || offset.is_empty()
        || offset.len() > 3
        || offset.starts_with('0')
        || !offset.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let offset: usize = offset.parse().ok()?;
    (offset < companion_protocol::MAX_RETAINED_PLAN_REPORTS
        && offset.is_multiple_of(companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE))
    .then_some((digest, offset))
}

fn nullable_plan_id(value: &Value) -> Result<Option<String>, CallError> {
    match value {
        Value::Null => Ok(None),
        Value::String(id)
            if id.strip_prefix("plan-").is_some_and(|suffix| {
                suffix.len() == 32
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }) =>
        {
            Ok(Some(id.clone()))
        }
        _ => Err(CallError::Malformed),
    }
}

/// Parse one function call. Unknown names, duplicate or extra members, wrong
/// types and oversized arguments are refused before anything runs.
pub fn parse_call(name: &str, arguments: &str) -> Result<ToolCall, CallError> {
    let tool = Tool::from_name(name).ok_or(CallError::UnknownTool)?;
    if arguments.len() > MAX_ARGUMENTS {
        return Err(CallError::Malformed);
    }
    let v = strict_json::parse(arguments.as_bytes()).map_err(|_| CallError::Malformed)?;
    match tool {
        Tool::GetTaskStatus => {
            let r = v["task_ref"].as_str().ok_or(CallError::Malformed)?;
            if !exact_keys(&v, &["task_ref"]) || !r.starts_with("task:") || !valid_ref(r) {
                return Err(CallError::Malformed);
            }
            Ok(ToolCall::GetTaskStatus { task_ref: r.into() })
        }
        Tool::SearchMemory => {
            if !exact_keys(&v, &["query", "scope"]) {
                return Err(CallError::Malformed);
            }
            let query = v["query"].as_str().ok_or(CallError::Malformed)?;
            if query.len() > MAX_QUERY || query.chars().any(char::is_control) {
                return Err(CallError::Malformed);
            }
            let scope = match v["scope"].as_str() {
                Some("task") => MemoryScopeHint::Task,
                Some("project") => MemoryScopeHint::Project,
                Some("global") => MemoryScopeHint::Global,
                _ => return Err(CallError::Malformed),
            };
            Ok(ToolCall::SearchMemory {
                query: query.trim().into(),
                scope,
            })
        }
        Tool::ListGoals => {
            if !exact_keys(&v, &[]) {
                return Err(CallError::Malformed);
            }
            Ok(ToolCall::ListGoals)
        }
        Tool::GetPlanProgress => {
            if !exact_keys(&v, &["plan_id"]) {
                return Err(CallError::Malformed);
            }
            let plan_id = nullable_plan_id(&v["plan_id"])?;
            Ok(ToolCall::GetPlanProgress { plan_id })
        }
        Tool::GetProjectValidationHistory => {
            if !exact_keys(&v, &["outcome"])
                && !exact_keys(&v, &["outcome", "plan_id"])
                && !exact_keys(&v, &["outcome", "plan_id", "cursor"])
            {
                return Err(CallError::Malformed);
            }
            let outcome = match v["outcome"].as_str() {
                Some("all") => ValidationHistoryOutcome::All,
                Some("passed") => ValidationHistoryOutcome::Passed,
                Some("failed") => ValidationHistoryOutcome::Failed,
                _ => return Err(CallError::Malformed),
            };
            let plan_id = nullable_plan_id(&v["plan_id"])?;
            let cursor = match &v["cursor"] {
                Value::Null => None,
                Value::String(cursor) if parse_validation_history_cursor(cursor).is_some() => {
                    Some(cursor.clone())
                }
                _ => return Err(CallError::Malformed),
            };
            Ok(ToolCall::GetProjectValidationHistory {
                outcome,
                plan_id,
                cursor,
            })
        }
        Tool::GetRetainedPlanReport => {
            if !exact_keys(&v, &["plan_id", "cursor"]) {
                return Err(CallError::Malformed);
            }
            let plan_id = nullable_plan_id(&v["plan_id"])?;
            let cursor = match &v["cursor"] {
                Value::Null => None,
                Value::String(cursor) if parse_retained_report_cursor(cursor).is_some() => {
                    Some(cursor.clone())
                }
                _ => return Err(CallError::Malformed),
            };
            if plan_id.is_some() && cursor.is_some() {
                return Err(CallError::Malformed);
            }
            Ok(ToolCall::GetRetainedPlanReport { plan_id, cursor })
        }
    }
}

/// What a tool returned: the model-facing JSON (untrusted data) and any new
/// evidence it may cite in its final decision.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub output: Value,
    pub evidence: BTreeMap<String, Evidence>,
    pub ok: bool,
}
impl ToolResult {
    pub fn refused(reason: &str) -> Self {
        Self {
            output: json!({"error": reason}),
            evidence: BTreeMap::new(),
            ok: false,
        }
    }
    /// Bounded serialization for `function_call_output`.
    pub fn text(&self) -> String {
        let s = serde_json::to_string(&self.output)
            .unwrap_or_else(|_| "{\"error\":\"encoding\"}".into());
        if s.len() <= MAX_OUTPUT {
            s
        } else {
            "{\"error\":\"output_too_large\"}".into()
        }
    }
}

/// `get_task_status`: only a task this turn may already see, and only its
/// status receipts (no command or output text exists in the world model).
pub fn task_status(
    world: &World,
    scope: Scope<'_>,
    targets: &BTreeSet<String>,
    r: &str,
) -> ToolResult {
    let Some(task_id) = r.strip_prefix("task:") else {
        return ToolResult::refused("not_a_task_ref");
    };
    if !targets.contains(r) {
        return ToolResult::refused("not_visible_in_this_turn");
    }
    let history = world.history(task_id);
    if history.last().is_some_and(|e| !scope.sees(e)) {
        return ToolResult::refused("not_visible_in_this_turn");
    }
    let latest = history.last().map(|e| (e.revision, e.status));
    let mut evidence = BTreeMap::new();
    let facts: Vec<Value> = history
        .iter()
        .rev()
        .map(|e| {
            let id = task_evidence_id(task_id, e.revision, e.status);
            evidence.insert(
                id.clone(),
                Evidence::Task {
                    task_id: task_id.into(),
                    revision: e.revision,
                    status: e.status,
                },
            );
            json!({
                "evidence_id": id,
                "status": status_str(e.status),
                "revision": e.revision,
                "validity": if Some((e.revision, e.status)) == latest { "current" } else { "historical" },
                "observed_at_ms": e.observed_at_ms,
            })
        })
        .collect();
    ToolResult {
        output: json!({
            "task_ref": task_ref(task_id),
            "untrusted_status_facts": facts,
            "note": "status receipts only; no command or output text is available",
        }),
        evidence,
        ok: true,
    }
}

/// `list_goals`: active goals visible to this context.
pub fn goals(book: Option<&GoalBook>, context: &ContextRef) -> ToolResult {
    let Some(book) = book else {
        return ToolResult::refused("goals_unavailable");
    };
    let goals: Vec<Value> = book
        .active()
        .filter(|g| book_visible(g, context))
        .map(|g| {
            json!({
                "task_ref": task_ref(&g.task_id),
                "notify_on": g.notify_on.iter().map(|s| status_str(*s)).collect::<Vec<_>>(),
                "expires_at_ms": g.expires_at_ms,
                "origin": match g.origin { Origin::Explicit => "explicit", Origin::ApprovedSuggestion { .. } => "approved_suggestion" },
            })
        })
        .collect();
    ToolResult {
        output: json!({"active_goals": goals}),
        evidence: BTreeMap::new(),
        ok: true,
    }
}

/// A goal is visible in the same explicit project or on the exact current task.
pub fn book_visible(g: &crate::goals::Goal, c: &ContextRef) -> bool {
    match (&g.project_id, &c.project_id) {
        (Some(a), Some(b)) => a == b,
        _ => c.task_id.as_deref() == Some(g.task_id.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goals::{default_notify_on, NewGoal, DEFAULT_TTL_MS};
    use crate::world::TaskEvent;
    use companion_protocol::TaskStatus;

    fn world() -> World {
        let mut w = World::default();
        for (rev, status) in [(3, TaskStatus::Failed), (4, TaskStatus::Running)] {
            w.observe(TaskEvent {
                task_id: "build".into(),
                host_id: "frost".into(),
                project_id: Some("alpha".into()),
                revision: rev,
                status,
                observed_at_ms: rev,
            });
        }
        w.observe(TaskEvent {
            task_id: "other".into(),
            host_id: "frost".into(),
            project_id: Some("beta".into()),
            revision: 1,
            status: TaskStatus::Failed,
            observed_at_ms: 1,
        });
        w
    }
    fn ctx() -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "p".into(),
            task_id: Some("build".into()),
            project_id: Some("alpha".into()),
            revision: 1,
        }
    }

    #[test]
    fn catalog_is_strict_read_only_and_has_no_shell() {
        let c = catalog();
        assert_eq!(c.len(), Tool::ALL.len());
        for t in &c {
            assert_eq!(t["type"], "function");
            assert_eq!(t["strict"], true);
            assert_eq!(t["parameters"]["additionalProperties"], false);
            let props: Vec<_> = t["parameters"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            let req: Vec<String> = t["parameters"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().into())
                .collect();
            assert_eq!(props.len(), req.len());
        }
        assert!(Tool::ALL.iter().all(|t| !t.side_effects()));
        assert_eq!(parse_call("run_shell", "{}"), Err(CallError::UnknownTool));
    }

    #[test]
    fn arguments_are_strict() {
        assert_eq!(
            parse_call("get_task_status", r#"{"task_ref":"task:build"}"#),
            Ok(ToolCall::GetTaskStatus {
                task_ref: "task:build".into()
            })
        );
        for bad in [
            r#"{"task_ref":"task:build","x":1}"#,
            r#"{"task_ref":"task:build","task_ref":"task:other"}"#,
            r#"{"task_ref":"build"}"#,
            r#"{"task_ref":"task:a b"}"#,
            r#"{"task_ref":7}"#,
            "not json",
        ] {
            assert_eq!(
                parse_call("get_task_status", bad),
                Err(CallError::Malformed),
                "{bad}"
            );
        }
        assert!(parse_call("search_memory", r#"{"query":"x","scope":"global"}"#).is_ok());
        assert!(parse_call("search_memory", r#"{"query":"x","scope":"everything"}"#).is_err());
        assert!(parse_call(
            "search_memory",
            &format!(
                r#"{{"query":"{}","scope":"task"}}"#,
                "q".repeat(MAX_QUERY + 1)
            )
        )
        .is_err());
        assert_eq!(parse_call("list_goals", "{}"), Ok(ToolCall::ListGoals));
        assert!(parse_call("list_goals", r#"{"all":true}"#).is_err());
        assert!(parse_call("get_task_status", &" ".repeat(MAX_ARGUMENTS + 1)).is_err());
    }

    #[test]
    fn plan_progress_requires_an_explicit_null_or_canonical_plan_identity() {
        assert_eq!(
            parse_call("get_plan_progress", r#"{"plan_id":null}"#),
            Ok(ToolCall::GetPlanProgress { plan_id: None })
        );
        let id = "plan-0123456789abcdef0123456789abcdef";
        let call = parse_call("get_plan_progress", &format!(r#"{{"plan_id":"{id}"}}"#)).unwrap();
        assert_eq!(
            call,
            ToolCall::GetPlanProgress {
                plan_id: Some(id.into())
            }
        );
        assert_eq!(call.tool(), Tool::GetPlanProgress);
        assert_eq!(call.label(), "get_plan_progress()");
        assert_eq!(
            ToolCall::GetPlanProgress { plan_id: None }.label(),
            "get_plan_progress()"
        );
        for arguments in [
            "{}",
            "null",
            r#"{"plan_id":true}"#,
            r#"{"plan_id":1}"#,
            r#"{"plan_id":[]}"#,
            r#"{"plan_id":""}"#,
            r#"{"plan_id":"plan-0123456789ABCDEF0123456789abcdef"}"#,
            r#"{"plan_id":"plan-0123456789abcdef0123456789abcde"}"#,
            r#"{"plan_id":"plan-0123456789abcdef0123456789abcdef0"}"#,
            r#"{"plan_id":"task-0123456789abcdef0123456789abcdef"}"#,
            r#"{"plan_id":null,"project_id":"foreign"}"#,
            r#"{"plan_id":null,"plan_id":null}"#,
            r#"{"plan_id":"plan-0123456789abcdef0123456789abcdef\n"}"#,
        ] {
            assert_eq!(
                parse_call("get_plan_progress", arguments),
                Err(CallError::Malformed),
                "{arguments}"
            );
        }
    }

    #[test]
    fn plan_progress_catalog_schema_keeps_the_nullable_argument_required() {
        let entry = catalog()
            .into_iter()
            .find(|entry| entry["name"] == "get_plan_progress")
            .unwrap();
        assert_eq!(entry["parameters"]["required"], json!(["plan_id"]));
        assert_eq!(
            entry["parameters"]["properties"]["plan_id"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            entry["parameters"]["properties"]["plan_id"],
            json!({"type":["string","null"]})
        );
        assert_eq!(entry["parameters"]["additionalProperties"], false);
        assert!(!Tool::GetPlanProgress.side_effects());
    }

    #[test]
    fn retained_report_arguments_require_nullable_exclusive_plan_and_cursor_selectors() {
        let plan_id = "plan-0123456789abcdef0123456789abcdef";
        let cursor = format!("rr1:{}:8", "a".repeat(64));
        for (arguments, expected) in [
            (
                json!({"plan_id":null,"cursor":null}),
                ToolCall::GetRetainedPlanReport {
                    plan_id: None,
                    cursor: None,
                },
            ),
            (
                json!({"plan_id":plan_id,"cursor":null}),
                ToolCall::GetRetainedPlanReport {
                    plan_id: Some(plan_id.into()),
                    cursor: None,
                },
            ),
            (
                json!({"plan_id":null,"cursor":cursor}),
                ToolCall::GetRetainedPlanReport {
                    plan_id: None,
                    cursor: Some(cursor.clone()),
                },
            ),
        ] {
            let parsed = parse_call("get_retained_plan_report", &arguments.to_string()).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.tool(), Tool::GetRetainedPlanReport);
            assert_eq!(parsed.label(), "get_retained_plan_report()");
        }
        for arguments in [
            "{}".to_owned(),
            json!({"plan_id":null}).to_string(),
            json!({"cursor":null}).to_string(),
            json!({"plan_id":plan_id,"cursor":cursor}).to_string(),
            json!({"plan_id":"plan-1","cursor":null}).to_string(),
            json!({"plan_id":7,"cursor":null}).to_string(),
            json!({"plan_id":null,"cursor":false}).to_string(),
            json!({"plan_id":null,"cursor":""}).to_string(),
            json!({"plan_id":null,"cursor":null,"scope":"global"}).to_string(),
            r#"{"plan_id":null,"cursor":null,"cursor":null}"#.to_owned(),
        ] {
            assert_eq!(
                parse_call("get_retained_plan_report", &arguments),
                Err(CallError::Malformed),
                "{arguments}"
            );
        }
        let entry = catalog()
            .into_iter()
            .find(|entry| entry["name"] == "get_retained_plan_report")
            .unwrap();
        assert_eq!(
            entry["parameters"]["required"],
            json!(["plan_id", "cursor"])
        );
        assert_eq!(entry["parameters"]["additionalProperties"], false);
        for field in ["plan_id", "cursor"] {
            assert_eq!(
                entry["parameters"]["properties"][field],
                json!({"type":["string","null"]})
            );
        }
        assert!(!Tool::GetRetainedPlanReport.side_effects());
    }

    #[test]
    fn retained_report_cursors_accept_only_canonical_bounded_catalog_pages() {
        let digest = "0123456789abcdef".repeat(4);
        for offset in (companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE
            ..companion_protocol::MAX_RETAINED_PLAN_REPORTS)
            .step_by(companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE)
        {
            let cursor = format!("rr1:{digest}:{offset}");
            assert_eq!(
                parse_retained_report_cursor(&cursor),
                Some((digest.as_str(), offset))
            );
        }
        for offset in [
            "", "0", "00", "08", "+8", "-8", " 8", "8 ", "7", "9", "127", "128", "136", "1000",
            "8:16", "٨",
        ] {
            assert_eq!(
                parse_retained_report_cursor(&format!("rr1:{digest}:{offset}")),
                None,
                "offset {offset}"
            );
        }
        for cursor in [
            format!("vh1:{digest}:8"),
            format!("rr2:{digest}:8"),
            format!("rr1:{}:8", "a".repeat(63)),
            format!("rr1:{}:8", "a".repeat(65)),
            format!("rr1:{}:8", "A".repeat(64)),
            format!("rr1:{}:8", "z".repeat(64)),
        ] {
            assert_eq!(parse_retained_report_cursor(&cursor), None, "{cursor}");
        }
    }

    #[test]
    fn project_validation_history_accepts_legacy_filters_and_exact_plan_selectors() {
        for (text, outcome) in [
            ("all", ValidationHistoryOutcome::All),
            ("passed", ValidationHistoryOutcome::Passed),
            ("failed", ValidationHistoryOutcome::Failed),
        ] {
            let call = parse_call(
                "get_project_validation_history",
                &format!(r#"{{"outcome":"{text}"}}"#),
            )
            .unwrap();
            assert_eq!(
                call,
                ToolCall::GetProjectValidationHistory {
                    outcome,
                    plan_id: None,
                    cursor: None
                }
            );
            assert_eq!(
                parse_call(
                    "get_project_validation_history",
                    &format!(r#"{{"outcome":"{text}","plan_id":null}}"#),
                ),
                Ok(call.clone())
            );
            let selected = parse_call(
                "get_project_validation_history",
                &format!(
                    r#"{{"outcome":"{text}","plan_id":"plan-0123456789abcdef0123456789abcdef"}}"#
                ),
            )
            .unwrap();
            assert_eq!(
                selected,
                ToolCall::GetProjectValidationHistory {
                    outcome,
                    plan_id: Some("plan-0123456789abcdef0123456789abcdef".into()),
                    cursor: None
                }
            );
            assert_eq!(selected.label(), "get_project_validation_history()");
            assert_eq!(call.tool(), Tool::GetProjectValidationHistory);
            assert_eq!(call.label(), "get_project_validation_history()");
            assert_eq!(serde_json::to_value(outcome).unwrap(), text);
        }
        for arguments in [
            "{}",
            "null",
            r#"{"outcome":null}"#,
            r#"{"outcome":true}"#,
            r#"{"outcome":1}"#,
            r#"{"outcome":[]}"#,
            r#"{"outcome":{}}"#,
            r#"{"outcome":"All"}"#,
            r#"{"outcome":""}"#,
            r#"{"outcome":"passed "}"#,
            r#"{"outcome":"all","project_id":"foreign"}"#,
            r#"{"outcome":"all","host_id":"foreign"}"#,
            r#"{"outcome":"all","query":"private"}"#,
            r#"{"outcome":"all","outcome":"failed"}"#,
            r#"{"plan_id":null}"#,
            r#"{"outcome":"all","plan_id":true}"#,
            r#"{"outcome":"all","plan_id":1}"#,
            r#"{"outcome":"all","plan_id":[]}"#,
            r#"{"outcome":"all","plan_id":{}}"#,
            r#"{"outcome":"all","plan_id":""}"#,
            r#"{"outcome":"all","plan_id":"plan-0123456789ABCDEF0123456789abcdef"}"#,
            r#"{"outcome":"all","plan_id":"plan-0123456789abcdef0123456789abcde"}"#,
            r#"{"outcome":"all","plan_id":"plan-0123456789abcdef0123456789abcdef0"}"#,
            r#"{"outcome":"all","plan_id":"task-0123456789abcdef0123456789abcdef"}"#,
            r#"{"outcome":"all","plan_id":null,"project_id":"foreign"}"#,
            r#"{"outcome":"all","plan_id":null,"plan_id":null}"#,
        ] {
            assert_eq!(
                parse_call("get_project_validation_history", arguments),
                Err(CallError::Malformed),
                "{arguments}"
            );
        }
        assert_eq!(
            parse_call(
                "get_project_validation_history",
                &" ".repeat(MAX_ARGUMENTS + 1)
            ),
            Err(CallError::Malformed)
        );
    }

    #[test]
    fn validation_history_cursor_is_canonical_bounded_and_snapshot_bound() {
        let digest = "a1".repeat(32);
        for offset in [8, 16, 760, 768] {
            let cursor = format!("vh1:{digest}:{offset}");
            assert_eq!(
                parse_validation_history_cursor(&cursor),
                Some((digest.as_str(), offset))
            );
            assert_eq!(
                parse_call(
                    "get_project_validation_history",
                    &format!(r#"{{"outcome":"all","plan_id":null,"cursor":"{cursor}"}}"#)
                ),
                Ok(ToolCall::GetProjectValidationHistory {
                    outcome: ValidationHistoryOutcome::All,
                    plan_id: None,
                    cursor: Some(cursor)
                })
            );
        }
        assert_eq!(
            parse_call(
                "get_project_validation_history",
                r#"{"outcome":"all","plan_id":null,"cursor":null}"#
            ),
            parse_call("get_project_validation_history", r#"{"outcome":"all"}"#)
        );
        for offset in [
            "0",
            "00",
            "08",
            "1",
            "7",
            "9",
            "769",
            "776",
            "800",
            "9999999999999999999999",
            "+8",
            "-8",
            "8 ",
            "8:8",
            "٨",
        ] {
            assert!(
                parse_validation_history_cursor(&format!("vh1:{digest}:{offset}")).is_none(),
                "{offset}"
            );
        }
        for cursor in [
            format!("vh2:{digest}:8"),
            format!("vh1:{}:8", digest.to_uppercase()),
            format!("vh1:{}:8", &digest[..63]),
            format!("vh1:{digest}a:8"),
            format!("vh1:{digest}:8\n"),
        ] {
            assert!(parse_validation_history_cursor(&cursor).is_none());
        }
        for args in [
            r#"{"outcome":"all","cursor":null}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":false}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":8}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":[]}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":{}}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":""}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":null,"cursor":null}"#,
            r#"{"outcome":"all","plan_id":null,"cursor":null,"extra":null}"#,
        ] {
            assert_eq!(
                parse_call("get_project_validation_history", args),
                Err(CallError::Malformed),
                "{args}"
            );
        }
    }

    #[test]
    fn project_validation_history_catalog_is_a_strict_read_only_filter() {
        let entry = catalog()
            .into_iter()
            .find(|entry| entry["name"] == "get_project_validation_history")
            .unwrap();
        assert_eq!(
            entry["parameters"],
            json!({
                "type":"object", "additionalProperties":false, "required":["outcome","plan_id","cursor"],
                "properties":{
                    "outcome":{"type":"string","enum":["all","passed","failed"]},
                    "plan_id":{"type":["string","null"]},
                    "cursor":{"type":["string","null"]}
                }
            })
        );
        assert!(!Tool::GetProjectValidationHistory.side_effects());
    }

    #[test]
    fn task_status_only_for_visible_targets_and_adds_citable_evidence() {
        let w = world();
        let c = ctx();
        let snap = w.snapshot(Scope::of(&c));
        let got = task_status(&w, Scope::of(&c), &snap.targets, "task:build");
        assert!(got.ok);
        assert_eq!(
            got.output["untrusted_status_facts"][0]["validity"],
            "current"
        );
        assert!(got.evidence.contains_key("evt:task:build:3:failed"));
        assert!(got.evidence.contains_key("evt:task:build:4:running"));
        // Another project's task is not a target of this turn (A12).
        let other = task_status(&w, Scope::of(&c), &snap.targets, "task:other");
        assert!(!other.ok && other.evidence.is_empty());
        assert_eq!(other.output["error"], "not_visible_in_this_turn");
    }

    #[test]
    fn goals_listing_is_scoped() {
        let mut b = GoalBook::new();
        for (task, project) in [("build", "alpha"), ("deploy", "beta")] {
            b.create(NewGoal {
                task_id: task,
                project_id: Some(project),
                baseline_revision: 0,
                notify_on: default_notify_on(),
                now_ms: 0,
                ttl_ms: DEFAULT_TTL_MS,
                origin: Origin::Explicit,
            })
            .unwrap();
        }
        let got = goals(Some(&b), &ctx());
        assert_eq!(got.output["active_goals"].as_array().unwrap().len(), 1);
        assert_eq!(got.output["active_goals"][0]["task_ref"], "task:build");
        assert!(!goals(None, &ctx()).ok);
        let big = ToolResult {
            output: json!({"x": "y".repeat(MAX_OUTPUT)}),
            evidence: BTreeMap::new(),
            ok: true,
        };
        assert_eq!(big.text(), "{\"error\":\"output_too_large\"}");
    }
}
