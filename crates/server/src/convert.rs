//! Conversion of the stored transcript into provider-neutral chat messages.
//! Tool call arguments are replayed byte-identically (raw JSON incl. `purpose`) for cache hits.

use crate::attachments::Key;
use crate::toolset::PURPOSE_KEY;
use ref_llm::{AssistantBlock, ChatMessage, UserContent};
use ref_proto::{Message, MessageSource, Part, Role, ToolState};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::LazyLock;

const IMAGE_OMITTED: &str = "[image omitted: model does not support image input]";
pub(crate) const IMAGE_UNAVAILABLE: &str = "[image unavailable]";

/// Arguments sent for a tool call that streamed none.
const EMPTY_ARGUMENTS: &str = "{}";

/// Result sent for a tool call that produced no output.
const NO_OUTPUT: &str = "(no output)";

/// Index of the last compaction summary (0 if the session was never compacted). Messages
/// before it stay in the transcript (visible to users) but are not sent to the model.
pub(crate) fn effective_start(messages: &[Message]) -> usize {
    messages
        .iter()
        .rposition(|m| m.role == Role::User && m.source == MessageSource::Compaction)
        .unwrap_or(0)
}

/// Whether provider diagnostics can be shown verbatim. Independent of vision support.
#[derive(Clone, Copy)]
pub(crate) enum ErrorScope {
    Plain,
    Protected,
}

impl ErrorScope {
    pub(crate) fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Plain, Self::Plain) => Self::Plain,
            _ => Self::Protected,
        }
    }

    pub(crate) fn message(m: &Message) -> Self {
        // Includes a summary at index zero: effective_start cannot distinguish that
        // from a complete, uncompacted history.
        let summary = m.role == Role::User && m.source == MessageSource::Compaction;
        let goal_images = m
            .goal_context
            .as_ref()
            .is_some_and(|g| !g.images.is_empty());
        let images = m.parts.iter().any(|part| match part {
            Part::Image { .. } => true,
            Part::Tool { images, .. } => !images.is_empty(),
            _ => false,
        });
        if summary || goal_images || images {
            Self::Protected
        } else {
            Self::Plain
        }
    }
}

/// A request copy, not ready to send until `images::prepare_attachments` fills its slots.
pub(crate) struct ChatDraft {
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) slots: Vec<ImageSlot>,
    pub(crate) scope: ErrorScope,
}

/// Indices in the *output*, including any goal prefix and earlier tool results. The
/// indexed block is an image placeholder for vision, the omission text otherwise.
pub(crate) struct ImageSlot {
    pub(crate) chat: usize,
    pub(crate) part: usize,
    pub(crate) ordinal: usize,
    pub(crate) key: Key,
}

/// Token estimation only: count images without doing any IO under the session lock.
pub(crate) fn to_chat(messages: &[Message], images: bool) -> Vec<ChatMessage> {
    draft(messages, images).messages
}

/// Only the effective context can contribute attachment slots.
pub(crate) fn draft(messages: &[Message], images: bool) -> ChatDraft {
    let mut slots = Vec::new();
    let messages = &messages[effective_start(messages)..];
    let mut out = Vec::with_capacity(messages.len() * 2);
    let mut scope = ErrorScope::Plain;
    for m in messages {
        if matches!(scope, ErrorScope::Plain) {
            scope = ErrorScope::message(m);
        }
        match m.role {
            Role::User => {
                let mut content = Vec::new();
                if let Some(goal) = &m.goal_context {
                    content.push(UserContent::Text(goal.text.clone()));
                    for img in &goal.images {
                        if images {
                            content.push(UserContent::Image(img.clone()));
                        } else {
                            content.push(UserContent::Text(IMAGE_OMITTED.into()));
                        }
                    }
                }
                user_content(m, images, out.len(), &mut content, &mut slots);
                if !content.is_empty() {
                    out.push(ChatMessage::User(content));
                }
            }
            Role::Assistant => {
                let Some((assistant, results)) = assistant_chat(m) else {
                    continue;
                };
                out.push(assistant);
                out.extend(results);
            }
        }
    }
    ChatDraft {
        messages: out,
        slots,
        scope,
    }
}

/// Text can supply display numbers (including gaps), never select a file. Bound
/// the set by the number of images even if a prompt has many literal labels.
fn ordinals(m: &Message) -> Vec<usize> {
    static LABEL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[Image ([0-9]+)\]").expect("regex"));
    let count = m
        .parts
        .iter()
        .filter(|p| matches!(p, Part::Image { .. }))
        .count();
    let mut numbers = BTreeSet::new();
    for part in &m.parts {
        let Part::Text { text, .. } = part else {
            continue;
        };
        for label in LABEL.captures_iter(text) {
            let Ok(n) = label[1].parse::<usize>() else {
                return (1..=count).collect();
            };
            if n != 0 && numbers.insert(n) && numbers.len() > count {
                return (1..=count).collect();
            }
        }
    }
    if numbers.len() == count {
        numbers.into_iter().collect()
    } else {
        (1..=count).collect()
    }
}

fn user_content(
    m: &Message,
    images: bool,
    chat: usize,
    content: &mut Vec<UserContent>,
    slots: &mut Vec<ImageSlot>,
) {
    let mut numbers = None;
    let mut index = 0;
    for p in &m.parts {
        match p {
            Part::Text { text, .. } => content.push(UserContent::Text(text.clone())),
            Part::Image { image, .. } => {
                let position = index;
                index += 1; // Legacy and damaged images still occupy their positions.
                if m.source == MessageSource::Human && image.is_stub() {
                    let Ok(Some(key)) = Key::parse(image) else {
                        content.push(UserContent::Text(IMAGE_UNAVAILABLE.into()));
                        continue;
                    };
                    slots.push(ImageSlot {
                        chat,
                        part: content.len(),
                        ordinal: numbers.get_or_insert_with(|| ordinals(m))[position],
                        key,
                    });
                }
                if images {
                    content.push(UserContent::Image(image.clone()));
                } else {
                    content.push(UserContent::Text(IMAGE_OMITTED.into()));
                }
            }
            _ => {}
        }
    }
}

/// The assistant message and the tool results that follow it; `None` when nothing is left
/// to send.
fn assistant_chat(m: &Message) -> Option<(ChatMessage, Vec<ChatMessage>)> {
    let mut blocks = Vec::new();
    let mut results = Vec::new();
    for p in &m.parts {
        match p {
            Part::Text { text, .. } if !text.is_empty() => {
                blocks.push(AssistantBlock::Text(text.clone()));
            }
            Part::Reasoning {
                text,
                provider_data,
                ..
            } if !text.is_empty() || provider_data.is_some() => {
                blocks.push(AssistantBlock::Reasoning {
                    text: text.clone(),
                    provider_data: provider_data.clone(),
                });
            }
            Part::Tool {
                call_id,
                name,
                raw_input,
                provider_data,
                state,
                output,
                images,
                ..
            } => {
                let arguments = if raw_input.trim().is_empty() {
                    EMPTY_ARGUMENTS.to_string()
                } else {
                    raw_input.clone()
                };
                blocks.push(AssistantBlock::ToolCall {
                    id: call_id.clone(),
                    name: name.clone(),
                    arguments,
                    provider_data: provider_data.clone(),
                });
                results.push(ChatMessage::ToolResult {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    content: tool_output_text(output.as_deref()),
                    images: images.clone(),
                    is_error: matches!(
                        state,
                        ToolState::Error | ToolState::Denied | ToolState::Cancelled
                    ),
                });
            }
            _ => {}
        }
    }
    if blocks.is_empty() {
        return None;
    }
    let origin = m
        .model
        .as_ref()
        .map(|r| (r.provider.clone(), r.model.clone()));
    Some((ChatMessage::Assistant { blocks, origin }, results))
}

/// The tool result text; an empty output is replaced by a note.
fn tool_output_text(output: Option<&str>) -> String {
    match output {
        Some(o) if !o.is_empty() => o.to_string(),
        _ => NO_OUTPUT.to_string(),
    }
}

/// Parse streamed tool arguments: returns (input without `purpose`, purpose).
pub(crate) fn parse_tool_input(raw: &str) -> Result<(Value, String), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok((Value::Object(Map::new()), String::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut o)) => {
            let purpose = match o.remove(PURPOSE_KEY) {
                Some(Value::String(s)) => s,
                Some(other) if !other.is_null() => other.to_string(),
                _ => String::new(),
            };
            Ok((Value::Object(o), purpose))
        }
        Ok(_) => Err("arguments must be a JSON object".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Extract a complete `"purpose": "..."` string from partial JSON.
pub(crate) fn partial_purpose(raw: &str) -> Option<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(&format!(r#""{PURPOSE_KEY}"\s*:\s*"((?:[^"\\]|\\.)*)""#)).expect("regex")
    });
    let c = re.captures(raw)?;
    let lit = format!("\"{}\"", c.get(1)?.as_str());
    serde_json::from_str::<String>(&lit).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_follow_sources_not_slots() {
        use crate::session::{new_message, user_message};
        use ref_proto::{GoalInjection, ImageData};

        let plain = user_message(MessageSource::Human, "file:test".into(), vec![]);
        let mut goal = plain.clone();
        let image = ImageData::new("image/png", "YQ==");
        goal.goal_context = Some(GoalInjection {
            text: "goal".into(),
            images: vec![image.clone()],
        });
        let tool = Part::Tool {
            call_id: "test".into(),
            name: "read".into(),
            purpose: String::new(),
            input: Value::Null,
            raw_input: String::new(),
            state: ToolState::Done,
            output: None,
            meta: None,
            images: vec![image.clone()],
            time: 0,
            time_end: None,
            run_at: None,
            provider_data: None,
        };
        let summary = user_message(MessageSource::Compaction, "summary".into(), vec![]);
        let source = draft(std::slice::from_ref(&plain), false).scope;
        assert!(matches!(source, ErrorScope::Plain));
        for history in [
            vec![summary.clone()],
            vec![plain, summary],
            vec![goal],
            vec![new_message(
                Role::Assistant,
                MessageSource::Human,
                vec![tool],
            )],
            vec![user_message(
                MessageSource::Human,
                String::new(),
                vec![image],
            )],
            vec![user_message(
                MessageSource::Human,
                String::new(),
                vec![ImageData::default()],
            )],
        ] {
            for vision in [false, true] {
                let draft = draft(&history, vision);
                assert!(draft.slots.is_empty());
                assert!(matches!(draft.scope, ErrorScope::Protected));
            }
        }
    }

    #[test]
    fn slot_indices_follow_chat_not_transcript_or_labels() {
        use crate::session::{new_message, user_message};
        use ref_proto::{GoalInjection, ImageData};

        let old = ImageData::new("image/png", "YQ==");
        let reference = ImageData {
            mime: "image/png".into(),
            data: String::new(),
            id: Some(format!("blob:v1:{}", "ab".repeat(32))),
            size: Some(80),
        };
        let mut prompt = user_message(
            MessageSource::Human,
            "[Image 9] [Image 5] [Image 1]".into(),
            vec![old.clone(), ImageData::default(), reference],
        );
        prompt.goal_context = Some(GoalInjection {
            text: "goal [Image 6]".into(),
            images: vec![old],
        });
        let mut history = vec![
            prompt.clone(),
            user_message(MessageSource::Compaction, "summary".into(), vec![]),
            new_message(Role::Assistant, MessageSource::Human, vec![]),
            prompt,
        ];
        for vision in [true, false] {
            let draft = draft(&history, vision);
            assert_eq!(draft.slots.len(), 1);
            let slot = &draft.slots[0];
            assert_eq!((slot.chat, slot.part, slot.ordinal), (1, 5, 9));
            let ChatMessage::User(parts) = &draft.messages[1] else {
                panic!("expected user content");
            };
            assert!(matches!(&parts[4], UserContent::Text(t) if t == IMAGE_UNAVAILABLE));
            assert_eq!(matches!(parts[5], UserContent::Image(_)), vision);
        }
        history[3].parts.remove(0);
        assert_eq!(draft(&history, true).slots[0].ordinal, 3);
        history[3].source = MessageSource::Shell;
        assert!(draft(&history, true).slots.is_empty());
    }

    #[test]
    fn purpose_parse() {
        let (v, p) = parse_tool_input(r#"{"purpose":"look","path":"a"}"#).unwrap();
        assert_eq!(p, "look");
        assert_eq!(v, serde_json::json!({"path":"a"}));
        assert!(parse_tool_input("{bad").is_err());
        assert_eq!(
            partial_purpose(r#"{"purpose": "re\"ad", "pa"#).as_deref(),
            Some("re\"ad")
        );
        assert_eq!(partial_purpose(r#"{"purpose": "rea"#), None);
    }
}
