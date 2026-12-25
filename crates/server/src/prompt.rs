//! System prompt assembly: agent prompt, spawnable agents, environment, instructions,
//! skills, MCP instructions. Built once per session and cached (stable bytes => prompt cache hits).

use ref_config::Config;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Instruction and skill files above this size are ignored.
const MAX_INSTRUCTION_BYTES: u64 = 512 * 1024;

/// Directory depth of an instruction glob walk.
const GLOB_MAX_DEPTH: usize = 8;

/// Files an instruction glob may match.
const GLOB_MAX_FILES: usize = 100;

/// Directory depth of a skill scan.
const SKILL_MAX_DEPTH: usize = 6;

/// Characters that make an instruction path a glob pattern.
const GLOB_CHARS: [char; 4] = ['*', '?', '[', '{'];

pub(crate) struct PromptInput<'a> {
    pub(crate) cfg: &'a Config,
    pub(crate) agent: &'a str,
    pub(crate) cwd: &'a Path,
    pub(crate) home: Option<&'a Path>,
    /// (server name, instructions) of connected MCP servers, sorted by name.
    pub(crate) mcp_instructions: Vec<(String, String)>,
}

pub(crate) fn build(inp: &PromptInput) -> Vec<String> {
    // No built-in base prompt: tool descriptions carry everything the model needs.
    let mut parts = Vec::new();
    let agent = inp.cfg.agents.get(inp.agent);
    if let Some(a) = agent
        && !a.prompt.trim().is_empty()
    {
        parts.push(a.prompt.trim().to_string());
    }
    if agent.is_some_and(|a| a.can_spawn) {
        let list: Vec<String> = inp
            .cfg
            .agents
            .values()
            .filter(|a| a.creatable && !a.hidden)
            .map(|a| format!("- {}: {}", a.name, one_line(&a.description)))
            .collect();
        if !list.is_empty() {
            parts.push(format!(
                "Agents available for create_session:\n{}",
                list.join("\n")
            ));
        }
    }
    // An explicit project root (mock mode) hides the repository the directory may lie in.
    let git = inp.cfg.project_root.is_none() && git_root(inp.cwd).is_some();
    parts.push(format!(
        "<env>\nWorking directory: {}\nPlatform: {}\nShell: bash\nGit repository: {}\n</env>",
        inp.cwd.display(),
        std::env::consts::OS,
        if git { "yes" } else { "no" }
    ));
    let instr = instructions(inp.cfg, inp.cwd, inp.home);
    if !instr.is_empty() {
        parts.push(
            instr
                .iter()
                .map(|(p, c)| format!("Instructions from: {}\n{}", p.display(), c.trim_end()))
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
    }
    let skills = skills(inp.cfg, inp.cwd, inp.home);
    if !skills.is_empty() {
        let mut s = String::from("<available_skills>\n");
        for sk in &skills {
            s.push_str(&format!(
                "<skill name=\"{}\" path=\"{}\">{}</skill>\n",
                xml_escape(&sk.name),
                xml_escape(&sk.path.display().to_string()),
                xml_escape(&one_line(&sk.description))
            ));
        }
        s.push_str("</available_skills>\nWhen a task matches a skill, read its SKILL.md first and follow it.");
        parts.push(s);
    }
    for (name, text) in &inp.mcp_instructions {
        parts.push(format!(
            "<mcp_instructions server=\"{}\">\n{}\n</mcp_instructions>",
            xml_escape(name),
            text.trim()
        ));
    }
    parts
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn git_root(cwd: &Path) -> Option<PathBuf> {
    let mut d = Some(cwd);
    while let Some(x) = d {
        if x.join(".git").exists() {
            return Some(x.to_path_buf());
        }
        d = x.parent();
    }
    None
}

/// Directories from the project root down to cwd: `project_root` if set, else the git root,
/// else cwd.
fn project_dirs(cwd: &Path, project_root: Option<&Path>) -> Vec<PathBuf> {
    let root = project_root
        .map(Path::to_path_buf)
        .or_else(|| git_root(cwd))
        .unwrap_or_else(|| cwd.to_path_buf());
    let mut dirs = Vec::new();
    let mut d = Some(cwd);
    while let Some(x) = d {
        dirs.push(x.to_path_buf());
        if x == root {
            break;
        }
        d = x.parent();
    }
    dirs.reverse();
    dirs
}

fn read_text(p: &Path) -> Option<String> {
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", p.display());
            return None;
        }
    };
    if !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_INSTRUCTION_BYTES {
        tracing::warn!(
            "ignoring {}: larger than {MAX_INSTRUCTION_BYTES} bytes",
            p.display()
        );
        return None;
    }
    match std::fs::read_to_string(p) {
        Ok(s) => Some(s).filter(|s| !s.trim().is_empty()),
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", p.display());
            None
        }
    }
}

/// Instruction files in order: global, project (root -> cwd), configured.
pub(crate) fn instructions(
    cfg: &Config,
    cwd: &Path,
    home: Option<&Path>,
) -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let push = |p: PathBuf, out: &mut Vec<(PathBuf, String)>| {
        let canon = std::fs::canonicalize(&p).unwrap_or(p.clone());
        if out
            .iter()
            .any(|(q, _)| std::fs::canonicalize(q).unwrap_or(q.clone()) == canon)
        {
            return;
        }
        if let Some(t) = read_text(&p) {
            out.push((p, t));
        }
    };
    if let Some(h) = home {
        push(h.join(".config/opencode/AGENTS.md"), &mut out);
        push(h.join(".config/ref/AGENTS.md"), &mut out);
    }
    for d in project_dirs(cwd, cfg.project_root.as_deref()) {
        let a = d.join("AGENTS.md");
        if a.is_file() {
            push(a, &mut out);
        } else {
            push(d.join("CLAUDE.md"), &mut out);
        }
    }
    for pat in &cfg.instructions {
        if pat.starts_with("http://") || pat.starts_with("https://") {
            continue;
        }
        let expanded = crate::util::expand_home(pat, home);
        let abs = cwd.join(expanded);
        let s = abs.to_string_lossy().to_string();
        if !s.contains(GLOB_CHARS) {
            push(abs, &mut out);
            continue;
        }
        for p in glob_files(&s) {
            push(p, &mut out);
        }
    }
    out
}

/// Canonical paths of all instruction files loaded into the system prompt.
pub(crate) fn instruction_paths(cfg: &Config, cwd: &Path, home: Option<&Path>) -> HashSet<PathBuf> {
    instructions(cfg, cwd, home)
        .into_iter()
        .map(|(p, _)| dunce::canonicalize(&p).unwrap_or(p))
        .collect()
}

/// Expand an absolute glob pattern into matching files (sorted).
fn glob_files(pattern: &str) -> Vec<PathBuf> {
    let glob = match globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!("invalid instructions pattern {pattern}: {e}");
            return Vec::new();
        }
    };
    let m = glob.compile_matcher();
    // Base directory = longest prefix without glob characters.
    let idx = pattern.find(GLOB_CHARS).unwrap_or(pattern.len());
    let base = match pattern[..idx].rfind('/') {
        Some(i) => &pattern[..i.max(1)],
        None => "/",
    };
    let mut out: Vec<PathBuf> = ignore::WalkBuilder::new(base)
        .max_depth(Some(GLOB_MAX_DEPTH))
        .hidden(false)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
        .filter(|p| m.is_match(p))
        .take(GLOB_MAX_FILES)
        .collect();
    out.sort();
    out
}

#[derive(Debug, Clone)]
struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

/// Discover skills (later roots override earlier ones by name), sorted by name.
fn skills(cfg: &Config, cwd: &Path, home: Option<&Path>) -> Vec<Skill> {
    let mut roots: Vec<PathBuf> = Vec::new();
    // 1. Global: ~/.claude/skills, ~/.agents/skills, then global config dirs (opencode -> ref).
    if let Some(h) = home {
        roots.push(h.join(".claude/skills"));
        roots.push(h.join(".agents/skills"));
    }
    for d in &cfg.global_config_dirs {
        roots.push(d.join("skill"));
        roots.push(d.join("skills"));
    }
    // 2. Project (root -> cwd): .claude -> .agents -> .opencode -> .ref.
    let pdirs = project_dirs(cwd, cfg.project_root.as_deref());
    for d in &pdirs {
        roots.push(d.join(".claude/skills"));
        roots.push(d.join(".agents/skills"));
        for sub in [".opencode", ".ref"] {
            let c = d.join(sub);
            roots.push(c.join("skill"));
            roots.push(c.join("skills"));
        }
    }
    // 3. Explicit `skills` / `skills.paths` from config.
    roots.extend(cfg.skill_paths.iter().cloned());
    // Keep the LAST (highest-priority) occurrence when the same root appears in multiple tiers
    // (e.g. cwd == $HOME or $OPENCODE_CONFIG_DIR pointing at a project `.opencode`).
    let mut deduped = Vec::new();
    for r in roots.into_iter().rev() {
        if r.is_dir() && !deduped.contains(&r) {
            deduped.push(r);
        }
    }
    deduped.reverse();
    let mut by_name: BTreeMap<String, Skill> = BTreeMap::new();
    for r in deduped {
        for s in scan_skills(&r) {
            by_name.insert(s.name.clone(), s);
        }
    }
    by_name.into_values().collect()
}

fn scan_skills(root: &Path) -> Vec<Skill> {
    let mut out = Vec::new();
    let mut queue = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = queue.pop() {
        let file = dir.join("SKILL.md");
        if file.is_file() {
            if let Some(s) = parse_skill(&file) {
                out.push(s);
            }
            continue;
        }
        if depth >= SKILL_MAX_DEPTH {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                !n.starts_with('.') && n != "node_modules" && p.is_dir()
            })
            .collect();
        subs.sort();
        subs.reverse();
        for s in subs {
            queue.push((s, depth + 1));
        }
    }
    out
}

fn parse_skill(file: &Path) -> Option<Skill> {
    let text = read_text(file)?;
    let (fm, _) = ref_config::split_frontmatter(&text);
    let description = fm
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if description.is_empty() {
        return None;
    }
    if fm.get("disable-model-invocation").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let dir_name = file
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("skill");
    let name = fm
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(dir_name)
        .to_string();
    let path = std::fs::canonicalize(file).unwrap_or(file.to_path_buf());
    Some(Skill {
        name,
        description,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_parts_and_skills() {
        let dir = std::env::temp_dir().join(format!("ref-prompt-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("sub/.agents/skills/foo")).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(dir.join("sub/CLAUDE.md"), "sub rules").unwrap();
        std::fs::write(
            dir.join("sub/.agents/skills/foo/SKILL.md"),
            "---\nname: foo\ndescription: Does foo things\n---\nbody",
        )
        .unwrap();
        let cwd = dir.join("sub");
        let mut cfg = Config::default();
        cfg.agents.insert(
            "build".into(),
            ref_config::AgentConfig {
                name: "build".into(),
                can_spawn: true,
                creatable: true,
                description: "Builder".into(),
                ..Default::default()
            },
        );
        let parts = build(&PromptInput {
            cfg: &cfg,
            agent: "build",
            cwd: &cwd,
            home: None,
            mcp_instructions: vec![],
        });
        let all = parts.join("\n---\n");
        assert!(all.contains("- build: Builder"));
        assert!(all.contains("Git repository: yes"));
        assert!(!all.contains("Today's date:"));
        let ri = all.find("root rules").unwrap();
        let si = all.find("sub rules").unwrap();
        assert!(ri < si);
        assert!(all.contains("<skill name=\"foo\""));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn agent_list_ignores_display_description() {
        let dir = std::env::temp_dir().join(format!("ref-disp-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let mut cfg = Config::default();
        cfg.agents.insert(
            "build".into(),
            ref_config::AgentConfig {
                name: "build".into(),
                can_spawn: true,
                creatable: true,
                description: "Builder".into(),
                display_description: Some("Shown to users".into()),
                ..Default::default()
            },
        );
        let parts = build(&PromptInput {
            cfg: &cfg,
            agent: "build",
            cwd: &dir,
            home: None,
            mcp_instructions: vec![],
        });
        let _ = std::fs::remove_dir_all(dir);
        let all = parts.join("\n");
        assert!(all.contains("- build: Builder"));
        assert!(!all.contains("Shown to users"));
    }

    #[test]
    fn instructions_stop_at_an_explicit_project_root() {
        let dir = std::env::temp_dir().join(format!("ref-root-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "outer rules").unwrap();
        std::fs::write(dir.join("inner/AGENTS.md"), "inner rules").unwrap();
        let cwd = dir.join("inner");

        let texts = |cfg: &Config| -> String {
            let found = instructions(cfg, &cwd, None);
            found.into_iter().map(|(_, text)| text).collect()
        };
        assert!(
            texts(&Config::default()).contains("outer rules"),
            "git root"
        );
        let cfg = Config {
            project_root: Some(cwd.clone()),
            ..Config::default()
        };
        let text = texts(&cfg);
        assert!(
            text.contains("inner rules") && !text.contains("outer rules"),
            "{text}"
        );
    }

    #[test]
    fn skills_priority_layers_and_global_cwd() {
        let dir =
            std::env::temp_dir().join(format!("ref-skills-prio-{}", crate::util::random_hex(8)));
        let home = dir.join("home");
        let g_oc = home.join(".config/opencode");
        let g_ref = home.join(".config/ref");
        let proj = dir.join("proj");
        let sub = proj.join("sub");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::create_dir_all(&g_oc).unwrap();
        std::fs::create_dir_all(&g_ref).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        let write_skill = |base: &Path, name: &str, desc: &str| {
            let p = base.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(
                p.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {desc}\n---\nbody"),
            )
            .unwrap();
        };

        // Global tier: ref > opencode > .agents > .claude.
        write_skill(&home.join(".claude/skills"), "g-only", "from global claude");
        write_skill(&home.join(".agents/skills"), "g-only", "from global agents");
        write_skill(&g_oc.join("skills"), "g-only", "from global opencode");
        write_skill(&g_ref.join("skills"), "g-only", "from global ref");

        write_skill(&home.join(".claude/skills"), "g-oc", "from global claude");
        write_skill(&home.join(".agents/skills"), "g-oc", "from global agents");
        write_skill(&g_oc.join("skills"), "g-oc", "from global opencode");

        write_skill(&home.join(".claude/skills"), "g-ag", "from global claude");
        write_skill(&home.join(".agents/skills"), "g-ag", "from global agents");

        write_skill(&home.join(".claude/skills"), "g-cl", "from global claude");

        // Project .claude overrides global ~/.config/ref.
        write_skill(
            &g_ref.join("skills"),
            "proj-beats-global",
            "from global ref",
        );
        write_skill(
            &proj.join(".claude/skills"),
            "proj-beats-global",
            "from proj claude",
        );

        // Project tier: ref > opencode > .agents > .claude, and child overrides parent.
        write_skill(&proj.join(".claude/skills"), "p-tier", "from proj claude");
        write_skill(&proj.join(".agents/skills"), "p-tier", "from proj agents");
        write_skill(
            &proj.join(".opencode/skills"),
            "p-tier",
            "from proj opencode",
        );
        write_skill(&proj.join(".ref/skills"), "p-tier", "from proj ref");

        write_skill(
            &proj.join(".ref/skills"),
            "sub-beats-parent",
            "from proj ref",
        );
        write_skill(
            &sub.join(".claude/skills"),
            "sub-beats-parent",
            "from sub claude",
        );

        // Explicit cfg.skill_paths overrides project .ref/skills.
        let explicit_dir = dir.join("explicit_skills");
        write_skill(&proj.join(".ref/skills"), "explicit-wins", "from proj ref");
        write_skill(&sub.join(".ref/skills"), "explicit-wins", "from sub ref");
        write_skill(&explicit_dir, "explicit-wins", "from explicit");
        std::fs::write(
            proj.join("ref.json"),
            serde_json::json!({"skills": [explicit_dir]}).to_string(),
        )
        .unwrap();

        let globals = [g_oc.clone(), g_ref.clone()];
        let cfg = ref_config::load_in(Some(&home), &globals, None, &sub, &|_| None);
        let found: BTreeMap<String, String> = skills(&cfg, &sub, Some(&home))
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();

        assert_eq!(found["g-only"], "from global ref");
        assert_eq!(found["g-oc"], "from global opencode");
        assert_eq!(found["g-ag"], "from global agents");
        assert_eq!(found["g-cl"], "from global claude");
        assert_eq!(found["proj-beats-global"], "from proj claude");
        assert_eq!(found["p-tier"], "from proj ref");
        assert_eq!(found["sub-beats-parent"], "from sub claude");
        assert_eq!(found["explicit-wins"], "from explicit");

        // cwd == ~/.config/ref still loads global ~/.config/ref/skills.
        let cfg_in_gref = ref_config::load_in(Some(&home), &globals, None, &g_ref, &|_| None);
        let found_in_gref: BTreeMap<String, String> = skills(&cfg_in_gref, &g_ref, Some(&home))
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        assert_eq!(found_in_gref["g-only"], "from global ref");
        assert_eq!(found_in_gref["g-oc"], "from global opencode");

        // Duplicate root dedup keeps the LAST (highest-priority) occurrence:
        // 1) cwd == $HOME with no git root: project ~/.claude/skills and ~/.agents/skills
        //    keep their project-tier order above global ~/.config/ref/skills.
        let cfg_in_home = ref_config::load_in(Some(&home), &globals, None, &home, &|_| None);
        let found_in_home: BTreeMap<String, String> = skills(&cfg_in_home, &home, Some(&home))
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        assert_eq!(found_in_home["g-only"], "from global agents");
        assert_eq!(found_in_home["g-cl"], "from global claude");

        // 2) $OPENCODE_CONFIG_DIR pointing at <proj>/.opencode keeps its project-tier priority
        // above <proj>/.claude/skills.
        write_skill(&proj.join(".claude/skills"), "dup-oc", "from proj claude");
        write_skill(
            &proj.join(".opencode/skills"),
            "dup-oc",
            "from proj opencode",
        );
        let globals_dup_oc = [proj.join(".opencode"), g_ref.clone()];
        let cfg_dup_oc = ref_config::load_in(Some(&home), &globals_dup_oc, None, &proj, &|_| None);
        let found_dup_oc: BTreeMap<String, String> = skills(&cfg_dup_oc, &proj, Some(&home))
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect();
        assert_eq!(found_dup_oc["dup-oc"], "from proj opencode");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
