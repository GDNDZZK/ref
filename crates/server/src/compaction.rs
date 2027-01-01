//! Context compaction: model-generated summary (manual / automatic / overflow) or a
//! summary supplied by the model via `compact_context`.

use crate::convert::ErrorScope;
use crate::engine::{
    ABORTED, JITTER_FRACTION, Prep, backoff, effective_retry_after, log_reason, public_error,
    retry_max_delay, snapshot_scope,
};
use crate::hub::Hub;
use crate::session::{Session, user_message};
use ref_config::COMPACTION_AGENT;
use ref_llm::{AssistantBlock, BlockKind, ChatMessage, StreamEvent, UserContent};
use ref_proto::{MessageSource, Role, SessionEvent, SessionStatus};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const SHORT_ERROR_CHARS: usize = 500;

/// Text of the compaction summary message.
fn summary_text(summary: &str, todos: &[ref_proto::Todo]) -> String {
    let summary = summary.trim();
    if todos.is_empty() {
        return format!(
            "[Context compacted. Summary of the conversation so far:]\n\n{summary}\n\n[Continue from here.]"
        );
    }
    let items = crate::toolset::format_todo_items(todos)
        .lines()
        .map(|line| format!("- {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "[Context compacted. Summary of the conversation so far:]\n\n{summary}\n\n[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]\n\n{items}\n\n[Continue from here.]"
    )
}

/// Request text appended after the history in a compaction request.
pub const SUMMARY_REQUEST: &str = "Summarize the conversation above as instructed. Do not call tools; reply with the summary only.";

/// Bytes per token in the rough token estimate.
const BYTES_PER_TOKEN: usize = 4;

/// Fixed overhead bytes counted for every message.
const MESSAGE_OVERHEAD_BYTES: usize = 16;

/// Tokens counted for one image.
const IMAGE_TOKENS: usize = 1500;

/// Tool outputs are cut to this many bytes after a context overflow.
const OVERFLOW_CLIP_BYTES: usize = 1000;

/// Rough token estimate (≈4 bytes per token, fixed cost per image) of a request.
pub(crate) fn estimate_tokens(
    system: &[String],
    tools: &[ref_llm::ToolDef],
    msgs: &[ChatMessage],
) -> u64 {
    const IMAGE: usize = BYTES_PER_TOKEN * IMAGE_TOKENS;
    let mut bytes: usize = system.iter().map(String::len).sum();
    bytes += tools
        .iter()
        .map(|t| t.name.len() + t.description.len() + t.parameters.to_string().len())
        .sum::<usize>();
    for m in msgs {
        bytes += MESSAGE_OVERHEAD_BYTES;
        match m {
            ChatMessage::User(c) => {
                for x in c {
                    bytes += match x {
                        UserContent::Text(t) => t.len(),
                        UserContent::Image(_) => IMAGE,
                    };
                }
            }
            ChatMessage::Assistant { blocks, .. } => {
                for b in blocks {
                    bytes += match b {
                        AssistantBlock::Text(t) => t.len(),
                        AssistantBlock::Reasoning { text, .. } => text.len(),
                        AssistantBlock::ToolCall {
                            name, arguments, ..
                        } => name.len() + arguments.len(),
                    };
                }
            }
            ChatMessage::ToolResult {
                content, images, ..
            } => bytes += content.len() + images.len() * IMAGE,
        }
    }
    (bytes / BYTES_PER_TOKEN) as u64
}

fn check_insertion(st: &crate::session::SessionState, at: usize) -> Result<(), String> {
    if st.text_base.conflicted() || st.writable_from().is_none_or(|first| at < first) {
        return Err("Cannot insert a summary into read-only history.".into());
    }
    Ok(())
}

/// Insert a compaction summary message at `at` (clamped; `None` = append). The transcript
/// is never shortened: everything before the summary stays visible but is no longer sent
/// to the model. Messages after `at` (e.g. the prompt being answered) remain in context.
pub(crate) fn insert_summary(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    summary: &str,
    at: Option<usize>,
) -> Result<(), String> {
    let mut st = s.lock();
    let len = st.messages.len();
    let at = at.unwrap_or(len).min(len);
    check_insertion(&st, at)?;
    let msg = user_message(
        MessageSource::Compaction,
        summary_text(summary, &st.info.todos),
        vec![],
    );
    st.messages.insert(at, msg.clone());
    st.fresh_goal_text = None;
    if at == len {
        hub.emit_message(&s.id, &msg);
    } else {
        hub.emit(&s.id, st.reset_event());
    }
    // Estimated from the new effective context until the next real usage arrives.
    let chat = crate::convert::to_chat(&st.messages, prep.model.images);
    let defs: Vec<ref_llm::ToolDef> = prep.tools.iter().map(|e| e.def.clone()).collect();
    st.info.context.used = estimate_tokens(&prep.system, &defs, &chat);
    // A new context epoch: the recommend-compaction notice may fire again.
    st.context_notice = false;
    st.notice_pending = false;
    st.info.updated_at = ref_proto::now_ms();
    // Rebuild the system prompt on the next request (fresh instructions); still stable afterwards.
    st.system = None;
    hub.emit_info(&st);
    Ok(())
}

/// Index after the last assistant message, if there is one in the effective context
/// (i.e. something new to summarize).
pub(crate) fn compactable_upto(messages: &[ref_proto::Message]) -> Option<usize> {
    let start = crate::convert::effective_start(messages);
    let last = messages
        .iter()
        .rposition(|m| m.role == Role::Assistant && !m.parts.is_empty())?;
    (last >= start).then_some(last + 1)
}

fn clip_outputs(msgs: &mut [ChatMessage], max: usize) {
    for m in msgs {
        if let ChatMessage::ToolResult {
            content, images, ..
        } = m
        {
            if content.len() > max {
                *content = crate::util::truncate_middle(content, max);
            }
            images.clear();
        }
    }
}

/// Ask the compaction agent for a summary of the effective history and insert it.
pub(crate) async fn compact(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    cancel: &CancellationToken,
    inherited: ErrorScope,
) -> Result<(), String> {
    // Summarize everything up to the last assistant message; trailing user messages
    // (the prompt being answered) are kept verbatim after the summary.
    let (prev_status, upto) = {
        let mut st = s.lock();
        let Some(upto) = compactable_upto(&st.messages) else {
            return Err("Nothing to compact.".into());
        };
        check_insertion(&st, upto)?;
        let prev = st.info.status.clone();
        hub.set_status(&mut st, SessionStatus::Compacting);
        (prev, upto)
    };
    let res = summarize(hub, s, prep, upto, cancel, inherited).await;
    hub.emit_from(
        s,
        SessionEvent::CompactionStream {
            reset: false,
            text_delta: String::new(),
            reasoning_delta: String::new(),
            model: None,
            note: None,
            done: true,
        },
    );
    let res = res.and_then(|summary| {
        insert_summary(hub, s, prep, &summary, Some(upto))?;
        crate::ops::persist(hub, s);
        Ok(())
    });
    {
        let mut st = s.lock();
        let back = if matches!(prev_status, SessionStatus::Idle) {
            SessionStatus::Idle
        } else {
            SessionStatus::Busy
        };
        hub.set_status(&mut st, back);
    }
    res
}

/// Model, provider and system prompt for a compaction request: the hidden `compaction`
/// agent's prompt / model / variant / options, falling back to the session's model.
pub(crate) struct CompactionSetup {
    pub(crate) provider: ref_llm::Provider,
    pub(crate) model: ref_llm::Model,
    pub(crate) system: Vec<String>,
}

pub(crate) fn setup(prep: &Prep) -> Result<CompactionSetup, String> {
    let cfg = &prep.cfg;
    let agent = cfg.agents.get(COMPACTION_AGENT);
    let prompt = agent
        .map(|a| a.prompt.trim())
        .filter(|p| !p.is_empty())
        .unwrap_or(ref_config::COMPACTION_PROMPT);
    let mut model_ref = match agent.and_then(|a| a.model.clone()) {
        Some(m) if cfg.model(&m).is_some() => m,
        Some(m) => {
            tracing::warn!(
                "compaction agent model {} is not configured; using the session model",
                m.key()
            );
            prep.model_ref.clone()
        }
        None => prep.model_ref.clone(),
    };
    if let Some(v) = agent.and_then(|a| a.variant.clone()) {
        model_ref.variant = Some(v);
    }
    // Agent options / temperature come from the compaction agent (if it exists).
    let opts_agent = if agent.is_some() {
        COMPACTION_AGENT
    } else {
        prep.agent.as_str()
    };
    let (provider, model) = crate::models::resolve(cfg, &model_ref, Some(opts_agent))?;
    Ok(CompactionSetup {
        provider,
        model,
        system: vec![prompt.to_string()],
    })
}

async fn summarize(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    upto: usize,
    cancel: &CancellationToken,
    inherited: ErrorScope,
) -> Result<String, String> {
    let cs = setup(prep)?;
    let options = crate::engine::option_scope(&cs.provider, &cs.model);
    let (history, mut scope) = {
        let st = s.lock();
        let (history, tail) = st.messages.split_at(upto.min(st.messages.len()));
        let mut scope = inherited.join(snapshot_scope(&st, options));
        for msg in tail {
            scope = scope.join(ErrorScope::message(msg));
        }
        (history.to_vec(), scope)
    };
    let max = retry_max_delay(&prep.cfg);
    let mut attempt = 0u32;
    let mut clipped = false;
    let model_label = format!("{}/{}", cs.provider.id, cs.model.id);
    let retry_now = s.lock().run.as_ref().map(|r| r.retry_now.clone());
    let mut current_note: Option<String> = None;
    // Prepare and clamp images once before the retry loop so retries do not re-read/re-resize disk.
    let draft = crate::convert::draft(&history, cs.model.images);
    scope = scope.join(draft.scope);
    let mut messages = crate::images::prepare_attachments(
        hub.store.clone(),
        draft,
        prep.cfg.clone(),
        None,
        &cs.provider,
        &cs.model,
    )
    .await?;
    if cancel.is_cancelled() {
        return Err(ABORTED.into());
    }
    messages.push(ChatMessage::User(vec![UserContent::Text(
        SUMMARY_REQUEST.into(),
    )]));
    let mut req = crate::images::clamp_request(
        ref_llm::Request {
            system: cs.system.clone(),
            messages,
            tools: vec![],
            session_id: s.id.clone(),
        },
        &cs.provider,
        &cs.model,
    )
    .await;
    loop {
        if clipped {
            clip_outputs(&mut req.messages, OVERFLOW_CLIP_BYTES);
        }
        {
            let mut st = s.lock();
            hub.set_status(&mut st, SessionStatus::Compacting);
        }
        hub.emit_from(
            s,
            SessionEvent::CompactionStream {
                reset: true,
                text_delta: String::new(),
                reasoning_delta: String::new(),
                model: Some(model_label.clone()),
                note: current_note.take(),
                done: false,
            },
        );
        let mut block_kinds: Vec<Option<BlockKind>> = Vec::new();
        let mut sink = |ev: StreamEvent| match ev {
            StreamEvent::BlockStart { index, kind } => {
                if index >= block_kinds.len() {
                    block_kinds.resize(index + 1, None);
                }
                block_kinds[index] = Some(kind);
            }
            StreamEvent::Delta { index, text } => {
                if text.is_empty() {
                    return;
                }
                match block_kinds.get(index).and_then(|k| k.as_ref()) {
                    Some(BlockKind::Reasoning) => {
                        hub.emit_from(
                            s,
                            SessionEvent::CompactionStream {
                                reset: false,
                                text_delta: String::new(),
                                reasoning_delta: text,
                                model: None,
                                note: None,
                                done: false,
                            },
                        );
                    }
                    Some(BlockKind::Text) | None => {
                        hub.emit_from(
                            s,
                            SessionEvent::CompactionStream {
                                reset: false,
                                text_delta: text,
                                reasoning_delta: String::new(),
                                model: None,
                                note: None,
                                done: false,
                            },
                        );
                    }
                    Some(BlockKind::ToolCall { .. }) => {}
                }
            }
            StreamEvent::BlockEnd { .. } | StreamEvent::Usage(_) => {}
        };
        if cancel.is_cancelled() {
            return Err(ABORTED.into());
        }
        crate::engine::check_request(hub, s, &s.lock(), prep)?;
        match ref_llm::stream(&cs.provider, &cs.model, &req, cancel, &mut sink).await {
            Ok(resp) => {
                let text: String = resp
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        AssistantBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.trim().is_empty() {
                    return Err("the model returned an empty summary".into());
                }
                return Ok(text.trim().to_string());
            }
            Err(raw) => {
                if raw.cancelled || cancel.is_cancelled() {
                    return Err(ABORTED.into());
                }
                if crate::images::learn(&cs.provider, &cs.model, &raw.message) {
                    req = crate::images::clamp_request(req, &cs.provider, &cs.model).await;
                    current_note = Some(
                        "Provider rejected image count; adjusting image limit and retrying…".into(),
                    );
                    continue;
                }
                let e = public_error(raw, scope);
                if e.context_overflow {
                    if clipped {
                        return Err(format!("history too large to summarize: {}", e.message));
                    }
                    clipped = true;
                    current_note = Some(
                        "History exceeded context limit; clipping oversized tool outputs and retrying…"
                            .into(),
                    );
                    continue;
                }
                if !e.retryable {
                    return Err(e.message);
                }
                attempt += 1;
                if let Some(limit) = hub.opts.retry_limit
                    && attempt >= limit
                {
                    return Err(e.message);
                }
                let d = backoff(
                    hub.opts.retry_base,
                    attempt,
                    max,
                    effective_retry_after(&prep.cfg, &e.retry_hints),
                    rand::random_range(-JITTER_FRACTION..=JITTER_FRACTION),
                );
                tracing::warn!(session = %s.id, reason = %log_reason(&e), ?d, "retrying compaction");
                if let Some(notify) = &retry_now {
                    let _ = futures_util::FutureExt::now_or_never(notify.notified());
                }
                let next_at = ref_proto::now_ms() + d.as_millis() as i64;
                let short = crate::util::truncate_chars(e.message.trim(), SHORT_ERROR_CHARS);
                {
                    let mut st = s.lock();
                    hub.set_status(
                        &mut st,
                        SessionStatus::Retrying {
                            attempt,
                            next_at,
                            error: format!("Compaction failed: {short}"),
                        },
                    );
                }
                current_note = Some(format!("Retrying after error (attempt {attempt}): {short}"));
                if let Some(notify) = &retry_now {
                    tokio::select! {
                        _ = tokio::time::sleep(d) => {}
                        _ = notify.notified() => {}
                        _ = cancel.cancelled() => return Err(ABORTED.into()),
                    }
                } else {
                    tokio::select! {
                        _ = tokio::time::sleep(d) => {}
                        _ = cancel.cancelled() => return Err(ABORTED.into()),
                    }
                }
            }
        }
    }
}

/// Manual `/compact` on an idle session (runs as the session's run task).
pub async fn manual(hub: Arc<Hub>, s: Arc<Session>, cancel: CancellationToken) {
    let prep = match crate::engine::prepare(&hub, &s, &cancel).await {
        Ok(p) => p,
        Err(e) => {
            hub.emit_from(
                &s,
                SessionEvent::Error {
                    text: format!("Compaction failed: {e}"),
                },
            );
            return;
        }
    };
    if let Err(e) = compact(&hub, &s, &prep, &cancel, ErrorScope::Plain).await {
        hub.emit_from(
            &s,
            SessionEvent::Error {
                text: format!("Compaction failed: {e}"),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::{Todo, TodoStatus};

    #[test]
    fn summary_text_empty_todos_matches_plain_format() {
        assert_eq!(
            summary_text("  did X  ", &[]),
            "[Context compacted. Summary of the conversation so far:]\n\ndid X\n\n[Continue from here.]"
        );
    }

    #[test]
    fn summary_text_non_empty_todos_includes_staleness_note() {
        let todos = vec![
            Todo {
                content: "Step 1".into(),
                status: TodoStatus::Completed,
            },
            Todo {
                content: "Step 2".into(),
                status: TodoStatus::InProgress,
            },
        ];
        assert_eq!(
            summary_text("did Step 1", &todos),
            "[Context compacted. Summary of the conversation so far:]\n\ndid Step 1\n\n[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]\n\n- [x] Step 1\n- [~] Step 2\n\n[Continue from here.]"
        );
    }
}
