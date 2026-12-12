//! Scripts that call tools. They run for real in the sample workspace.

use crate::mock::script::{Ctx, Pace, Round, Script};
use ref_proto::TodoStatus;
use serde_json::{Value, json};

/// Names of the tools the scripts call.
pub(super) const TOOL_READ: &str = "read";
pub(super) const TOOL_EDIT: &str = "edit";
pub(super) const TOOL_WRITE: &str = "write";
pub(super) const TOOL_DELETE: &str = "delete";
pub(super) const TOOL_GREP: &str = "grep";
pub(super) const TOOL_FIND: &str = "find";
pub(super) const TOOL_BASH: &str = crate::toolset::BASH;
pub(super) const TOOL_TODO: &str = crate::toolset::TODO;
pub(super) const TOOL_COMPACT_CONTEXT: &str = crate::toolset::COMPACT_CONTEXT;
pub(super) const TOOL_CREATE_SESSION: &str = crate::peers::CREATE_SESSION;
pub(super) const TOOL_SEND_MESSAGE: &str = crate::peers::SEND_MESSAGE;
pub(super) const TOOL_QUESTION: &str = crate::question::TOOL;

const ARTICLE: &str = include_str!("../assets/article.md");
/// The draft written by `stream-args`: long enough to stream for a while.
const DRAFT_CHARS: usize = 3000;
const BUGGY_LOOP: &str = "    for i in 0..=items.len() {";
const FIXED_LOOP: &str = "    for i in 0..items.len() {";
const SHORT_DOC: &str = "/// Greets `name`.";
const POLITE_DOC: &str = "/// Greets `name` politely.";
const LOG_COMMAND: &str = "seq -f 'log line %g: the quick brown fox jumps over the lazy dog' 1 400";
/// `longrun`: one test finishes every ten seconds, so the run lasts 200 s.
const LONGRUN_STEPS: u32 = 20;
const LONGRUN_TICK_SECS: u32 = 10;
/// More than the 120 s default of `bash`.
const LONGRUN_TIMEOUT_SECS: u32 = 300;
const RUNNING_COMMAND: &str = "seq 1 8 | while read i; do echo \"step $i of 8\"; sleep 1; done";

pub(super) const SCRIPTS: &[Script] = &[
    Script {
        name: "tools",
        about: "Read, a missing file, grep, find, an approved edit with a diff, bash ok and failing",
        pace: Pace::NORMAL,
        play: tools,
    },
    Script {
        name: "stream-args",
        about: "A write call whose arguments stream slowly",
        pace: Pace::MEDIUM,
        play: stream_args,
    },
    Script {
        name: "permission",
        about: "An edit that waits for your approval (a: allow, s: always, d: deny)",
        pace: Pace::NORMAL,
        play: permission,
    },
    Script {
        name: "delay",
        about: "A delete with a 5 second countdown before it runs (Esc cancels)",
        pace: Pace::NORMAL,
        play: delay,
    },
    Script {
        name: "running",
        about: "A bash command that prints for 8 seconds",
        pace: Pace::NORMAL,
        play: running,
    },
    Script {
        name: "longrun",
        about: "A bash command that prints a test result every 10 seconds for 200 seconds",
        pace: Pace::NORMAL,
        play: longrun,
    },
    Script {
        name: "bash-fail",
        about: "A bash command that fails with exit code 1",
        pace: Pace::NORMAL,
        play: bash_fail,
    },
    Script {
        name: "denied",
        about: "A tool call the configuration refuses",
        pace: Pace::NORMAL,
        play: denied,
    },
    Script {
        name: "cancel",
        about: "A command that never ends; press Esc to cancel it",
        pace: Pace::NORMAL,
        play: cancel,
    },
    Script {
        name: "todo",
        about: "A todo list that is updated over several steps",
        pace: Pace::NORMAL,
        play: todo,
    },
    Script {
        name: "image",
        about: "A tool result with an image (logo.png)",
        pace: Pace::NORMAL,
        play: image,
    },
    Script {
        name: "long",
        about: "A tool with 400 lines of output, then a long answer",
        pace: Pace::NORMAL,
        play: long,
    },
];

/// The tag of `file` and the number of the line containing `needle`, from the newest tool
/// result that has both (a `read`; a `grep` result carries the tag but not every line).
fn tag_and_line(results: &[String], file: &str, needle: &str) -> Option<(String, usize)> {
    let header = format!("[{file}#");
    results.iter().rev().find_map(|result| {
        let rest = result.strip_prefix(&header)?;
        let tag = rest.split(']').next()?.to_string();
        let line = result.lines().find(|l| l.contains(needle))?;
        Some((tag, line.split(':').next()?.parse().ok()?))
    })
}

/// An `edit` that replaces one line. Without a fresh `read` the tag is made up, which the
/// tool rejects: the failure is a state worth showing too.
fn replace_line(file: &str, found: Option<(String, usize)>, text: &str) -> Value {
    let (tag, line) = found.unwrap_or_else(|| ("0000".into(), 1));
    json!({
        "path": file,
        "tag": tag,
        "edits": [{"op": "replace", "start": line, "lines": [text]}],
    })
}

/// The `edit` that fixes the off-by-one in `src/parser.rs`, from the newest `read` of it.
/// When the file is fixed already, it puts the bug back so the demo can run again.
pub(super) fn parser_fix(results: &[String]) -> Value {
    let found = tag_and_line(results, "src/parser.rs", "for i in 0..");
    let fixed = found.as_ref().is_some_and(|_| {
        results
            .iter()
            .any(|r| r.contains(FIXED_LOOP) && !r.contains(BUGGY_LOOP))
    });
    let new_line = if fixed { BUGGY_LOOP } else { FIXED_LOOP };
    replace_line("src/parser.rs", found, new_line)
}

pub(super) fn read(path: &str) -> Value {
    json!({ "path": path })
}

pub(super) fn bash(command: &str) -> Value {
    json!({ "command": command })
}

/// Rounds of the `tools` script (`tools_round` implements rounds `0..TOOLS_ROUNDS`); `everything`
/// continues after them with the `todo` rounds and then `image`.
pub(super) const TOOLS_ROUNDS: usize = 4;

/// Rounds 0..=3 of the `tools` script; `everything` continues after them.
pub(super) fn tools_round(ctx: &Ctx, round: usize) -> Round {
    let results = &ctx.tool_results;
    match round {
        0 => Round::new()
            .reasoning("Let me look at the parser first, and check a file that does not exist.")
            .text("I'll start by reading the parser and searching the workspace.\n")
            .tool(TOOL_READ, "Read the parser", read("src/parser.rs"))
            .tool(TOOL_READ, "Read a file that is not there", read("src/missing.rs"))
            .tool(TOOL_GREP, "Find the users of parse_items", json!({"pattern": "parse_items", "context": 1}))
            .tool(TOOL_FIND, "List the Rust files", json!({"pattern": "**/*.rs", "type": "file"})),
        1 => Round::new()
            .reasoning("The loop uses an inclusive range `0..=items.len()`, which panics on the last iteration. Replace it with `0..items.len()`.")
            .text("The loop runs one step too far: `0..=items.len()` indexes past the end. Fixing it:\n")
            .tool(
                TOOL_EDIT,
                "Fix the off-by-one in parse_items",
                parser_fix(results),
            ),
        2 => Round::new()
            .reasoning("The edit succeeded; now run a passing test command and a failing command to verify the output.")
            .text("Now a quick check of the result.\n")
            .tool(TOOL_BASH, "Print the test result", bash("echo \"cargo test: 12 passed\""))
            .tool(TOOL_BASH, "Run a command that fails", bash("echo \"error: build failed\" >&2; exit 3")),
        _ => Round::new().text(
            "Done. The edit went through, the first `bash` call succeeded and the second one failed with exit code 3, which is how a failing tool looks.",
        ),
    }
}

fn tools(ctx: &Ctx) -> Round {
    tools_round(ctx, ctx.round)
}

fn stream_args(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => {
            let end = ARTICLE
                .char_indices()
                .nth(DRAFT_CHARS)
                .map_or(ARTICLE.len(), |(i, _)| i);
            Round::new()
                .text("Writing a draft. Watch the arguments arrive:\n")
                .tool(
                    TOOL_WRITE,
                    "Write the draft",
                    json!({"path": "scratch/draft.md", "content": &ARTICLE[..end]}),
                )
        }
        _ => Round::new().text("The draft is in `scratch/draft.md`."),
    }
}

fn permission(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new()
            .reasoning("First inspect `src/lib.rs` to find the exact doc comment line and file tag before proposing an edit.")
            .text("I'll improve a doc comment in `src/lib.rs`.\n")
            .tool(TOOL_READ, "Read the library", read("src/lib.rs")),
        1 => {
            let found = tag_and_line(&ctx.tool_results, "src/lib.rs", "/// Greets");
            let polite = ctx.tool_results.iter().any(|r| r.contains(POLITE_DOC));
            let new_line = if polite { SHORT_DOC } else { POLITE_DOC };
            Round::new()
                .reasoning("Found the doc comment on `greet`; prepare a single-line replacement and wait for approval.")
                .text("This edit needs your approval.\n")
                .tool(
                    TOOL_EDIT,
                    "Reword the doc comment",
                    replace_line("src/lib.rs", found, new_line),
                )
        }
        _ => Round::new().text("That is it: the comment now reads as requested."),
    }
}

fn delay(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new()
            .text("First a temporary file, then I delete it after the configured delay.\n")
            .tool(
                TOOL_BASH,
                "Create a temporary file",
                bash("echo temporary > scratch/old.txt"),
            ),
        1 => Round::new().tool(
            TOOL_DELETE,
            "Delete the temporary file",
            json!({"path": "scratch/old.txt"}),
        ),
        _ => Round::new().text("The file is gone."),
    }
}

fn running(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new()
            .text("Running a command that prints once a second.\n")
            .tool(TOOL_BASH, "Count to eight", bash(RUNNING_COMMAND)),
        _ => Round::new().text("The command finished."),
    }
}

fn longrun_command() -> String {
    format!(
        "seq 1 {LONGRUN_STEPS} | while read n; do printf 'step %d/{LONGRUN_STEPS}: tests::parser_%02d ... ok\\n' \"$n\" \"$n\"; sleep {LONGRUN_TICK_SECS}; done"
    )
}

fn longrun(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new()
            .text("I'll run every test in src/, one after the other.\n")
            .tool(
                TOOL_BASH,
                "Run every test",
                json!({"command": longrun_command(), "timeout": LONGRUN_TIMEOUT_SECS}),
            ),
        _ => Round::new().text(format!("All {LONGRUN_STEPS} tests pass.")),
    }
}

fn bash_fail(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new().tool(
            TOOL_BASH,
            "Build the project",
            bash("echo \"error: build failed\" >&2; exit 1"),
        ),
        _ => Round::new().text("The build failed with exit code 1."),
    }
}

fn denied(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new().text("Let me fetch the documentation.\n").tool(
            TOOL_BASH,
            "Fetch the docs",
            bash("curl -s https://example.com/docs"),
        ),
        _ => Round::new()
            .text("The fetch was refused by the configuration, so I will work without it."),
    }
}

fn cancel(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new()
            .text("Starting a long job. Press Esc to cancel it.\n")
            .tool(TOOL_BASH, "Wait for a long time", bash("sleep 300")),
        _ => Round::new().text("The job ended."),
    }
}

fn todos(items: &[(&str, TodoStatus)]) -> Value {
    let list: Vec<Value> = items
        .iter()
        .map(|(content, status)| json!({"content": content, "status": status}))
        .collect();
    json!({ "todos": list })
}

/// A todo list over `steps` with the first `done` completed, the next one in progress.
pub(super) fn plan_todos(steps: &[&str], done: usize) -> Value {
    let items: Vec<(&str, TodoStatus)> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let status = match i.cmp(&done) {
                std::cmp::Ordering::Less => TodoStatus::Completed,
                std::cmp::Ordering::Equal => TodoStatus::InProgress,
                std::cmp::Ordering::Greater => TodoStatus::Pending,
            };
            (*step, status)
        })
        .collect();
    todos(&items)
}

const STEPS: [&str; 3] = [
    "Read the README",
    "Check the workspace",
    "Write the summary",
];

/// Rounds of `todo_round` that change the list; the one after them is the closing sentence.
pub(super) const TODO_ROUNDS: usize = 6;
/// `todo` waits this long before it ticks off the first step and then before each next one, so
/// the ticks can be watched in every window that shows the session: about 5, 7 and 9 s after
/// the prompt. `everything` does not wait.
const TODO_FIRST_TICK_MS: u64 = 3800;
const TODO_NEXT_TICK_MS: u64 = 1800;

/// Rounds 0..=6 of the `todo` script: the plan, then work and one update per step.
pub(super) fn todo_round(round: usize, first_tick_ms: u64, next_tick_ms: u64) -> Round {
    let plan = |done: usize| plan_todos(&STEPS, done);
    match round {
        0 => Round::new()
            .reasoning("Break the task into three short steps and track progress in the sidebar.")
            .text("I'll plan this in three steps.\n")
            .tool(TOOL_TODO, "Plan the work", plan(0)),
        1 => Round::new().tool(TOOL_READ, "Read the README", read("README.md")),
        2 => Round::new()
            .pause(first_tick_ms)
            .tool(TOOL_TODO, "Step one is done", plan(1)),
        3 => Round::new().tool(TOOL_BASH, "Look at the workspace", bash("ls -la")),
        4 => Round::new()
            .pause(next_tick_ms)
            .tool(TOOL_TODO, "Step two is done", plan(2)),
        5 => Round::new()
            .text("Writing the summary.\n")
            .pause(next_tick_ms)
            .tool(TOOL_TODO, "Everything is done", plan(STEPS.len())),
        _ => Round::new()
            .text("All steps are done. The todo list in the sidebar shows them completed."),
    }
}

fn todo(ctx: &Ctx) -> Round {
    todo_round(ctx.round, TODO_FIRST_TICK_MS, TODO_NEXT_TICK_MS)
}

/// Round 0 of the `image` script.
pub(super) fn image_round() -> Round {
    Round::new().text("Let me look at the logo.\n").tool(
        TOOL_READ,
        "Look at the logo",
        read("logo.png"),
    )
}

fn image(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => image_round(),
        _ => Round::new().text("It is a blue-to-purple gradient with a light ring in the middle."),
    }
}

fn long(ctx: &Ctx) -> Round {
    match ctx.round {
        0 => Round::new().text("Printing a lot of lines.\n").tool(
            TOOL_BASH,
            "Print the log",
            bash(LOG_COMMAND),
        ),
        _ => Round::new().text(ARTICLE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::script::Step;
    use crate::mock::scripts::tests::ctx;

    fn pauses(round: &Round) -> Vec<u64> {
        round
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Pause(ms) => Some(*ms),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn longrun_prints_one_numbered_test_every_ten_seconds_for_200_seconds() {
        let round = longrun(&ctx("longrun", 0));
        let Some(Step::Tool(call)) = round.steps.last() else {
            panic!("a tool call last");
        };
        assert_eq!(call.name, "bash");
        let command = call.input["command"].as_str().unwrap();
        assert!(command.starts_with("seq 1 20 |"), "{command}");
        assert!(command.contains("step %d/20: tests::parser_%02d ... ok"));
        assert!(command.contains("sleep 10"));
        let timeout = call.input["timeout"].as_u64().unwrap();
        assert!(timeout > 200, "the command outlives its run: {timeout}");
        assert_eq!(longrun(&ctx("longrun", 1)).steps.len(), 1);
    }

    #[test]
    fn todo_ticks_off_one_step_at_a_time_after_a_pause() {
        let mut done_after_round = Vec::new();
        for round in 0..TODO_ROUNDS {
            let r = todo_round(round, TODO_FIRST_TICK_MS, TODO_NEXT_TICK_MS);
            for step in r.steps {
                let Step::Tool(call) = step else { continue };
                if call.name != "todo" {
                    continue;
                }
                let done = call.input["todos"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|t| t["status"] == "completed")
                    .count();
                done_after_round.push((round, done));
            }
        }
        assert_eq!(done_after_round, [(0, 0), (2, 1), (4, 2), (5, 3)]);
        assert_eq!(pauses(&todo_round(2, 7, 9)), [7]);
        assert_eq!(pauses(&todo_round(4, 7, 9)), [9]);
        assert_eq!(pauses(&todo_round(5, 7, 9)), [9]);
    }
}
