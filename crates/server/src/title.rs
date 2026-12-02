//! Asynchronous session title generation (one attempt, failures ignored).

use crate::hub::Hub;
use crate::session::Session;
use ref_llm::{AssistantBlock, ChatMessage, UserContent};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Longest generated title, in characters.
const MAX_TITLE_CHARS: usize = 100;

/// Characters of the first user text sent to the model.
const MAX_INPUT_CHARS: usize = 2000;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

pub const TITLE_TOOL_NAME: &str = "set_title";

pub const TITLE_PROMPT: &str = "Generate a short title (max 8 words, same language as the user) for this conversation. You MUST submit the title by calling the `set_title` tool, and do NOT output a plain-text reply.";

fn title_tool_def() -> ref_llm::ToolDef {
    ref_llm::ToolDef {
        name: TITLE_TOOL_NAME.into(),
        description: "Submit a short title for this conversation.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Short conversation title (max 8 words, same language as the user)."
                }
            },
            "required": ["title"],
            "additionalProperties": false
        }),
    }
}

fn title_model_ref(
    cfg: &ref_config::Config,
    session_model: &ref_proto::ModelRef,
) -> ref_proto::ModelRef {
    if let Some(small) = cfg.small_model.clone().filter(|m| cfg.model(m).is_some()) {
        small
    } else {
        ref_proto::ModelRef {
            provider: session_model.provider.clone(),
            model: session_model.model.clone(),
            variant: None,
        }
    }
}

fn extract_title_from_blocks(blocks: &[AssistantBlock]) -> Option<String> {
    blocks.iter().find_map(|b| {
        let AssistantBlock::ToolCall {
            name, arguments, ..
        } = b
        else {
            return None;
        };
        if name != TITLE_TOOL_NAME {
            return None;
        }
        let parsed: serde_json::Value = serde_json::from_str(arguments).ok()?;
        let raw = parsed.get("title")?.as_str()?;
        clean_title(raw)
    })
}

/// Clean a model reply into a title: first non-empty line, quotes / label stripped, <= `MAX_TITLE_CHARS`.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").unwrap_or(line).trim();
    let line = line
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '#'))
        .trim();
    let line = line.trim_end_matches('.').trim();
    if line.is_empty() {
        return None;
    }
    Some(crate::util::truncate_chars(line, MAX_TITLE_CHARS))
}

/// Normalize a user-supplied session title: collapse whitespace/newlines to single spaces,
/// reject empty titles, and cap at `MAX_TITLE_CHARS`.
pub(crate) fn normalize_manual_title(raw: &str) -> Result<String, String> {
    let normalized: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Err("Title cannot be empty.".into());
    }
    Ok(crate::util::truncate_chars(&normalized, MAX_TITLE_CHARS))
}

pub(crate) async fn generate(hub: Arc<Hub>, s: Arc<Session>, first_text: String) {
    let (cfg, model_ref) = {
        let st = s.lock();
        (st.cfg.clone(), st.info.model.clone())
    };
    let mref = title_model_ref(&cfg, &model_ref);
    let (provider, model) = match crate::models::resolve(&cfg, &mref, None) {
        Ok(pm) => pm,
        Err(e) => {
            tracing::debug!(session = %s.id, error = %e, "title model unavailable");
            return;
        }
    };
    let text = crate::util::truncate_chars(&first_text, MAX_INPUT_CHARS);
    let req = ref_llm::Request {
        system: vec![TITLE_PROMPT.into()],
        messages: vec![ChatMessage::User(vec![UserContent::Text(format!(
            "{TITLE_PROMPT}\n\n{text}"
        ))])],
        tools: vec![title_tool_def()],
        session_id: format!("{}-title", s.id),
    };
    let cancel = CancellationToken::new();
    let shutdown = hub.shutdown.clone();
    let mut sink = |_e: ref_llm::StreamEvent| {};
    let res = tokio::select! {
        r = ref_llm::stream(&provider, &model, &req, &cancel, &mut sink) => r,
        _ = shutdown.cancelled() => return,
        _ = tokio::time::sleep(REQUEST_TIMEOUT) => {
            tracing::debug!(session = %s.id, "title generation timed out");
            return;
        }
    };
    let Ok(resp) = res else {
        tracing::debug!(session = %s.id, "title generation failed");
        return;
    };
    let Some(title) = extract_title_from_blocks(&resp.blocks) else {
        tracing::debug!(session = %s.id, "title reply missing set_title tool call");
        return;
    };
    {
        let mut st = s.lock();
        if st.closed || st.title_manual {
            return;
        }
        st.info.title = title;
        hub.emit_info(&st);
    }
    crate::ops::persist(&hub, &s);
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean() {
        assert_eq!(
            super::clean_title("\n\"Fix the build.\"\nmore").as_deref(),
            Some("Fix the build")
        );
        assert_eq!(
            super::clean_title("Title: 修复构建").as_deref(),
            Some("修复构建")
        );
        assert_eq!(super::clean_title("  "), None);
    }

    #[test]
    fn normalize_manual_title_collapses_validates_and_truncates() {
        assert_eq!(
            super::normalize_manual_title("  fix\n\n  parser\tbug  ").unwrap(),
            "fix parser bug"
        );
        assert_eq!(
            super::normalize_manual_title(""),
            Err("Title cannot be empty.".into())
        );
        assert_eq!(
            super::normalize_manual_title("   \n\t  "),
            Err("Title cannot be empty.".into())
        );
        let exact = "é".repeat(super::MAX_TITLE_CHARS);
        assert_eq!(super::normalize_manual_title(&exact).unwrap(), exact);
        let over = "é".repeat(super::MAX_TITLE_CHARS + 5);
        assert_eq!(
            super::normalize_manual_title(&over).unwrap(),
            format!("{}…", "é".repeat(super::MAX_TITLE_CHARS))
        );
    }

    #[test]
    fn extract_title_requires_set_title_tool_call() {
        use super::{TITLE_TOOL_NAME, extract_title_from_blocks};
        use ref_llm::AssistantBlock;

        let ok = vec![AssistantBlock::ToolCall {
            id: "c1".into(),
            name: TITLE_TOOL_NAME.into(),
            arguments: r#"{"title":"修复构建失败"}"#.into(),
            provider_data: None,
        }];
        assert_eq!(
            extract_title_from_blocks(&ok).as_deref(),
            Some("修复构建失败")
        );

        let with_chatter = vec![
            AssistantBlock::Text("好的，我现在帮你看看。".into()),
            AssistantBlock::ToolCall {
                id: "c1".into(),
                name: TITLE_TOOL_NAME.into(),
                arguments: r#"{"title":"\"Fix parser bug.\""}"#.into(),
                provider_data: None,
            },
        ];
        assert_eq!(
            extract_title_from_blocks(&with_chatter).as_deref(),
            Some("Fix parser bug")
        );

        let text_only = vec![AssistantBlock::Text("好的，我现在帮你排查".into())];
        assert_eq!(extract_title_from_blocks(&text_only), None);

        let wrong_tool = vec![AssistantBlock::ToolCall {
            id: "c1".into(),
            name: "other_tool".into(),
            arguments: r#"{"title":"Wrong tool"}"#.into(),
            provider_data: None,
        }];
        assert_eq!(extract_title_from_blocks(&wrong_tool), None);

        let bad_json = vec![AssistantBlock::ToolCall {
            id: "c1".into(),
            name: TITLE_TOOL_NAME.into(),
            arguments: "{not json".into(),
            provider_data: None,
        }];
        assert_eq!(extract_title_from_blocks(&bad_json), None);

        let missing_field = vec![AssistantBlock::ToolCall {
            id: "c1".into(),
            name: TITLE_TOOL_NAME.into(),
            arguments: r#"{"name":"no title"}"#.into(),
            provider_data: None,
        }];
        assert_eq!(extract_title_from_blocks(&missing_field), None);
    }

    #[test]
    fn title_model_ref_respects_small_model_and_never_inherits_session_variant() {
        use super::title_model_ref;
        use ref_config::{Config, ModelConfig, ProviderConfig};
        use ref_proto::ModelRef;
        use std::collections::BTreeMap;

        let mut models = BTreeMap::new();
        models.insert(
            "main".into(),
            ModelConfig {
                key: "main".into(),
                id: "main".into(),
                ..Default::default()
            },
        );
        models.insert(
            "small".into(),
            ModelConfig {
                key: "small".into(),
                id: "small".into(),
                ..Default::default()
            },
        );
        let mut cfg = Config::default();
        cfg.providers.insert(
            "p".into(),
            ProviderConfig {
                id: "p".into(),
                name: "P".into(),
                models,
                ..Default::default()
            },
        );

        let session_model = ModelRef::parse("p/main#high").unwrap();

        // No small_model: falls back to session provider/model, variant cleared.
        assert_eq!(
            title_model_ref(&cfg, &session_model),
            ModelRef {
                provider: "p".into(),
                model: "main".into(),
                variant: None,
            }
        );

        // small_model without #variant: uses small_model with variant: None.
        cfg.small_model = ModelRef::parse("p/small");
        assert_eq!(
            title_model_ref(&cfg, &session_model),
            ModelRef {
                provider: "p".into(),
                model: "small".into(),
                variant: None,
            }
        );

        // small_model with #low: preserves small_model's low variant.
        cfg.small_model = ModelRef::parse("p/small#low");
        assert_eq!(
            title_model_ref(&cfg, &session_model),
            ModelRef {
                provider: "p".into(),
                model: "small".into(),
                variant: Some("low".into()),
            }
        );
    }
}
