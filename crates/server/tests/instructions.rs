mod common;

use common::*;
use ref_proto::{Message, MessageSource};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

fn canonical_string(p: &Path) -> String {
    dunce::canonicalize(p)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn instruction_messages(msgs: &[Message]) -> Vec<&Message> {
    msgs.iter()
        .filter(|m| matches!(m.source, MessageSource::Instructions { .. }))
        .collect()
}

fn instruction_paths(msg: &Message) -> Vec<String> {
    match &msg.source {
        MessageSource::Instructions { paths } => paths.clone(),
        other => panic!("expected Instructions source, got {other:?}"),
    }
}

fn request_contains(body: &Value, needle: &str) -> bool {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .any(|m| {
            m["content"]
                .as_str()
                .is_some_and(|text| text.contains(needle))
        })
}

#[tokio::test]
async fn read_subdir_injects_instructions_and_dedups_within_epoch() {
    let (m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "read",
                json!({"purpose": "Read sub file", "path": "sub/lib.rs"}),
            )]),
            1 => Reply::Text("first done".into()),
            2 => Reply::Tools(vec![tool(
                "c2",
                "read",
                json!({"purpose": "Read sub file again", "path": "sub/other.rs"}),
            )]),
            _ => Reply::Text("second done".into()),
        }),
        "instr-basic-dedup",
    )
    .await;
    let sub = work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let agents = sub.join("AGENTS.md");
    std::fs::write(&agents, "Keep sub functions small.").unwrap();
    std::fs::write(sub.join("lib.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(sub.join("other.rs"), "pub fn b() {}\n").unwrap();

    prompt(&hub, &s, "read sub");
    wait_idle(&s).await;

    let agents_canon = canonical_string(&agents);
    let msgs = messages(&s);
    let instr = instruction_messages(&msgs);
    assert_eq!(instr.len(), 1, "{instr:#?}");
    assert_eq!(instruction_paths(instr[0]), vec![agents_canon.clone()]);
    let text = instr[0].raw_text();
    assert!(text.contains(&agents_canon), "{text}");
    assert!(text.contains("Keep sub functions small."), "{text}");

    let bodies = m.bodies();
    assert!(request_contains(&bodies[1], &agents_canon));
    assert!(request_contains(&bodies[1], "Keep sub functions small."));

    // Second read in the same subdirectory during the same epoch must not inject again.
    prompt(&hub, &s, "read another file in sub");
    wait_idle(&s).await;
    let msgs = messages(&s);
    assert_eq!(instruction_messages(&msgs).len(), 1);
}

#[tokio::test]
async fn compaction_resets_epoch_and_reloads_latest_from_disk() {
    let (m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "read",
                json!({"purpose": "Read sub file", "path": "sub/code.rs"}),
            )]),
            1 => Reply::Text("seen v1".into()),
            2 => Reply::Tools(vec![tool(
                "c2",
                "compact_context",
                json!({"purpose": "Compact context", "summary": "Finished v1 inspection."}),
            )]),
            3 => Reply::Text("compacted".into()),
            4 => Reply::Tools(vec![tool(
                "c3",
                "read",
                json!({"purpose": "Read sub file after compact", "path": "sub/code.rs"}),
            )]),
            _ => Reply::Text("seen v2".into()),
        }),
        "instr-compact-reset",
    )
    .await;
    let sub = work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let agents = sub.join("AGENTS.md");
    std::fs::write(&agents, "RULES_V1").unwrap();
    std::fs::write(sub.join("code.rs"), "fn f() {}\n").unwrap();

    prompt(&hub, &s, "first");
    wait_idle(&s).await;
    assert_eq!(instruction_messages(&messages(&s)).len(), 1);

    std::fs::write(&agents, "RULES_V2").unwrap();
    prompt(&hub, &s, "compact");
    wait_idle(&s).await;

    prompt(&hub, &s, "again");
    wait_idle(&s).await;

    let msgs = messages(&s);
    let instr = instruction_messages(&msgs);
    assert_eq!(instr.len(), 2, "{instr:#?}");
    assert!(instr[0].raw_text().contains("RULES_V1"));
    assert!(instr[1].raw_text().contains("RULES_V2"));

    let bodies = m.bodies();
    assert!(request_contains(&bodies[1], "RULES_V1"));
    assert!(request_contains(&bodies[5], "RULES_V2"));
    assert!(!request_contains(&bodies[5], "RULES_V1"));
}

#[tokio::test]
async fn direct_read_of_agents_md_does_not_duplicate_inject() {
    let (_m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "read",
                json!({"purpose": "Read AGENTS.md directly", "path": "sub/AGENTS.md"}),
            )]),
            _ => Reply::Text("done".into()),
        }),
        "instr-direct-read",
    )
    .await;
    let sub = work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("AGENTS.md"), "direct rules").unwrap();

    prompt(&hub, &s, "read agents");
    wait_idle(&s).await;
    assert!(instruction_messages(&messages(&s)).is_empty());
}

#[tokio::test]
async fn root_outside_and_skipped_dirs_do_not_inject() {
    let (m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![
                tool(
                    "c1",
                    "read",
                    json!({"purpose": "Read root file", "path": "root.txt"}),
                ),
                tool(
                    "c2",
                    "read",
                    json!({
                        "purpose": "Read node_modules file",
                        "path": "node_modules/pkg/index.js"
                    }),
                ),
                tool(
                    "c3",
                    "read",
                    json!({"purpose": "Read outside file", "path": "../outside/ext.txt"}),
                ),
            ]),
            _ => Reply::Text("done".into()),
        }),
        "instr-ignore-scopes",
    )
    .await;
    std::fs::write(work.join("AGENTS.md"), "root rules").unwrap();
    std::fs::write(work.join("root.txt"), "root").unwrap();

    let nm = work.join("node_modules/pkg");
    std::fs::create_dir_all(&nm).unwrap();
    std::fs::write(work.join("node_modules/AGENTS.md"), "nm root").unwrap();
    std::fs::write(nm.join("AGENTS.md"), "nm pkg").unwrap();
    std::fs::write(nm.join("index.js"), "module.exports = {};\n").unwrap();

    let outside = work.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("AGENTS.md"), "outside rules").unwrap();
    std::fs::write(outside.join("ext.txt"), "ext").unwrap();

    prompt(&hub, &s, "read ignored paths");
    wait_idle(&s).await;
    assert!(instruction_messages(&messages(&s)).is_empty());
    let bodies = m.bodies();
    assert!(!request_contains(&bodies[1], "nm pkg"));
    assert!(!request_contains(&bodies[1], "outside rules"));
}

#[tokio::test]
async fn find_and_grep_do_not_inject() {
    let (_m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![
                tool(
                    "c1",
                    "find",
                    json!({"purpose": "Find files in sub", "path": "sub"}),
                ),
                tool(
                    "c2",
                    "grep",
                    json!({"purpose": "Grep in sub", "path": "sub", "pattern": "needle"}),
                ),
            ]),
            _ => Reply::Text("done".into()),
        }),
        "instr-find-grep",
    )
    .await;
    let sub = work.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("AGENTS.md"), "sub rules").unwrap();
    std::fs::write(sub.join("item.rs"), "const NEEDLE: &str = \"needle\";\n").unwrap();

    prompt(&hub, &s, "search sub");
    wait_idle(&s).await;
    assert!(instruction_messages(&messages(&s)).is_empty());
}

#[tokio::test]
async fn nested_instructions_merge_parent_to_child() {
    let (_m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "read",
                json!({"purpose": "Read nested file", "path": "a/b/leaf.rs"}),
            )]),
            _ => Reply::Text("done".into()),
        }),
        "instr-nested",
    )
    .await;
    let a = work.join("a");
    let b = a.join("b");
    std::fs::create_dir_all(&b).unwrap();
    let a_agents = a.join("AGENTS.md");
    let b_claude = b.join("CLAUDE.md");
    std::fs::write(&a_agents, "PARENT_RULE").unwrap();
    std::fs::write(&b_claude, "CHILD_RULE").unwrap();
    std::fs::write(b.join("leaf.rs"), "pub fn leaf() {}\n").unwrap();

    prompt(&hub, &s, "read leaf");
    wait_idle(&s).await;

    let msgs = messages(&s);
    let instr = instruction_messages(&msgs);
    assert_eq!(instr.len(), 1, "{instr:#?}");
    assert_eq!(
        instruction_paths(instr[0]),
        vec![canonical_string(&a_agents), canonical_string(&b_claude)]
    );
    let text = instr[0].raw_text();
    let parent_idx = text.find("PARENT_RULE").unwrap();
    let child_idx = text.find("CHILD_RULE").unwrap();
    assert!(parent_idx < child_idx, "{text}");
}

#[tokio::test]
async fn enforces_per_file_and_epoch_byte_budgets() {
    let (_m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![
                tool(
                    "c1",
                    "read",
                    json!({"purpose": "Read big file", "path": "big/f.txt"}),
                ),
                tool(
                    "c2",
                    "read",
                    json!({"purpose": "Read a", "path": "d1/f.txt"}),
                ),
                tool(
                    "c3",
                    "read",
                    json!({"purpose": "Read b", "path": "d2/f.txt"}),
                ),
                tool(
                    "c4",
                    "read",
                    json!({"purpose": "Read c", "path": "d3/f.txt"}),
                ),
            ]),
            1 => Reply::Text("batch done".into()),
            2 => Reply::Tools(vec![tool(
                "c5",
                "read",
                json!({"purpose": "Read d", "path": "d4/f.txt"}),
            )]),
            _ => Reply::Text("next done".into()),
        }),
        "instr-budgets",
    )
    .await;
    let big_len = 65 * 1024;
    let d3_len = 20 * 1024;
    let d4_len = 10 * 1024;
    let write_dir = |name: &str, body: String| {
        let d = work.join(name);
        std::fs::create_dir_all(&d).unwrap();
        let agents = d.join("AGENTS.md");
        std::fs::write(&agents, body).unwrap();
        std::fs::write(d.join("f.txt"), "ok").unwrap();
        canonical_string(&agents)
    };
    let big_path = write_dir("big", "X".repeat(big_len));
    let d1_path = write_dir("d1", "A".repeat(60 * 1024));
    let d2_path = write_dir("d2", "B".repeat(60 * 1024));
    let d3_path = write_dir("d3", "C".repeat(d3_len));
    let d4_path = write_dir("d4", "D".repeat(d4_len));

    prompt(&hub, &s, "read budgeted dirs");
    wait_idle(&s).await;

    let msgs = messages(&s);
    let instr = instruction_messages(&msgs);
    assert_eq!(instr.len(), 1, "{instr:#?}");
    assert_eq!(
        instruction_paths(instr[0]),
        vec![big_path.clone(), d1_path, d2_path, d3_path.clone()]
    );
    let text = instr[0].raw_text();
    assert!(text.contains(&format!(
        "path=\"{big_path}\" omitted=\"too_large\" bytes=\"{big_len}\""
    )));
    assert!(text.contains(&format!(
        "path=\"{d3_path}\" omitted=\"budget_exceeded\" bytes=\"{d3_len}\""
    )));
    assert!(text.contains("AAAA"));
    assert!(text.contains("BBBB"));
    assert!(!text.contains("CCCC"));

    // Cross-turn budget accounting uses the stored epoch Part::Text bytes.
    prompt(&hub, &s, "read fourth dir");
    wait_idle(&s).await;
    let msgs = messages(&s);
    let instr = instruction_messages(&msgs);
    assert_eq!(instr.len(), 2, "{instr:#?}");
    let text2 = instr[1].raw_text();
    assert!(text2.contains(&format!(
        "path=\"{d4_path}\" omitted=\"budget_exceeded\" bytes=\"{d4_len}\""
    )));
    assert!(!text2.contains("DDDD"));
}
