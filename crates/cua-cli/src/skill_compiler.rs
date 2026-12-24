//! Trajectory-to-micro-skill compiler (`System 2 -> System 1` zero-LLM execution).
//!
//! Compiles successful `steps.jsonl` runs into parameterized deterministic JSON
//! macros stored under `data/skills/<name>.json` and executes them in pure Rust.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use cua_core::Action;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledStep {
    pub index: usize,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledSkill {
    pub name: String,
    pub version: u32,
    pub created_at: String,
    pub source_run: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional target process/application name for automatic skill recommendation in `sense(window)`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_app: String,
    /// Optional natural-language trigger phrases for this micro-skill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<String>,
    pub params: Vec<String>,
    /// Default parameter values captured during human demonstration recording (`v0.2.4+`).
    /// Callers may omit parameters that have defaults or override them via `vars`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub defaults: HashMap<String, String>,
    #[serde(default)]
    pub steps: Vec<CompiledStep>,
    /// Optional declarative `run_flow` step sequence (v0.2.3+ MCP skills).
    /// When present, executing the skill replays these semantic flow steps
    /// directly with zero LLM calls and parameter substitution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flow_steps: Vec<Value>,
}

// tokio Mutex so async tests can hold the guard across `.await` without Clippy `await_holding_lock`.
#[cfg(test)]
pub(crate) static TEST_SKILL_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Default directory for compiled deterministic skills (`data/skills` or `CUA_HUB_SKILLS_DIR`).
pub fn skills_dir() -> PathBuf {
    if let Ok(p) = std::env::var("CUA_HUB_SKILLS_DIR") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("data/skills")
}

fn validate_skill_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', '.', ' '])
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("invalid skill name `{name}`: expected `[A-Za-z0-9_-]+`");
    }
    Ok(trimmed)
}

fn replace_literals_in_value(
    value: &mut Value,
    bindings: &[(String, String)],
    used_params: &mut BTreeSet<String>,
) {
    match value {
        Value::String(s) => {
            for (param, literal) in bindings {
                if !literal.is_empty() && s.contains(literal.as_str()) {
                    *s = s.replace(literal.as_str(), &format!("{{{{{param}}}}}"));
                    used_params.insert(param.clone());
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                replace_literals_in_value(item, bindings, used_params);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                replace_literals_in_value(v, bindings, used_params);
            }
        }
        _ => {}
    }
}

fn substitute_vars_in_value(value: &mut Value, vars: &HashMap<String, String>) {
    match value {
        Value::String(s) => {
            for (k, v) in vars {
                let needle = format!("{{{{{k}}}}}");
                if s.contains(&needle) {
                    *s = s.replace(&needle, v);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                substitute_vars_in_value(item, vars);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                substitute_vars_in_value(v, vars);
            }
        }
        _ => {}
    }
}

/// Compile a recorded `steps.jsonl` trajectory into a parameterized [`CompiledSkill`].
pub fn compile_from_steps_jsonl(
    name: &str,
    run_dir: &Path,
    param_bindings: &[(String, String)],
) -> Result<CompiledSkill> {
    let name = validate_skill_name(name)?.to_string();
    let steps_path = run_dir.join("steps.jsonl");
    let raw = std::fs::read_to_string(&steps_path)
        .with_context(|| format!("read {}", steps_path.display()))?;

    let mut used_params = BTreeSet::new();
    let mut compiled = Vec::new();
    for (line_no, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("parse line {} of {}", line_no + 1, steps_path.display()))?;
        let mut action_val = rec
            .get("action")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing `action` on line {}", line_no + 1))?;
        let pre: Action = serde_json::from_value(action_val.clone())?;
        if matches!(
            pre,
            Action::Done { .. }
                | Action::Fail { .. }
                | Action::CallUser { .. }
                | Action::Screenshot
                | Action::Zoom { .. }
        ) {
            continue;
        }
        if !param_bindings.is_empty() {
            replace_literals_in_value(&mut action_val, param_bindings, &mut used_params);
        }
        let action: Action = serde_json::from_value(action_val)?;
        let index = rec["index"].as_u64().unwrap_or(line_no as u64) as usize;
        compiled.push(CompiledStep { index, action });
    }

    if compiled.is_empty() {
        bail!("no replayable actions found in {}", steps_path.display());
    }

    Ok(CompiledSkill {
        name,
        version: 1,
        created_at: chrono::Utc::now().to_rfc3339(),
        source_run: run_dir.display().to_string(),
        description: String::new(),
        target_app: String::new(),
        triggers: Vec::new(),
        params: used_params.into_iter().collect(),
        defaults: HashMap::new(),
        steps: compiled,
        flow_steps: Vec::new(),
    })
}

/// Compile a declarative `run_flow` JSON step sequence directly into a reusable
/// zero-LLM micro-skill under `data/skills/<name>.json`.
pub fn compile_from_flow_steps(
    name: &str,
    description: &str,
    steps: &[Value],
    param_bindings: &[(String, String)],
) -> Result<CompiledSkill> {
    let name = validate_skill_name(name)?.to_string();
    if steps.is_empty() {
        bail!("flow skill requires at least one step");
    }
    let mut used_params = BTreeSet::new();
    let mut compiled_flow = Vec::with_capacity(steps.len());
    for step in steps {
        let mut val = step.clone();
        if !param_bindings.is_empty() {
            replace_literals_in_value(&mut val, param_bindings, &mut used_params);
        }
        collect_template_params(&val, &mut used_params);
        compiled_flow.push(val);
    }
    Ok(CompiledSkill {
        name,
        version: 2,
        created_at: chrono::Utc::now().to_rfc3339(),
        source_run: "run_flow".to_string(),
        description: description.trim().to_string(),
        target_app: String::new(),
        triggers: Vec::new(),
        params: used_params.into_iter().collect(),
        defaults: HashMap::new(),
        steps: Vec::new(),
        flow_steps: compiled_flow,
    })
}

/// Find locally compiled micro-skills whose `target_app` matches the observed
/// window process/application name or title (case-insensitive).
pub fn find_matching_skills_for_app(app_or_title: &str) -> Vec<Value> {
    let needle = app_or_title.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let dir = skills_dir();
    let Ok(names) = list_skills(&dir) else {
        return Vec::new();
    };
    let mut matched = Vec::new();
    for name in names {
        let Ok(skill) = load_skill(&dir, &name) else {
            continue;
        };
        let target = skill.target_app.trim().to_ascii_lowercase();
        if !target.is_empty() && (needle.contains(&target) || target.contains(&needle)) {
            matched.push(serde_json::json!({
                "name": skill.name,
                "target_app": skill.target_app,
                "description": skill.description,
                "params": skill.params,
                "triggers": skill.triggers,
            }));
            if matched.len() >= 8 {
                break;
            }
        }
    }
    matched
}

fn collect_template_params(value: &Value, used_params: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            let mut rest = s.as_str();
            while let Some(start) = rest.find("{{") {
                rest = &rest[start + 2..];
                if let Some(end) = rest.find("}}") {
                    let key = rest[..end].trim();
                    if !key.is_empty()
                        && key
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    {
                        used_params.insert(key.to_string());
                    }
                    rest = &rest[end + 2..];
                } else {
                    break;
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_template_params(item, used_params);
            }
        }
        Value::Object(map) => {
            for (_, v) in map {
                collect_template_params(v, used_params);
            }
        }
        _ => {}
    }
}

pub fn delete_skill(dir: &Path, name: &str) -> Result<bool> {
    let name = validate_skill_name(name)?;
    let path = dir.join(format!("{name}.json"));
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path)?;
    Ok(true)
}

/// Render concrete `run_flow` JSON steps after validating required skill variables.
pub fn render_skill_flow_steps(
    skill: &CompiledSkill,
    vars: &HashMap<String, String>,
) -> Result<Vec<Value>> {
    let mut effective = skill.defaults.clone();
    for (k, v) in vars {
        effective.insert(k.clone(), v.clone());
    }
    for p in &skill.params {
        if !effective.contains_key(p) {
            bail!("missing required skill parameter `{p}`");
        }
    }
    let mut rendered = Vec::with_capacity(skill.flow_steps.len());
    for step in &skill.flow_steps {
        let mut val = step.clone();
        if !effective.is_empty() {
            substitute_vars_in_value(&mut val, &effective);
        }
        rendered.push(val);
    }
    Ok(rendered)
}

pub fn save_skill(dir: &Path, skill: &CompiledSkill) -> Result<PathBuf> {
    let name = validate_skill_name(&skill.name)?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{name}.json"));
    let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(skill)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

pub fn load_skill(dir: &Path, name: &str) -> Result<CompiledSkill> {
    let name = validate_skill_name(name)?;
    let path = dir.join(format!("{name}.json"));
    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("read skill {}", path.display()))?;
    serde_json::from_str(&raw).context("parse compiled skill JSON")
}

pub fn list_skills(dir: &Path) -> Result<Vec<String>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let p = entry?.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if !stem.starts_with('.') {
                    names.push(stem.to_string());
                }
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Render concrete [`Action`] sequence after validating all required skill parameters.
pub fn render_skill_actions(
    skill: &CompiledSkill,
    vars: &HashMap<String, String>,
) -> Result<Vec<Action>> {
    for p in &skill.params {
        if !vars.contains_key(p) {
            bail!("missing required skill parameter `--var {p}=...`");
        }
    }
    let mut actions = Vec::with_capacity(skill.steps.len());
    for step in &skill.steps {
        let mut val = serde_json::to_value(&step.action)?;
        if !vars.is_empty() {
            substitute_vars_in_value(&mut val, vars);
        }
        actions.push(serde_json::from_value(val)?);
    }
    Ok(actions)
}

/// Execute a compiled micro-skill deterministically in pure Rust (zero LLM calls).
pub async fn run_compiled_skill(
    name: &str,
    vars: &HashMap<String, String>,
    dry_run: bool,
    yes: bool,
    allow_high: bool,
) -> Result<()> {
    let dir = skills_dir();
    let skill = load_skill(&dir, name)?;
    if !skill.flow_steps.is_empty() {
        let rendered = render_skill_flow_steps(&skill, vars)?;
        println!(
            "skill `{}`: {} semantic flow steps (0 LLM tokens)",
            skill.name,
            rendered.len()
        );
        for (idx, st) in rendered.iter().enumerate() {
            println!("[{:02}] {}", idx, st);
        }
        if dry_run {
            return Ok(());
        }
        let res = crate::mcp::call_tool_direct(
            "run_flow",
            &serde_json::json!({
                "steps": rendered,
                "background_preferred": true,
            }),
        )
        .await;
        let text = res["content"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|p| p["text"].as_str())
            .unwrap_or("{}");
        println!("{text}");
        if res["isError"].as_bool().unwrap_or(false) {
            bail!("flow skill `{}` failed: {text}", skill.name);
        }
        return Ok(());
    }
    let actions = render_skill_actions(&skill, vars)?;

    println!(
        "skill `{}`: {} deterministic steps (0 LLM tokens)",
        skill.name,
        actions.len()
    );
    for (idx, action) in actions.iter().enumerate() {
        let desc = crate::runner::describe(action);
        println!("[{:02}] {} {}", idx, action.risk().as_str(), desc);
        if dry_run {
            continue;
        }
        if let Err(refused) =
            cua_core::policy::confirm(action.risk(), &desc, yes, allow_high, None).await
        {
            bail!("blocked at step {idx}: {refused}");
        }
        match action {
            Action::Wait { ms } => {
                tokio::time::sleep(std::time::Duration::from_millis(*ms)).await;
            }
            Action::RunCommand { command, shell, .. } => {
                let out = cua_io::run_command(command, *shell).await?;
                println!("      -> {}", out.to_note());
            }
            Action::InvokeElement { .. } | Action::SetElementValue { .. } => {
                let note = crate::runner::execute_semantic_action(action).await?;
                println!("      -> {note}");
            }
            other => {
                let act = other.clone();
                tokio::task::spawn_blocking(move || cua_io::apply(&act, 1.0))
                    .await
                    .context("skill input task panicked")??;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_save_load_and_render_skill_roundtrip() {
        let dir = std::env::temp_dir().join(format!("cua-skill-comp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run_dir = dir.join("run-01");
        std::fs::create_dir_all(&run_dir).unwrap();
        let steps = r#"{"index":0,"action":{"kind":"type","text":"alice@example.com","interval_ms":8}}
{"index":1,"action":{"kind":"key","combo":"Return"}}
{"index":2,"action":{"kind":"done","summary":"finished"}}
"#;
        std::fs::write(run_dir.join("steps.jsonl"), steps).unwrap();

        let skill = compile_from_steps_jsonl(
            "login-macro",
            &run_dir,
            &[("email".into(), "alice@example.com".into())],
        )
        .unwrap();
        assert_eq!(skill.params, vec!["email"]);
        assert_eq!(skill.steps.len(), 2);

        let skills_root = dir.join("skills");
        save_skill(&skills_root, &skill).unwrap();
        assert_eq!(list_skills(&skills_root).unwrap(), vec!["login-macro"]);
        let loaded = load_skill(&skills_root, "login-macro").unwrap();
        assert_eq!(loaded, skill);

        assert!(render_skill_actions(&loaded, &HashMap::new()).is_err());
        let mut vars = HashMap::new();
        vars.insert("email".into(), "bob@corp.test".into());
        let actions = render_skill_actions(&loaded, &vars).unwrap();
        assert_eq!(
            actions[0],
            Action::Type {
                text: "bob@corp.test".into(),
                interval_ms: 8
            }
        );
        assert!(validate_skill_name("../bad").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_matching_skills_for_app_filters_by_target_app() {
        let _lock = TEST_SKILL_ENV_LOCK.blocking_lock();
        let dir = std::env::temp_dir().join(format!(
            "cua-hub-test-matched-skills-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("CUA_HUB_SKILLS_DIR", &dir);

        let mut eplan = compile_from_flow_steps(
            "eplan_export",
            "Export BOM from EPLAN",
            &[serde_json::json!({"op": "key", "combo": "ctrl+e"})],
            &[],
        )
        .unwrap();
        eplan.target_app = "eplan".into();
        eplan.triggers = vec!["导出BOM".into()];
        save_skill(&dir, &eplan).unwrap();

        let mut notepad = compile_from_flow_steps(
            "notepad_save",
            "Save Notepad file",
            &[serde_json::json!({"op": "key", "combo": "ctrl+s"})],
            &[],
        )
        .unwrap();
        notepad.target_app = "notepad".into();
        save_skill(&dir, &notepad).unwrap();

        let matched = find_matching_skills_for_app("EPLAN Electric P8");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0]["name"], "eplan_export");
        assert!(find_matching_skills_for_app("calculator").is_empty());

        std::env::remove_var("CUA_HUB_SKILLS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
