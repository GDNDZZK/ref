//! Integration-style tests for loading (use temp dirs, never the real home config).

use crate::*;
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "ref-config-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir(p.canonicalize().unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The global opencode config file in the fixture, relative to the temp dir.
const GLOBAL_CONFIG: &str = "home/.config/opencode/opencode.json";

/// Test fixture: `<tmp>/home` (home + `.config/opencode`, `.config/ref`), `<tmp>/proj` (git root).
struct Fx {
    t: TempDir,
    env: HashMap<String, String>,
}

impl Fx {
    fn new() -> Fx {
        let t = TempDir::new();
        fs::create_dir_all(t.path().join("home/.config/opencode")).unwrap();
        fs::create_dir_all(t.path().join("proj/.git")).unwrap();
        Fx {
            t,
            env: HashMap::new(),
        }
    }

    fn home(&self) -> PathBuf {
        self.t.path().join("home")
    }

    fn proj(&self) -> PathBuf {
        self.t.path().join("proj")
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        self.t.write(rel, content)
    }

    fn write_global_config(&self, json: &str) -> PathBuf {
        self.write(GLOBAL_CONFIG, json)
    }

    fn load_at(&self, cwd: &Path) -> Config {
        let home = self.home();
        let globals = [home.join(".config/opencode"), home.join(".config/ref")];
        let env = |k: &str| self.env.get(k).cloned();
        load_with(Some(&home), &globals, cwd, &env)
    }

    fn load(&self) -> Config {
        self.load_at(&self.proj())
    }
}

#[test]
fn empty_config_has_builtins() {
    let fx = Fx::new();
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.default_agent, "build");
    let names: Vec<_> = c.agents.keys().cloned().collect();
    assert_eq!(
        names,
        ["build", "compaction", "explore", "general", "plan", "ref"]
    );
    let build = &c.agents["build"];
    assert!(build.can_spawn && build.creatable);
    assert!(!c.agents["plan"].can_spawn);
    let ref_agent = &c.agents["ref"];
    assert_eq!(ref_agent.mode, "all");
    assert!(ref_agent.creatable && !ref_agent.can_spawn);
    assert!(c.providers.is_empty());
    assert_eq!(c.retry_max_delay, 600);
    assert!(c.retry_respect_headers);
    assert!(c.retry_respect_body_fields);
    assert!(c.retry_parse_error_text);
    assert!(c.images_auto_resize);
    assert!(c.compaction.auto);
    assert_eq!(c.update, UpdateConfig::default());
    assert!(c.config_dirs.contains(&fx.home().join(".config/opencode")));
    assert!(c.config_dirs.contains(&fx.proj()));
    assert!(
        c.global_config_dirs
            .contains(&fx.home().join(".config/opencode"))
    );
    assert!(!c.global_config_dirs.contains(&fx.proj()));
}

#[test]
fn providers_models_variants_images() {
    let fx = Fx::new();
    fx.write_global_config(r#"{
  // comment
  "model": "zc/claude",
  "small_model": "hc/gpt-5.5",
  "provider": {
    "zc": {
      "npm": "@ai-sdk/anthropic",
      "name": "ZeroCat",
      "options": {"baseURL": "https://zero.cat/v1", "apiKey": "sk-test", "headers": {"X-A": "1"}, "timeout": 1000},
      "models": {
        "claude": {"name": "Claude", "attachment": true, "reasoning": true,
                   "limit": {"context": 1000000, "output": 128000, "compact": 500000},
                   "temperature": true,
                   "variants": {"high": {"reasoningEffort": "high"}, "off": {"disabled": true}}}
      }
    },
    "hc": {
      "npm": "@ai-sdk/openai-compatible",
      "options": {"baseUrl": "https://hc/v1", "apiKey": "{env:HC_KEY}"},
      "models": {
        "gpt-5.5": {"id": "gpt-5.5-wire", "thinking": true, "temperature": 0.3, "top_p": 0.9,
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                    "options": {"store": false}, "headers": {"X-M": "m"}},
        "text-only": {}
      }
    },
  },
}"#,
    );
    let mut fx = fx;
    fx.env.insert("HC_KEY".into(), "from-env".into());
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.model, ModelRef::parse("zc/claude"));
    assert_eq!(c.small_model.as_ref().unwrap().key(), "hc/gpt-5.5");

    let zc = &c.providers["zc"];
    assert_eq!(zc.name, "ZeroCat");
    assert_eq!(zc.npm.as_deref(), Some("@ai-sdk/anthropic"));
    assert_eq!(zc.base_url.as_deref(), Some("https://zero.cat/v1"));
    assert_eq!(zc.api_key.as_deref(), Some("sk-test"));
    assert_eq!(zc.headers["X-A"], "1");
    assert_eq!(zc.options.get("timeout"), Some(&serde_json::json!(1000)));
    assert!(!zc.options.contains_key("apiKey") && !zc.options.contains_key("baseURL"));
    let m = &zc.models["claude"];
    assert_eq!((m.context, m.output, m.input), (1_000_000, 128_000, 0));
    assert_eq!(m.compact_at, Some(500_000));
    assert!(m.images && m.reasoning);
    assert_eq!(
        m.temperature, None,
        "temperature: true is a capability flag"
    );
    assert_eq!(m.variants.keys().collect::<Vec<_>>(), ["high"]);
    assert_eq!(m.variants["high"]["reasoningEffort"], "high");

    let hc = &c.providers["hc"];
    assert_eq!(hc.name, "hc");
    assert_eq!(hc.base_url.as_deref(), Some("https://hc/v1"));
    assert_eq!(hc.api_key.as_deref(), Some("from-env"));
    let g = &hc.models["gpt-5.5"];
    assert_eq!(g.id, "gpt-5.5-wire");
    assert_eq!(g.name, "gpt-5.5");
    assert!(g.images && g.reasoning);
    assert_eq!(g.temperature, Some(0.3));
    assert_eq!(g.top_p, Some(0.9));
    assert_eq!(g.headers["X-M"], "m");
    assert_eq!(g.options["store"], false);
    let t = &hc.models["text-only"];
    assert!(!t.images && !t.reasoning && t.context == 0);

    let (p, m) = c.model(&ModelRef::parse("hc/gpt-5.5").unwrap()).unwrap();
    assert_eq!((p.id.as_str(), m.key.as_str()), ("hc", "gpt-5.5"));
    assert_eq!(c.default_model_for("build").unwrap().key(), "zc/claude");
}

#[test]
fn api_key_from_env_list_and_conventional() {
    let mut fx = Fx::new();
    fx.write_global_config(r#"{"provider": {
            "a": {"npm": "@ai-sdk/openai-compatible", "env": ["EMPTY_KEY", "A_KEY"], "models": {"m": {}}},
            "b": {"npm": "@ai-sdk/anthropic", "models": {"m": {}}},
            "c": {"npm": "@ai-sdk/openai", "options": {"apiKey": "{env:MISSING}"}, "models": {"m": {}}}
        }}"#,
    );
    fx.env.insert("EMPTY_KEY".into(), "".into());
    fx.env.insert("A_KEY".into(), "ka".into());
    fx.env.insert("ANTHROPIC_API_KEY".into(), "kb".into());
    fx.env.insert("OPENAI_API_KEY".into(), "kc".into());
    let c = fx.load();
    assert_eq!(c.providers["a"].api_key.as_deref(), Some("ka"));
    assert_eq!(c.providers["b"].api_key.as_deref(), Some("kb"));
    assert_eq!(c.providers["c"].api_key.as_deref(), Some("kc"));
    // Built-in catalog entries are added for env keys of unconfigured providers.
    assert!(c.providers.contains_key("anthropic"));
    assert!(c.providers.contains_key("openai"));
    assert!(!c.providers.contains_key("deepseek"));
}

#[test]
fn builtin_catalog_only_with_env() {
    let mut fx = Fx::new();
    assert!(fx.load().providers.is_empty());
    fx.env.insert("DEEPSEEK_API_KEY".into(), "k".into());
    fx.env.insert("OPENAI_API_KEY".into(), "k2".into());
    let c = fx.load();
    let ds = &c.providers["deepseek"];
    assert_eq!(ds.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
    assert_eq!(ds.api.as_deref(), Some("chat"));
    assert_eq!(ds.api_key.as_deref(), Some("k"));
    assert!(ds.models.contains_key("deepseek-chat") && ds.models["deepseek-reasoner"].reasoning);
    let oa = &c.providers["openai"];
    assert_eq!(oa.npm.as_deref(), Some("@ai-sdk/openai"));
    assert_eq!(
        oa.models["gpt-5"].variants.keys().collect::<Vec<_>>(),
        ["high", "low", "medium"]
    );

    // A configured provider with the same id is not replaced.
    fx.write_global_config(r#"{"provider": {"deepseek": {"models": {"custom": {}}}}}"#);
    let c = fx.load();
    let ds = &c.providers["deepseek"];
    assert_eq!(ds.models.keys().collect::<Vec<_>>(), ["custom"]);
    // ...but known defaults (base url, env key) still apply.
    assert_eq!(ds.base_url.as_deref(), Some("https://api.deepseek.com/v1"));
    assert_eq!(ds.api_key.as_deref(), Some("k"));
}

#[test]
fn substitution_env_and_file() {
    let mut fx = Fx::new();
    fx.write(
        "home/.config/opencode/prompts/rev.md",
        "  Review carefully.\n\n",
    );
    fx.write("home/secret.txt", "tok\n");
    fx.write_global_config(r#"{
          "agent": {"rev": {"prompt": "{file:./prompts/rev.md}", "description": "by {env:WHO}{env:NOPE}!"}},
          "mcp": {"s": {"url": "https://x", "headers": {"Authorization": "Bearer {file:~/secret.txt}"}},
                  "bad": {"url": "https://y", "headers": {"A": "{file:./missing.txt}"}}}
        }"#,
    );
    fx.env.insert("WHO".into(), "me".into());
    let c = fx.load();
    assert_eq!(c.agents["rev"].prompt, "Review carefully.");
    assert_eq!(c.agents["rev"].description, "by me!");
    match &c.mcp["s"] {
        McpConfig::Remote { headers, .. } => assert_eq!(headers["Authorization"], "Bearer tok"),
        _ => panic!(),
    }
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    assert!(c.warnings[0].contains("missing.txt"));
}

// Bug: a `~/` entry in two layers was listed twice, because the second layer compared the
// unexpanded entry with the already expanded one from the first layer.
#[test]
fn home_instruction_in_two_layers_is_listed_once() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"instructions": ["~/a.md"]}"#);
    fx.write("proj/opencode.json", r#"{"instructions": ["~/a.md"]}"#);

    let c = fx.load();
    let expected = fx.home().join("a.md").to_string_lossy().into_owned();
    assert_eq!(c.instructions, [expected]);
}

// Bug: the string form `"instructions": "~/a.md"` skipped the `~` expansion that the array form
// gets, so the entry stayed unexpanded and did not match the same entry given as an array.
#[test]
fn home_instruction_in_string_form_is_expanded() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"instructions": "~/a.md"}"#);
    fx.write("proj/opencode.json", r#"{"instructions": ["~/a.md"]}"#);

    let c = fx.load();
    let expected = fx.home().join("a.md").to_string_lossy().into_owned();
    assert_eq!(c.instructions, [expected]);
}

#[test]
fn merge_order_and_project_walk() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"model": "a/global", "tui": {"theme": "x", "keep": 1}, "instructions": ["g.md"],
            "provider": {"p": {"options": {"baseURL": "https://g"}, "models": {"m1": {}, "m2": {}}}}}"#,
    );
    fx.write("home/.config/ref/ref.json", r#"{"small_model": "a/small"}"#);
    fx.write(
        "proj/opencode.json",
        r#"{"model": "a/root", "tui": {"theme": "y"}, "provider": {"p": {"models": {"m3": {}}}}}"#,
    );
    fx.write(
        "proj/.opencode/opencode.jsonc",
        r#"{"default_agent": "plan",}"#,
    );
    fx.write(
        "proj/sub/ref.json",
        r#"{"model": "a/sub", "instructions": ["s.md"]}"#,
    );
    fx.write(
        "proj/sub/.ref/ref.jsonc",
        r#"{"retry": {"max_delay": 30}, "images": {"auto_resize": false}}"#,
    );
    fx.write("proj/other/opencode.json", r#"{"model": "a/other"}"#);
    // Above the git root: ignored.
    fx.write("opencode.json", r#"{"model": "a/outside"}"#);

    let c = fx.load_at(&fx.proj().join("sub"));
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.model.unwrap().key(), "a/sub");
    assert_eq!(c.small_model.unwrap().key(), "a/small");
    assert_eq!(c.default_agent, "plan");
    assert_eq!(c.retry_max_delay, 30);
    assert!(!c.images_auto_resize);
    assert_eq!(c.tui, serde_json::json!({"theme": "y", "keep": 1}));
    assert_eq!(c.instructions, ["g.md", "s.md"]);
    let p = &c.providers["p"];
    assert_eq!(p.models.keys().collect::<Vec<_>>(), ["m1", "m2", "m3"]);
    assert_eq!(p.base_url.as_deref(), Some("https://g"));
    assert!(c.config_dirs.contains(&fx.proj().join(".opencode")));
    assert!(c.config_dirs.contains(&fx.proj().join("sub/.ref")));
    assert!(!c.config_dirs.contains(&fx.proj().join("other")));

    let c = fx.load_at(&fx.proj());
    assert_eq!(c.model.unwrap().key(), "a/root");
}

#[test]
fn no_git_root_uses_only_cwd() {
    let t = TempDir::new();
    t.write("opencode.json", r#"{"model": "a/up"}"#);
    t.write("work/opencode.json", r#"{"small_model": "a/s"}"#);
    let env = |_: &str| None;
    let c = load_with(None, &[], &t.path().join("work"), &env);
    assert_eq!(c.model, None);
    assert_eq!(c.small_model.unwrap().key(), "a/s");
}

#[test]
fn parse_errors_become_warnings() {
    let fx = Fx::new();
    fx.write_global_config("{ \"model\": ");
    fx.write("proj/opencode.json", "[1, 2]");
    fx.write(
        "proj/.opencode/opencode.json",
        r#"{"permission": {"bash": "maybe"}, "model": 5}"#,
    );
    let c = fx.load();
    assert_eq!(c.warnings.len(), 4, "{:?}", c.warnings);
    // Windows paths mix `\` and `/`; compare with one separator.
    assert!(c.warnings[0].replace('\\', "/").contains(GLOBAL_CONFIG));
    assert!(c.warnings.iter().any(|w| w.contains("JSON object")));
    assert!(c.warnings.iter().any(|w| w.contains("maybe")));
}

#[test]
fn compaction_agent_builtin_and_overrides() {
    let fx = Fx::new();
    let c = fx.load();
    let a = &c.agents[COMPACTION_AGENT];
    assert!(a.hidden && !a.creatable && !a.can_spawn);
    assert_eq!(a.prompt, COMPACTION_PROMPT);
    assert!(a.model.is_none() && a.variant.is_none());

    // JSON override of model / variant / options keeps the built-in prompt and flags.
    fx.write_global_config(
        r#"{"agent": {"compaction": {"model": "p/small", "variant": "low", "options": {"k": 1}}}}"#,
    );
    let c = fx.load();
    let a = &c.agents[COMPACTION_AGENT];
    assert_eq!(a.model.as_ref().unwrap().key(), "p/small");
    assert_eq!(a.variant.as_deref(), Some("low"));
    assert_eq!(a.options["k"], 1);
    assert_eq!(a.prompt, COMPACTION_PROMPT);
    assert!(a.hidden && !a.creatable);

    // Markdown agent file replaces the prompt.
    fx.write(
        "proj/.opencode/agent/compaction.md",
        "---\ntemperature: 0.1\n---\nSummarize tersely.\n",
    );
    let c = fx.load();
    let a = &c.agents[COMPACTION_AGENT];
    assert_eq!(a.prompt.trim(), "Summarize tersely.");
    assert_eq!(a.temperature, Some(0.1));
    assert_eq!(a.model.as_ref().unwrap().key(), "p/small");
    assert_eq!(c.default_agent, "build");
}

#[test]
fn agents_merge_and_disable() {
    let fx = Fx::new();
    fx.write_global_config(r##"{"agent": {
            "build": {"model": "p/m", "variant": "high", "temperature": 0.2, "reasoningEffort": "low",
                      "options": {"x": 1}},
            "general": {"disable": true},
            "rev": {"description": "Reviewer", "mode": "subagent", "permission": {"edit": "deny"},
                    "spawn": true, "creatable": false, "color": "#00ff00", "hidden": true,
                    "delay": {"bash": 4}},
            "plain": {}
        },
        "mode": {"old": {"prompt": "legacy"}}}"##,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    let b = &c.agents["build"];
    assert_eq!(b.description, "Default agent with full tool access.");
    assert!(b.can_spawn, "unspecified fields keep built-in values");
    assert_eq!(b.temperature, Some(0.2));
    assert_eq!(b.options["x"], 1);
    assert_eq!(b.options["reasoningEffort"], "low");
    let dm = c.default_model_for("build").unwrap();
    assert_eq!(
        (dm.key().as_str(), dm.variant.as_deref()),
        ("p/m", Some("high"))
    );
    assert!(!c.agents.contains_key("general"));
    let r = &c.agents["rev"];
    assert_eq!(r.description, "Reviewer");
    assert_eq!(r.mode, "subagent");
    assert!(r.can_spawn && !r.creatable && r.hidden);
    assert_eq!(r.color.as_deref(), Some("#00ff00"));
    assert_eq!(r.delay, vec![("bash".to_string(), 4.0)]);
    let p = &c.agents["plain"];
    assert!(p.creatable && !p.can_spawn && p.model.is_none());
    assert_eq!(c.agents["old"].mode, "primary");
    assert_eq!(c.agents["old"].prompt, "legacy");
    assert!(c.default_model_for("plain").is_none());
}

#[test]
fn markdown_agents_and_commands() {
    let fx = Fx::new();
    fx.write(
        "home/.config/opencode/agent/review.md",
        "---\ndescription: Reviews code\nmode: subagent\nmodel: p/m\ntemperature: 0.1\nreasoningEffort: high\n\
         permission:\n  edit: deny\n  bash:\n    \"*\": ask\n    \"git diff\": allow\n\
         tools:\n  webfetch: false\ndelay:\n  bash: 1.5\ncan_spawn: true\n---\nYou review code.\n",
    );
    fx.write(
        "home/.config/opencode/agents/team/lead.md",
        "Lead prompt only.",
    );
    fx.write(
        "proj/.opencode/agents/review.md",
        "---\ndescription: Project reviewer\n---\nProject prompt.",
    );
    fx.write("proj/.ref/modes/fast.md", "---\nmode: subagent\n---\nFast.");
    fx.write(
        "proj/.opencode/command/test.md",
        "---\ndescription: Run tests\nagent: build\nmodel: p/m\n---\nRun the tests for $ARGUMENTS\n",
    );
    fx.write("proj/.ref/commands/git/sum.md", "Summarize $1");
    fx.write(
        "proj/opencode.json",
        r#"{"command": {"hello": {"template": "Say hi", "description": "greet"}, "bad": {}}}"#,
    );
    let c = fx.load();
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    assert!(c.warnings[0].contains("command.bad"));

    let r = &c.agents["review"];
    assert_eq!(r.description, "Project reviewer");
    assert_eq!(r.prompt, "Project prompt.");
    assert_eq!(r.mode, "subagent", "frontmatter fields merged across files");
    assert_eq!(r.model.as_ref().unwrap().key(), "p/m");
    assert_eq!(r.temperature, Some(0.1));
    assert_eq!(r.options["reasoningEffort"], "high");
    assert!(r.can_spawn);
    assert_eq!(r.delay, vec![("bash".to_string(), 1.5)]);
    assert_eq!(c.permission_for("review", "edit", "a.rs"), Action::Deny);
    assert_eq!(c.permission_for("review", "bash", "ls"), Action::Ask);
    assert_eq!(
        c.permission_for("review", "bash", "git diff"),
        Action::Allow
    );
    assert_eq!(c.permission_for("review", "webfetch", ""), Action::Deny);
    assert!(c.tool_disabled("review", "webfetch"));

    assert_eq!(c.agents["team/lead"].prompt, "Lead prompt only.");
    assert_eq!(c.agents["fast"].mode, "primary");

    let t = &c.commands["test"];
    assert_eq!(t.description, "Run tests");
    assert_eq!(t.agent.as_deref(), Some("build"));
    assert_eq!(t.model.as_ref().unwrap().key(), "p/m");
    assert_eq!(t.template, "Run the tests for $ARGUMENTS");
    assert_eq!(c.commands["git/sum"].template, "Summarize $1");
    assert_eq!(c.commands["hello"].template, "Say hi");
}

#[test]
fn agent_display_description() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{"agent": {
            "build": {"display_description": "Builder UI"},
            "rev": {"description": "For model", "display_description": "For users"},
            "blank": {"description": "Only", "display_description": "  "},
            "cleared": {"display_description": "Global"},
            "nulled": {"display_description": "Global"}
        }}"#,
    );
    fx.write(
        "proj/opencode.json",
        r#"{"agent": {"cleared": {"display_description": ""}, "nulled": {"display_description": null}}}"#,
    );
    fx.write(
        "proj/.ref/agents/md.md",
        "---\ndescription: Md model\ndisplay_description: Md users\n---\nBody",
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);

    let build = &c.agents["build"];
    assert_eq!(build.description, "Default agent with full tool access.");
    assert_eq!(build.display_description.as_deref(), Some("Builder UI"));

    let rev = &c.agents["rev"];
    assert_eq!(rev.description, "For model");
    assert_eq!(rev.display_description.as_deref(), Some("For users"));
    assert!(
        !rev.options.contains_key("display_description"),
        "not a model option"
    );

    assert_eq!(c.agents["blank"].display_description, None);
    assert_eq!(
        c.agents["cleared"].display_description,
        None,
        "project \"\" clears global"
    );
    assert_eq!(
        c.agents["nulled"].display_description,
        None,
        "project null clears global"
    );

    let md = &c.agents["md"];
    assert_eq!(md.description, "Md model");
    assert_eq!(md.display_description.as_deref(), Some("Md users"));
}

#[test]
fn permission_precedence() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"tools": {"webfetch": false, "bash": false}, "permission": {"bash": "ask", "*": "allow"}}"#,
    );
    fx.write(
        "proj/opencode.json",
        r#"{"permission": {"bash": {"*": "ask", "git *": "allow", "rm *": "deny"}},
            "agent": {"build": {"permission": {"bash": {"git push*": "ask"}}},
                      "ro": {"tools": {"bash": false}}}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    // `*: allow` comes after the legacy tools map, so it re-enables webfetch globally.
    assert_eq!(c.permission_for("build", "webfetch", ""), Action::Allow);
    assert_eq!(c.permission_for("build", "bash", "ls"), Action::Ask);
    assert_eq!(
        c.permission_for("build", "bash", "git status"),
        Action::Allow
    );
    assert_eq!(
        c.permission_for("build", "bash", "git push origin"),
        Action::Ask
    );
    assert_eq!(c.permission_for("build", "bash", "rm -rf x"), Action::Deny);
    assert_eq!(c.permission_for("nobody", "bash", "git log"), Action::Allow);
    // Agent rules override global ones.
    assert_eq!(c.permission_for("ro", "bash", "git log"), Action::Deny);
    assert!(c.tool_disabled("ro", "bash"));
    assert!(!c.tool_disabled("build", "bash"));
    // Built-in plan agent only allows Markdown edits even though global allows everything.
    assert_eq!(c.permission_for("plan", "edit", "x"), Action::Deny);
    assert_eq!(c.permission_for("plan", "write", "x"), Action::Deny);
    assert_eq!(c.permission_for("plan", "edit", "PLAN.md"), Action::Allow);
    assert_eq!(c.permission_for("plan", "delete", "PLAN.md"), Action::Deny);
    assert_eq!(c.permission_for("plan", "bash", "rm -rf x"), Action::Ask);
    assert_eq!(c.permission_for("plan", "read", "x"), Action::Allow);
    assert!(c.tool_disabled("explore", "edit"));
}

#[test]
fn plan_markdown_only_permissions() {
    let allowed_paths = [
        "PLAN.md",
        "plans/0.2.8/M1.md",
        "docs/plan.md",
        "/abs/README.MD",
        ".md",
    ];
    let denied_non_md_paths = [
        "src/main.rs",
        "Cargo.toml",
        "PLAN.md.rs",
        "PLAN.mdx",
        "x.Md",
        "",
    ];
    let denied_escalation_paths = [
        ".ref/agents/plan.md",
        "proj/.ref/commands/x.md",
        ".claude/skills/foo/SKILL.md",
        ".opencode/agents/a.md",
        ".agents/skills/s/SKILL.md",
        "/home/u/.config/ref/agents/p.md",
        "AGENTS.md",
        "sub/AGENTS.md",
        "CLAUDE.md",
        "sub/CLAUDE.md",
        "SKILL.md",
        r"a\b\AGENTS.md",
        r".ref\agents\plan.md",
    ];

    for global_cfg in [None, Some(r#"{"permission": "allow"}"#)] {
        let fx = Fx::new();
        if let Some(cfg) = global_cfg {
            fx.write_global_config(cfg);
        }
        let c = fx.load();
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        for tool in ["edit", "write"] {
            for path in allowed_paths {
                assert_eq!(
                    c.permission_for("plan", tool, path),
                    Action::Allow,
                    "{tool} {path}"
                );
            }
            for path in denied_non_md_paths {
                assert_eq!(
                    c.permission_for("plan", tool, path),
                    Action::Deny,
                    "{tool} {path}"
                );
            }
            for path in denied_escalation_paths {
                assert_eq!(
                    c.permission_for("plan", tool, path),
                    Action::Deny,
                    "{tool} {path}"
                );
            }
        }
        assert_eq!(c.permission_for("plan", "delete", "PLAN.md"), Action::Deny);
        assert_eq!(
            c.permission_for("plan", "delete", "src/main.rs"),
            Action::Deny
        );
        assert!(!c.tool_disabled("plan", "edit"));
        assert!(!c.tool_disabled("plan", "write"));
        assert!(c.tool_disabled("plan", "delete"));
        assert_eq!(c.permission_for("plan", "bash", "git status"), Action::Ask);
    }

    let fx = Fx::new();
    fx.write_global_config(r#"{"agent": {"plan": {"permission": {"edit": "deny"}}}}"#);
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert!(c.tool_disabled("plan", "edit"));
    assert!(c.tool_disabled("plan", "write"));
    assert!(c.tool_disabled("plan", "delete"));
}

#[test]
fn global_permission_string() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"permission": "ask"}"#);
    let c = fx.load();
    assert_eq!(c.permission_for("build", "anything", ""), Action::Ask);
    assert_eq!(c.permission_for("plan", "edit", "x"), Action::Deny);
}

#[test]
fn delay_precedence() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{"delay": {"*": 1, "bash": 3, "mcp_*": 2},
            "agent": {"slow": {"delay": {"bash": 10}}, "fast": {"delay": {"*": 0}}}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.delay_for("build", "bash"), 3.0);
    assert_eq!(c.delay_for("build", "read"), 1.0);
    assert_eq!(c.delay_for("build", "mcp_search"), 2.0);
    assert_eq!(c.delay_for("slow", "bash"), 10.0);
    assert_eq!(c.delay_for("slow", "read"), 1.0);
    assert_eq!(c.delay_for("fast", "bash"), 0.0);
    assert_eq!(c.delay_for("unknown", "bash"), 3.0);
}

#[test]
fn compaction_thresholds() {
    let fx = Fx::new();
    let c = fx.load();
    assert_eq!(c.compaction.recommend_tokens(100_000, None), 60_000);
    assert_eq!(c.compaction.recommend_tokens(100_000, Some(42)), 42);
    assert_eq!(c.compaction.auto_tokens(100_000, None), 90_000);

    fx.write_global_config(
        r#"{"compaction": {"auto": false, "recommend": 50000, "threshold": 0.8}}"#,
    );
    let c = fx.load();
    assert!(!c.compaction.auto);
    assert_eq!(c.compaction.recommend_tokens(200_000, None), 50_000);
    assert_eq!(
        c.compaction.recommend_tokens(10_000, None),
        10_000,
        "absolute capped at window"
    );
    assert_eq!(c.compaction.auto_tokens(200_000, None), 160_000);
}

#[test]
fn model_threshold_overrides_the_global_one() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{"compaction": {"threshold": 0.8},
            "provider": {"p": {"models": {
              "ratio": {"limit": {"context": 200000, "threshold": 0.5}},
              "tokens": {"limit": {"context": 1000000, "threshold": 250000, "compact": 100000}},
              "plain": {"limit": {"context": 200000}},
              "bad": {"limit": {"context": 200000, "threshold": -1}}}}}}"#,
    );
    let c = fx.load();
    let model = |key: &str| &c.providers["p"].models[key];
    let auto = |key: &str| {
        let m = model(key);
        c.compaction.auto_tokens(m.context, m.threshold)
    };
    assert_eq!(auto("ratio"), 100_000, "fraction of the window");
    assert_eq!(auto("tokens"), 250_000, "absolute tokens");
    assert_eq!(auto("plain"), 160_000, "falls back to the global threshold");
    assert_eq!(auto("bad"), 160_000, "an invalid value is ignored");
    // `limit.compact` only moves the recommended point.
    let tokens = model("tokens");
    let recommend = c
        .compaction
        .recommend_tokens(tokens.context, tokens.compact_at);
    assert_eq!(recommend, 100_000);
    assert_eq!(model("ratio").compact_at, None);
}

#[test]
fn explicit_project_root_hides_the_directories_above() {
    let fx = Fx::new();
    fx.write("proj/opencode.json", r#"{"model": "outer/model"}"#);
    fx.write(
        "proj/pkg/opencode.json",
        r#"{"small_model": "inner/model"}"#,
    );
    let pkg = fx.proj().join("pkg");

    // Without a root the git worktree (proj) is the top: both files count.
    let c = fx.load_at(&pkg);
    assert_eq!(c.model, ModelRef::parse("outer/model"));
    assert_eq!(c.small_model, ModelRef::parse("inner/model"));
    assert_eq!(c.project_root, None);

    let home = fx.home();
    let globals = [home.join(".config/opencode")];
    let env = |_: &str| None;
    let c = load_in(Some(&home), &globals, Some(&pkg), &pkg, &env);
    assert_eq!(c.model, None, "proj/opencode.json is above the root");
    assert_eq!(c.small_model, ModelRef::parse("inner/model"));
    assert_eq!(c.project_root, Some(pkg));
}

#[test]
fn mcp_parsing() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"mcp": {
            "loc": {"type": "local", "command": ["npx", "-y", "srv"], "environment": {"A": "1"},
                    "cwd": "tools", "timeout": 5000},
            "inferred": {"command": ["srv"], "env": {"B": "2"}, "enabled": false},
            "rem": {"type": "remote", "url": "https://x/mcp", "headers": {"H": "v"}, "oauth": false},
            "url-only": {"url": "https://y"},
            "toggle": {"enabled": false},
            "broken": {"type": "local"}
        }}"#,
    );
    let c = fx.load();
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    assert_eq!(
        c.mcp.keys().collect::<Vec<_>>(),
        ["inferred", "loc", "rem", "url-only"]
    );
    match &c.mcp["loc"] {
        McpConfig::Local {
            command,
            environment,
            cwd,
            enabled,
            timeout_ms,
        } => {
            assert_eq!(command, &["npx", "-y", "srv"]);
            assert_eq!(environment["A"], "1");
            assert_eq!(cwd.as_deref(), Some("tools"));
            assert!(*enabled);
            assert_eq!(*timeout_ms, Some(5000));
        }
        _ => panic!(),
    }
    match &c.mcp["inferred"] {
        McpConfig::Local { environment, .. } => assert_eq!(environment["B"], "2"),
        _ => panic!(),
    }
    assert!(!c.mcp["inferred"].enabled());
    match &c.mcp["rem"] {
        McpConfig::Remote { url, headers, .. } => {
            assert_eq!(url, "https://x/mcp");
            assert_eq!(headers["H"], "v");
        }
        _ => panic!(),
    }
    assert!(matches!(c.mcp["url-only"], McpConfig::Remote { .. }));
}

#[test]
fn skills_paths() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"skills": ["~/sk", "./rel"]}"#);
    fx.write("proj/opencode.json", r#"{"skills": {"paths": ["more"]}}"#);
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(
        c.skill_paths,
        vec![
            fx.home().join("sk"),
            fx.home().join(".config/opencode/./rel"),
            fx.proj().join("more")
        ]
    );
}

/// Manual sanity check against the real user config. Prints no secrets.
/// Run: `cargo test -p ref-config -- --ignored --nocapture real_config_sanity`
#[test]
#[ignore]
fn real_config_sanity() {
    let c = Config::load(&std::env::current_dir().unwrap());
    for (id, p) in &c.providers {
        let img = p.models.values().filter(|m| m.images).count();
        let rsn = p.models.values().filter(|m| m.reasoning).count();
        let var: usize = p.models.values().map(|m| m.variants.len()).sum();
        println!(
            "provider {id}: npm={:?} models={} images={img} reasoning={rsn} variants={var} key={} ids={:?}",
            p.npm,
            p.models.len(),
            if p.api_key.is_some() { "set" } else { "none" },
            p.models.keys().collect::<Vec<_>>()
        );
    }
    println!(
        "model={:?} small_model={:?}",
        c.model.as_ref().map(|m| m.key()),
        c.small_model.as_ref().map(|m| m.key())
    );
    println!(
        "agents={} {:?} default={}",
        c.agents.len(),
        c.agents.keys().collect::<Vec<_>>(),
        c.default_agent
    );
    println!("mcp={:?}", c.mcp.keys().collect::<Vec<_>>());
    println!(
        "permission rules={} commands={}",
        c.permission.rules.len(),
        c.commands.len()
    );
    println!("config_dirs={:?}", c.config_dirs);
    println!("warnings={:?}", c.warnings);
}

fn tool_state(c: &Config, agent: &str, tool: &str) -> (bool, Action) {
    (
        c.tool_disabled(agent, tool),
        c.permission_for(agent, tool, ""),
    )
}

fn question_state(c: &Config, agent: &str) -> (bool, Action) {
    tool_state(c, agent, "question")
}

#[test]
fn question_is_allowed_for_build_and_plan_only() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"agent": {"helper": {"mode": "subagent"}}}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "build"), (false, Action::Allow));
    assert_eq!(question_state(&c, "plan"), (false, Action::Allow));
    assert_eq!(question_state(&c, "ref"), (false, Action::Allow));
    for denied in ["general", "explore", "compaction", "helper"] {
        assert_eq!(question_state(&c, denied), (true, Action::Deny), "{denied}");
    }
}

#[test]
fn reload_config_and_mcp_status_are_allowed_for_ref_only_by_default() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"agent": {"helper": {"mode": "subagent"}}}"#);
    let c = fx.load();
    for tool in ["reload_config", "mcp_status", "ref_update"] {
        assert_eq!(
            tool_state(&c, "ref", tool),
            (false, Action::Allow),
            "{tool}"
        );
        for denied in [
            "build",
            "plan",
            "general",
            "explore",
            "compaction",
            "helper",
        ] {
            assert_eq!(
                tool_state(&c, denied, tool),
                (true, Action::Deny),
                "{denied} {tool}"
            );
        }
    }
    for read_action in ["status", "check", "releases", "notes"] {
        assert_eq!(
            c.permission_for("ref", "ref_update", read_action),
            Action::Allow,
            "ref ref_update {read_action}"
        );
    }
    assert_eq!(
        c.permission_for("ref", "ref_update", "apply"),
        Action::Ask,
        "ref ref_update apply requires confirmation by default"
    );
    for denied in [
        "build",
        "plan",
        "general",
        "explore",
        "compaction",
        "helper",
    ] {
        assert_eq!(
            c.permission_for(denied, "ref_update", "apply"),
            Action::Deny,
            "{denied} ref_update apply"
        );
    }
    assert!(c.agents["ref"].prompt.contains("ref_update"));
    assert!(c.agents["ref"].prompt.contains("action=\"apply\""));

    fx.write_global_config(
        r#"{"permission": {"reload_config": "allow", "mcp_status": "deny", "ref_update": "deny"}}"#,
    );
    let c = fx.load();
    assert_eq!(
        tool_state(&c, "build", "reload_config"),
        (false, Action::Allow)
    );
    assert_eq!(tool_state(&c, "ref", "mcp_status"), (true, Action::Deny));
    assert_eq!(tool_state(&c, "ref", "ref_update"), (true, Action::Deny));
    assert_eq!(c.permission_for("ref", "ref_update", "apply"), Action::Deny);

    fx.write_global_config(
        r#"{
            "permission": {"mcp_status": "deny"},
            "agent": {
                "build": {"permission": {"reload_config": "allow", "mcp_status": "ask", "ref_update": "ask"}},
                "ref": {"permission": {"reload_config": "deny", "ref_update": "deny"}}
            }
        }"#,
    );
    let c = fx.load();
    assert_eq!(
        tool_state(&c, "build", "reload_config"),
        (false, Action::Allow)
    );
    assert_eq!(tool_state(&c, "build", "mcp_status"), (false, Action::Ask));
    assert_eq!(tool_state(&c, "build", "ref_update"), (false, Action::Ask));
    assert_eq!(tool_state(&c, "ref", "reload_config"), (true, Action::Deny));
    assert_eq!(tool_state(&c, "ref", "mcp_status"), (true, Action::Deny));
    assert_eq!(tool_state(&c, "ref", "ref_update"), (true, Action::Deny));
    assert_eq!(c.permission_for("ref", "ref_update", "apply"), Action::Deny);
    assert_eq!(
        c.permission_for("build", "ref_update", "apply"),
        Action::Ask
    );

    fx.write_global_config(
        r#"{"agent": {"ref": {"permission": {"ref_update": {"apply": "allow"}}}}}"#,
    );
    let c = fx.load();
    assert_eq!(
        c.permission_for("ref", "ref_update", "status"),
        Action::Allow
    );
    assert_eq!(
        c.permission_for("ref", "ref_update", "apply"),
        Action::Allow
    );
    assert_eq!(
        c.permission_for("build", "ref_update", "apply"),
        Action::Deny
    );
}

#[test]
fn a_global_question_rule_applies_to_every_agent() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"permission": {"question": "allow"}}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "general"), (false, Action::Allow));
    fx.write_global_config(r#"{"permission": {"question": "deny"}}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "build"), (true, Action::Deny));
    fx.write_global_config(r#"{"permission": "allow"}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "explore"), (false, Action::Allow));
}

#[test]
fn an_agent_rule_for_question_wins() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{"agent": {
            "general": {"permission": {"question": "allow"}},
            "build": {"permission": {"question": "deny"}},
            "plan": {"permission": {"question": "ask"}}
        }}"#,
    );
    let c = fx.load();
    assert_eq!(question_state(&c, "general"), (false, Action::Allow));
    assert_eq!(question_state(&c, "build"), (true, Action::Deny));
    assert_eq!(question_state(&c, "plan"), (false, Action::Ask));
}

#[test]
fn global_pattern_only_question_rule_disables_defaults() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{
            "permission": {"question": {"ask-*": "allow"}},
            "agent": {"helper": {"mode": "subagent"}}
        }"#,
    );
    let c = fx.load();
    for agent in ["build", "explore", "helper"] {
        assert_eq!(question_state(&c, agent), (false, Action::Allow), "{agent}");
        assert!(
            !c.agents[agent]
                .permission
                .rules
                .iter()
                .any(|r| r.tool == "question"),
            "unexpected inserted question rule for {agent}"
        );
    }

    // Regression: wildcard ask / deny / global "*" still behave as before, and agent rules win.
    fx.write_global_config(r#"{"permission": {"question": {"*": "ask"}}}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "explore"), (false, Action::Ask));
    assert_eq!(question_state(&c, "build"), (false, Action::Ask));

    fx.write_global_config(r#"{"permission": {"*": "allow"}}"#);
    let c = fx.load();
    assert_eq!(question_state(&c, "explore"), (false, Action::Allow));
    assert_eq!(question_state(&c, "build"), (false, Action::Allow));

    fx.write_global_config(
        r#"{
            "permission": {"question": {"ask-*": "allow"}},
            "agent": {"helper": {"mode": "subagent", "permission": {"question": "deny"}}}
        }"#,
    );
    let c = fx.load();
    assert_eq!(question_state(&c, "helper"), (true, Action::Deny));
    assert_eq!(question_state(&c, "explore"), (false, Action::Allow));
}

#[test]
fn malformed_values_clamps_and_missing_home_emit_warnings() {
    let fx = Fx::new();
    fx.write_global_config(
        r#"{
            "skills": 123,
            "disabled_providers": [1],
            "delay": -1,
            "compaction": {"recommend": 0, "threshold": -0.5},
            "tools": {"bash": "nope"},
            "provider": {
                "p": {
                    "options": "bad",
                    "models": {
                        "m": {
                            "options": 5,
                            "headers": {"x": [1]},
                            "variants": {"v": 1},
                            "limit": {"threshold": 0}
                        }
                    }
                }
            },
            "agent": {"build": {"options": "bad"}},
            "mcp": {"s": {"type": "local", "command": 123}}
        }"#,
    );
    let c = fx.load();
    for expected in [
        "skills: expected",
        "disabled_providers[0]: expected a string",
        "delay: expected a non-negative",
        "compaction.recommend: expected a positive",
        "compaction.threshold: expected a positive",
        "tools.bash: expected a boolean",
        "provider.p.options: expected an object",
        "provider.p.models.m.options: expected an object",
        "provider.p.models.m.headers.x: expected",
        "provider.p.models.m.variants.v: expected an object",
        "provider.p.models.m.limit.threshold: expected a positive",
        "agent.build.options: expected an object",
        "mcp.s.command: expected",
    ] {
        assert!(
            c.warnings.iter().any(|w| w.contains(expected)),
            "missing {expected:?} in {:?}",
            c.warnings
        );
    }
    assert!(c.delay.is_empty());

    // CORE-195: unexpandable ~ warns when home is None.
    fx.write_global_config(r#"{"instructions": ["~/a.md"], "skills": ["~/sk"]}"#);
    let env = |_: &str| None;
    let c_no_home = load_with(
        None,
        &[fx.home().join(".config/opencode")],
        &fx.proj(),
        &env,
    );
    assert!(
        c_no_home
            .warnings
            .iter()
            .filter(|w| w.contains("no home directory"))
            .count()
            >= 2,
        "{:?}",
        c_no_home.warnings
    );

    // CORE-192: current_dir error warns when cwd is relative.
    let mut ctx = crate::load::Ctx {
        home: None,
        env: &env,
        warnings: Vec::new(),
    };
    let dirs = crate::load::project_dirs_with(&mut ctx, Path::new("rel"), None, || {
        Err(std::io::Error::other("cwd gone"))
    });
    assert_eq!(dirs, vec![PathBuf::from("rel")]);
    assert!(
        ctx.warnings
            .iter()
            .any(|w| w.contains("cannot read current directory")),
        "{:?}",
        ctx.warnings
    );
}

#[test]
fn project_config_files_lists_layers_and_excludes_global_dirs() {
    let fx = Fx::new();
    let global_ref = fx.home().join(".config/ref");
    fs::create_dir_all(&global_ref).unwrap();
    fx.write("home/.config/ref/ref.json", "{}");
    let p_oc = fx.write("proj/opencode.json", "{}");
    let p_ref_dir = fx.write("proj/.ref/ref.jsonc", "{}");
    let sub_ref = fx.write("proj/sub/ref.json", "{}");
    let sub = fx.proj().join("sub");
    let globals = [fx.home().join(".config/opencode"), global_ref.clone()];

    let found = project_config_files(Some(&fx.home()), &globals, None, &sub);
    assert_eq!(found, vec![p_oc, p_ref_dir, sub_ref]);

    let in_global =
        project_config_files(Some(&fx.home()), &globals, Some(&global_ref), &global_ref);
    assert!(in_global.is_empty());
}

#[test]
fn retry_hint_toggles_default_override_and_warn_on_non_bool() {
    let def = Config::default();
    assert!(def.retry_respect_headers);
    assert!(def.retry_respect_body_fields);
    assert!(def.retry_parse_error_text);

    let fx = Fx::new();
    fx.write_global_config(
        r#"{"retry": {"respect_headers": false, "respect_body_fields": true, "parse_error_text": false}}"#,
    );
    fx.write(
        "proj/.ref/ref.json",
        r#"{"retry": {"respect_body_fields": false}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert!(!c.retry_respect_headers);
    assert!(!c.retry_respect_body_fields);
    assert!(!c.retry_parse_error_text);

    fx.write_global_config(
        r#"{"retry": {"respect_headers": "no", "respect_body_fields": 0, "parse_error_text": []}}"#,
    );
    fx.write("proj/.ref/ref.json", "{}");
    let c = fx.load();
    assert!(c.retry_respect_headers);
    assert!(c.retry_respect_body_fields);
    assert!(c.retry_parse_error_text);
    for expected in [
        "retry.respect_headers must be true or false",
        "retry.respect_body_fields must be true or false",
        "retry.parse_error_text must be true or false",
    ] {
        assert!(
            c.warnings.iter().any(|w| w.contains(expected)),
            "missing {expected:?} in {:?}",
            c.warnings
        );
    }
}

#[test]
fn provider_proxy_parsing_and_validation() {
    let mut fx = Fx::new();
    fx.env
        .insert("ENV_PROXY".into(), "socks5://127.0.0.1:1080".into());
    fx.write_global_config(
        r#"{
            "provider": {
                "unset": {},
                "p_null": {"options": {"proxy": null}},
                "p_empty": {"options": {"proxy": "   "}},
                "p_system": {"options": {"proxy": "System"}},
                "p_false": {"options": {"proxy": false}},
                "p_none": {"options": {"proxy": "NONE"}},
                "p_direct": {"options": {"proxy": "Direct"}},
                "p_http": {"options": {"proxy": "  http://127.0.0.1:8080  "}},
                "p_https": {"options": {"proxy": "https://user:pass@proxy.example.com:8443/"}},
                "p_socks4": {"options": {"proxy": "socks4://127.0.0.1:1080"}},
                "p_socks4a": {"options": {"proxy": "socks4a://127.0.0.1:1080"}},
                "p_socks5": {"options": {"proxy": "socks5://127.0.0.1:1080"}},
                "p_socks5h": {"options": {"proxy": "socks5h://user:pass@[::1]:1080"}},
                "p_env": {"options": {"proxy": "{env:ENV_PROXY}"}},
                "p_env_missing": {"options": {"proxy": "{env:MISSING_PROXY}"}},
                "bad_true": {"options": {"proxy": true}},
                "bad_num": {"options": {"proxy": 8080}},
                "bad_obj": {"options": {"proxy": {"url": "http://127.0.0.1:8080"}}},
                "bad_scheme": {"options": {"proxy": "ftp://alice:s3cr3t@127.0.0.1:21"}},
                "bad_host": {"options": {"proxy": "http://"}},
                "bad_port": {"options": {"proxy": "http://127.0.0.1:70000"}},
                "bad_ipv6": {"options": {"proxy": "socks5://[::1"}},
                "bad_no_scheme": {"options": {"proxy": "127.0.0.1:8080"}},
                "bad_space": {"options": {"proxy": "http://bad host:8080"}}
            }
        }"#,
    );
    let c = fx.load();

    assert_eq!(c.providers["unset"].proxy, ProxyConfig::System);
    assert_eq!(c.providers["p_null"].proxy, ProxyConfig::System);
    assert_eq!(c.providers["p_empty"].proxy, ProxyConfig::System);
    assert_eq!(c.providers["p_system"].proxy, ProxyConfig::System);
    assert_eq!(c.providers["p_false"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_none"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_direct"].proxy, ProxyConfig::Direct);
    assert_eq!(
        c.providers["p_http"].proxy,
        ProxyConfig::Custom("http://127.0.0.1:8080".into())
    );
    assert_eq!(
        c.providers["p_https"].proxy,
        ProxyConfig::Custom("https://user:pass@proxy.example.com:8443/".into())
    );
    assert_eq!(
        c.providers["p_socks4"].proxy,
        ProxyConfig::Custom("socks4://127.0.0.1:1080".into())
    );
    assert_eq!(
        c.providers["p_socks4a"].proxy,
        ProxyConfig::Custom("socks4a://127.0.0.1:1080".into())
    );
    assert_eq!(
        c.providers["p_socks5"].proxy,
        ProxyConfig::Custom("socks5://127.0.0.1:1080".into())
    );
    assert_eq!(
        c.providers["p_socks5h"].proxy,
        ProxyConfig::Custom("socks5h://user:pass@[::1]:1080".into())
    );
    assert_eq!(
        c.providers["p_env"].proxy,
        ProxyConfig::Custom("socks5://127.0.0.1:1080".into())
    );
    assert_eq!(c.providers["p_env_missing"].proxy, ProxyConfig::System);

    for p in c.providers.values() {
        assert!(
            !p.options.contains_key("proxy"),
            "proxy should be removed from options for {}",
            p.id
        );
    }

    for id in [
        "bad_true",
        "bad_num",
        "bad_obj",
        "bad_scheme",
        "bad_host",
        "bad_port",
        "bad_ipv6",
        "bad_no_scheme",
        "bad_space",
    ] {
        assert!(
            matches!(c.providers[id].proxy, ProxyConfig::Invalid(_)),
            "expected Invalid for {id}, got {:?}",
            c.providers[id].proxy
        );
        let prefix = format!("provider.{id}.options.proxy:");
        assert!(
            c.warnings.iter().any(|w| w.contains(&prefix)),
            "expected warning for {id} in {:?}",
            c.warnings
        );
    }
    assert!(
        !c.warnings.iter().any(|w| w.contains("s3cr3t")),
        "warnings must not leak proxy password: {:?}",
        c.warnings
    );
}

#[test]
fn top_level_proxy_parsing_and_validation() {
    // Unset defaults to System without warnings.
    let fx = Fx::new();
    let c = fx.load();
    assert_eq!(c.proxy, ProxyConfig::System);
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);

    for (json, expected) in [
        (r#"{"proxy": null}"#, ProxyConfig::System),
        (r#"{"proxy": ""}"#, ProxyConfig::System),
        (r#"{"proxy": "   "}"#, ProxyConfig::System),
        (r#"{"proxy": "System"}"#, ProxyConfig::System),
        (r#"{"proxy": false}"#, ProxyConfig::Direct),
        (r#"{"proxy": "NONE"}"#, ProxyConfig::Direct),
        (r#"{"proxy": "Direct"}"#, ProxyConfig::Direct),
        (
            r#"{"proxy": "  http://127.0.0.1:8080  "}"#,
            ProxyConfig::Custom("http://127.0.0.1:8080".into()),
        ),
        (
            r#"{"proxy": "socks5h://user:pass@[::1]:1080"}"#,
            ProxyConfig::Custom("socks5h://user:pass@[::1]:1080".into()),
        ),
        (r#"{"proxy": "{env:MISSING_PROXY}"}"#, ProxyConfig::System),
    ] {
        let fx = Fx::new();
        fx.write_global_config(json);
        let c = fx.load();
        assert_eq!(c.proxy, expected, "{json}");
        assert!(c.warnings.is_empty(), "{json}: {:?}", c.warnings);
    }

    // Env substitution resolves to Custom.
    let mut fx = Fx::new();
    fx.env
        .insert("GLOBAL_PROXY".into(), "socks5://127.0.0.1:1080".into());
    fx.write_global_config(r#"{"proxy": "{env:GLOBAL_PROXY}"}"#);
    let c = fx.load();
    assert_eq!(
        c.proxy,
        ProxyConfig::Custom("socks5://127.0.0.1:1080".into())
    );
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);

    // Invalid top-level values produce Invalid + warning and never leak credentials.
    for json in [
        r#"{"proxy": true}"#,
        r#"{"proxy": 8080}"#,
        r#"{"proxy": {"url": "http://127.0.0.1:8080"}}"#,
        r#"{"proxy": "inherit"}"#,
        r#"{"proxy": "ftp://alice:s3cr3t@127.0.0.1:21"}"#,
        r#"{"proxy": "http://"}"#,
        r#"{"proxy": "127.0.0.1:8080"}"#,
    ] {
        let fx = Fx::new();
        fx.write_global_config(json);
        let c = fx.load();
        assert!(
            matches!(c.proxy, ProxyConfig::Invalid(_)),
            "expected Invalid for {json}, got {:?}",
            c.proxy
        );
        assert!(
            c.warnings.iter().any(|w| w.starts_with("proxy:")),
            "expected top-level proxy warning for {json}, got {:?}",
            c.warnings
        );
        assert!(
            !c.warnings.iter().any(|w| w.contains("s3cr3t")),
            "warnings must not leak proxy password for {json}: {:?}",
            c.warnings
        );
    }
}

#[test]
fn provider_proxy_inherits_top_level_and_allows_overrides() {
    // Top-level Custom inherited by unset/null/empty/inherit/missing-env and catalog providers.
    let mut fx = Fx::new();
    fx.env.insert("OPENAI_API_KEY".into(), "sk-test".into());
    fx.write_global_config(
        r#"{
            "proxy": "socks5h://127.0.0.1:1080",
            "provider": {
                "unset": {},
                "p_null": {"options": {"proxy": null}},
                "p_empty": {"options": {"proxy": "   "}},
                "p_inherit": {"options": {"proxy": "Inherit"}},
                "p_env_missing": {"options": {"proxy": "{env:MISSING_PROXY}"}},
                "p_system": {"options": {"proxy": "system"}},
                "p_none": {"options": {"proxy": "none"}},
                "p_direct": {"options": {"proxy": "direct"}},
                "p_false": {"options": {"proxy": false}},
                "p_custom": {"options": {"proxy": "http://127.0.0.1:8080"}}
            }
        }"#,
    );
    let c = fx.load();
    let expected_global = ProxyConfig::Custom("socks5h://127.0.0.1:1080".into());
    assert_eq!(c.proxy, expected_global);
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    for id in [
        "unset",
        "p_null",
        "p_empty",
        "p_inherit",
        "p_env_missing",
        "openai",
    ] {
        assert_eq!(c.providers[id].proxy, expected_global, "{id}");
    }
    assert_eq!(c.providers["p_system"].proxy, ProxyConfig::System);
    assert_eq!(c.providers["p_none"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_direct"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_false"].proxy, ProxyConfig::Direct);
    assert_eq!(
        c.providers["p_custom"].proxy,
        ProxyConfig::Custom("http://127.0.0.1:8080".into())
    );

    // Top-level Direct inherited, with explicit system override.
    let fx = Fx::new();
    fx.write_global_config(
        r#"{
            "proxy": "direct",
            "provider": {
                "unset": {},
                "p_inherit": {"options": {"proxy": "inherit"}},
                "p_system": {"options": {"proxy": "system"}}
            }
        }"#,
    );
    let c = fx.load();
    assert_eq!(c.proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["unset"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_inherit"].proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p_system"].proxy, ProxyConfig::System);

    // Top-level Invalid propagates to inheriting providers while explicit overrides still work.
    let fx = Fx::new();
    fx.write_global_config(
        r#"{
            "proxy": "ftp://alice:s3cr3t@127.0.0.1:21",
            "provider": {
                "unset": {},
                "p_null": {"options": {"proxy": null}},
                "p_inherit": {"options": {"proxy": "inherit"}},
                "p_direct": {"options": {"proxy": "none"}},
                "p_custom": {"options": {"proxy": "http://127.0.0.1:9090"}}
            }
        }"#,
    );
    let c = fx.load();
    assert!(matches!(c.proxy, ProxyConfig::Invalid(_)));
    for id in ["unset", "p_null", "p_inherit"] {
        assert_eq!(c.providers[id].proxy, c.proxy, "{id}");
    }
    assert_eq!(c.providers["p_direct"].proxy, ProxyConfig::Direct);
    assert_eq!(
        c.providers["p_custom"].proxy,
        ProxyConfig::Custom("http://127.0.0.1:9090".into())
    );
    assert!(!c.warnings.iter().any(|w| w.contains("s3cr3t")));
}

#[test]
fn project_config_overrides_top_level_proxy() {
    let fx = Fx::new();
    fx.write(
        "home/.config/ref/ref.json",
        r#"{
            "proxy": "http://127.0.0.1:8080",
            "provider": {"p": {}}
        }"#,
    );
    fx.write("proj/ref.json", r#"{"proxy": "direct"}"#);
    let c = fx.load();
    assert_eq!(c.proxy, ProxyConfig::Direct);
    assert_eq!(c.providers["p"].proxy, ProxyConfig::Direct);

    // Project null resets top-level proxy back to System.
    fx.write("proj/ref.json", r#"{"proxy": null}"#);
    let c = fx.load();
    assert_eq!(c.proxy, ProxyConfig::System);
    assert_eq!(c.providers["p"].proxy, ProxyConfig::System);
}

#[test]
fn update_config_defaults_values_and_case_insensitive_check() {
    let fx = Fx::new();
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update.check, UpdateCheckMode::Startup);
    assert!(!c.update.prerelease);
    assert!(!c.update.auto_download);

    fx.write_global_config(
        r#"{"update": {"check": "manual", "prerelease": true, "auto_download": true}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update.check, UpdateCheckMode::Manual);
    assert!(c.update.prerelease);
    assert!(c.update.auto_download);

    for (raw, expected) in [
        ("STARTUP", UpdateCheckMode::Startup),
        ("Manual", UpdateCheckMode::Manual),
        ("  oFf ", UpdateCheckMode::Off),
    ] {
        fx.write_global_config(&format!(r#"{{"update": {{"check": "{raw}"}}}}"#));
        let c = fx.load();
        assert!(c.warnings.is_empty(), "{raw}: {:?}", c.warnings);
        assert_eq!(c.update.check, expected, "{raw}");
    }

    fx.write_global_config(
        r#"{"update": {"check": null, "prerelease": null, "auto_download": null}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update, UpdateConfig::default());

    fx.write_global_config(r#"{"update": null}"#);
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update, UpdateConfig::default());
}

#[test]
fn update_config_invalid_values_warn_and_keep_defaults() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"update": "startup"}"#);
    let c = fx.load();
    assert_eq!(c.update, UpdateConfig::default());
    assert!(
        c.warnings.iter().any(|w| w == "update: expected an object"),
        "{:?}",
        c.warnings
    );

    fx.write_global_config(
        r#"{"update": {"check": "weekly", "prerelease": "yes", "auto_download": 1}}"#,
    );
    let c = fx.load();
    assert_eq!(c.update, UpdateConfig::default());
    assert!(
        c.warnings
            .iter()
            .any(|w| w == r#"update.check: expected "startup", "manual", or "off""#),
        "{:?}",
        c.warnings
    );
    assert!(
        c.warnings
            .iter()
            .any(|w| w == "update.prerelease must be true or false"),
        "{:?}",
        c.warnings
    );
    assert!(
        c.warnings
            .iter()
            .any(|w| w == "update.auto_download must be true or false"),
        "{:?}",
        c.warnings
    );

    fx.write_global_config(r#"{"update": {"check": 123}}"#);
    let c = fx.load();
    assert_eq!(c.update.check, UpdateCheckMode::Startup);
    assert!(
        c.warnings
            .iter()
            .any(|w| w == r#"update.check: expected "startup", "manual", or "off""#),
        "{:?}",
        c.warnings
    );
}

#[test]
fn project_config_overrides_top_level_update() {
    let fx = Fx::new();
    fx.write(
        "home/.config/ref/ref.json",
        r#"{"update": {"check": "manual", "prerelease": true, "auto_download": false}}"#,
    );
    fx.write(
        "proj/ref.json",
        r#"{"update": {"check": "off", "auto_download": true}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update.check, UpdateCheckMode::Off);
    assert!(c.update.prerelease);
    assert!(c.update.auto_download);

    fx.write(
        "proj/ref.json",
        r#"{"update": {"check": null, "prerelease": null}}"#,
    );
    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.update.check, UpdateCheckMode::Startup);
    assert!(!c.update.prerelease);
    assert!(!c.update.auto_download);
}

#[test]
fn profiles_manifest_parse_and_defaults() {
    let raw = r#"{
  // active profile
  "active": "  work.json  ",
  "files": ["work.json", "alt.json",],
  "subscriptions": [
    {
      /* defaults applied */
      "file": "remote.json",
      "url": "https://example.com/profile.json",
    },
  ],
}"#;
    let m = parse_profiles_manifest(raw).unwrap();
    assert_eq!(m.active.as_deref(), Some("work.json"));
    assert_eq!(m.files, vec!["work.json", "alt.json"]);
    assert_eq!(m.subscriptions.len(), 1);
    let sub = &m.subscriptions[0];
    assert_eq!(sub.name, None);
    assert_eq!(sub.file, "remote.json");
    assert_eq!(sub.url, "https://example.com/profile.json");
    assert!(!sub.auto_update);
    assert_eq!(sub.interval_minutes, DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES);
    assert_eq!(sub.update_on_startup, None);

    let blank = parse_profiles_manifest(r#"{"active": "   "}"#).unwrap();
    assert_eq!(blank.active, None);

    assert!(parse_profiles_manifest("[1, 2]").is_err());
    assert!(parse_profiles_manifest(r#""str""#).is_err());
    assert!(parse_profiles_manifest("{bad").is_err());
}

#[test]
fn resolve_profile_path_handles_home_abs_and_rel() {
    let t = TempDir::new();
    let cfg = t.path().join("cfg");
    let home = t.path().join("home");
    let abs = t.path().join("abs/profile.json");

    assert_eq!(resolve_profile_path(&cfg, Some(&home), "~"), home);
    assert_eq!(resolve_profile_path(&cfg, None, "~"), PathBuf::from("~"));
    assert_eq!(
        resolve_profile_path(&cfg, Some(&home), "~/p.json"),
        home.join("p.json")
    );
    assert_eq!(
        resolve_profile_path(&cfg, None, "~/p.json"),
        PathBuf::from("~/p.json")
    );
    assert_eq!(
        resolve_profile_path(&cfg, Some(&home), r"~\sub\p.json"),
        home.join(r"sub\p.json")
    );
    assert_eq!(
        resolve_profile_path(&cfg, None, r"~\sub\p.json"),
        PathBuf::from(r"~\sub\p.json")
    );
    assert_eq!(
        resolve_profile_path(&cfg, Some(&home), abs.to_str().unwrap()),
        abs
    );
    assert_eq!(
        resolve_profile_path(&cfg, Some(&home), "work.json"),
        cfg.join("work.json")
    );
}

#[test]
fn profiles_manifest_absent_keeps_default_ref_loading() {
    let fx = Fx::new();
    fx.write(
        "home/.config/ref/ref.json",
        r#"{"model": "p/from-ref", "small_model": "p/small-ref"}"#,
    );
    fx.write("home/.config/ref/ref.jsonc", r#"{"default_agent": "plan"}"#);

    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.model, ModelRef::parse("p/from-ref"));
    assert_eq!(c.small_model, ModelRef::parse("p/small-ref"));
    assert_eq!(c.default_agent, "plan");
    let ref_dir = fx.home().join(".config/ref");
    assert_eq!(load_profiles_manifest(&ref_dir), Ok(None));
}

#[test]
fn profiles_manifest_relative_active_skips_default_ref_files() {
    let fx = Fx::new();
    fx.write_global_config(r#"{"small_model": "p/compat"}"#);
    fx.write(
        "home/.config/ref/opencode.json",
        r#"{"instructions": ["compat.md"]}"#,
    );
    fx.write(
        "home/.config/ref/ref.json",
        r#"{"model": "p/ignored-ref", "tui": {"from_ref": true}}"#,
    );
    fx.write(
        "home/.config/ref/ref.jsonc",
        r#"{"default_agent": "plan", "tui": {"from_refc": true}}"#,
    );
    fx.write(
        "home/.config/ref/work.json",
        r#"{"model": "p/work", "tui": {"from_work": true}}"#,
    );
    fx.write(
        "home/.config/ref/profiles.json",
        r#"{"active": "work.json"}"#,
    );

    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.model, ModelRef::parse("p/work"));
    assert_eq!(c.small_model, ModelRef::parse("p/compat"));
    assert_eq!(c.default_agent, "build");
    assert_eq!(c.instructions, ["compat.md"]);
    assert_eq!(c.tui, serde_json::json!({"from_work": true}));
}

#[test]
fn profiles_manifest_home_and_abs_paths_resolve_file_substitutions() {
    let fx = Fx::new();
    fx.write("home/profiles/prompts/sys.txt", "  from home profile\n");
    fx.write(
        "home/profiles/home_active.json",
        r#"{"agent": {"p1": {"prompt": "{file:./prompts/sys.txt}"}}}"#,
    );
    fx.write(
        "home/.config/ref/profiles.json",
        r#"{"active": "~/profiles/home_active.json"}"#,
    );

    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.agents["p1"].prompt, "from home profile");

    fx.write("ext/prompts/abs.txt", "  from abs profile\n");
    let abs_profile = fx.write(
        "ext/abs_active.json",
        r#"{"agent": {"p2": {"prompt": "{file:./prompts/abs.txt}"}}}"#,
    );
    let manifest = format!(
        r#"{{"active": {}}}"#,
        serde_json::to_string(&abs_profile).unwrap()
    );
    fx.write("home/.config/ref/profiles.json", &manifest);

    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.agents["p2"].prompt, "from abs profile");
}

#[test]
fn profiles_manifest_accepts_jsonc_comments_and_trailing_commas() {
    let fx = Fx::new();
    fx.write("home/.config/ref/ref.json", r#"{"model": "p/default"}"#);
    fx.write("home/.config/ref/custom.jsonc", r#"{"model": "p/custom",}"#);
    fx.write(
        "home/.config/ref/profiles.json",
        r#"{
  // active profile
  "active": "custom.jsonc", /* inline */
  "files": ["custom.jsonc",],
}"#,
    );

    let c = fx.load();
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.model, ModelRef::parse("p/custom"));
}

#[test]
fn profiles_manifest_missing_active_warns_without_fallback() {
    let fx = Fx::new();
    fx.write(
        "home/.config/ref/ref.json",
        r#"{"model": "p/should-not-load"}"#,
    );
    fx.write(
        "home/.config/ref/ref.jsonc",
        r#"{"small_model": "p/also-ignored"}"#,
    );
    fx.write(
        "home/.config/ref/profiles.json",
        r#"{"active": "missing.json"}"#,
    );

    let c = fx.load();
    assert_eq!(c.model, None);
    assert_eq!(c.small_model, None);
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    assert!(c.warnings[0].contains(PROFILES_FILE), "{:?}", c.warnings);
    assert!(c.warnings[0].contains("missing.json"), "{:?}", c.warnings);
    assert!(c.warnings[0].contains("not found"), "{:?}", c.warnings);
}

#[test]
fn profiles_manifest_invalid_syntax_warns_and_falls_back() {
    let fx = Fx::new();
    fx.write("home/.config/ref/ref.json", r#"{"model": "p/fallback"}"#);
    fx.write("home/.config/ref/profiles.json", r#"{"active": }"#);

    let c = fx.load();
    assert_eq!(c.model, ModelRef::parse("p/fallback"));
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    assert!(c.warnings[0].contains(PROFILES_FILE), "{:?}", c.warnings);
}

#[test]
fn profiles_manifest_malformed_subscriptions_still_loads_active() {
    let fx = Fx::new();
    fx.write("home/.config/ref/ref.json", r#"{"model": "p/leak"}"#);
    fx.write("home/.config/ref/work.json", r#"{"model": "p/work"}"#);
    fx.write(
        "home/.config/ref/profiles.json",
        r#"{
  // malformed subscription entry must not break active resolution
  "active": "  work.json  ",
  "subscriptions": [{"url": 123, "bad": true},],
}"#,
    );

    let c = fx.load();
    assert_eq!(c.model, ModelRef::parse("p/work"));
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);

    let ref_dir = fx.home().join(".config/ref");
    assert_eq!(load_active_profile(&ref_dir), Ok(Some("work.json".into())));
    fx.write("home/.config/ref/profiles.json", r#"{"active": null}"#);
    assert_eq!(load_active_profile(&ref_dir), Ok(None));
    fx.write("home/.config/ref/profiles.json", r#"{"active": "   "}"#);
    assert_eq!(load_active_profile(&ref_dir), Ok(None));
    fx.write("home/.config/ref/profiles.json", r#"{}"#);
    assert_eq!(load_active_profile(&ref_dir), Ok(None));
    fx.write("home/.config/ref/profiles.json", r#"{"active": 42}"#);
    assert!(load_active_profile(&ref_dir).is_err());
    fx.write("home/.config/ref/profiles.json", r#"[]"#);
    assert!(load_active_profile(&ref_dir).is_err());
}

#[test]
fn builtin_plan_prompt_requirements() {
    let fx = Fx::new();
    let c = fx.load();
    let prompt = &c.agents["plan"].prompt;
    assert!(prompt.contains("Mermaid"));
    assert!(prompt.contains("data flow"));
    assert!(prompt.contains("add, modify, or delete"));
    assert!(prompt.contains("Inputs & outputs"));
    assert!(prompt.contains("Resolve critical ambiguities"));
    assert!(prompt.contains("explicit assumptions"));
    assert!(!prompt.to_ascii_lowercase().contains("build"));
    assert!(!prompt.contains("`question`"));
    let has_standalone_question_tool = prompt
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(|word| word == "question");
    assert!(!has_standalone_question_tool);
}

#[test]
fn builtin_ref_prompt_and_description() {
    let fx = Fx::new();
    let c = fx.load();
    let ref_agent = &c.agents["ref"];
    assert_eq!(
        ref_agent.description,
        "Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."
    );
    for expected in [
        "profiles.json",
        "subscriptions-state.json",
        "auto_update",
        "--goal-file",
        "/goal",
        "AGENTS.md",
        "CLAUDE.md",
        "ref_update",
        "action=\"apply\"",
    ] {
        assert!(
            ref_agent.prompt.contains(expected),
            "REF_PROMPT missing {expected:?}"
        );
    }
}
