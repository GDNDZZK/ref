mod common;

use common::*;
use ref_proto::{
    NotifyKind, Part, QuestionRequest, Request, ServerFrame, SessionEvent, SessionStatus, ToolState,
};
use ref_server::api;
use ref_server::hub::{Conn, Hub};
use ref_server::session::Session;
use serde_json::{Value, json};
use std::sync::Arc;

const CALL: &str = "q1";

fn one_question() -> Value {
    json!({"purpose": "ask", "questions": [{
        "question": "Which?",
        "header": "Pick",
        "options": [
            {"label": "A", "description": "first"},
            {"label": "B", "description": "second", "default": true},
        ],
    }]})
}

/// Round 0 asks `args`; the next round answers in text.
fn asking(args: Value) -> Handler {
    Arc::new(move |n, _| match n {
        0 => Reply::Tools(vec![tool(CALL, "question", args.clone())]),
        _ => Reply::Text("thanks".into()),
    })
}

struct Rig {
    hub: Arc<Hub>,
    conn: Arc<Conn>,
    session: Arc<Session>,
    mock: Mock,
}

async fn rig_with(handler: Handler, tweak: impl FnOnce(&mut ref_config::Config)) -> Rig {
    let mock = mock(handler).await;
    let mut cfg = config(&mock.url);
    tweak(&mut cfg);
    let (hub, work) = hub(cfg, "question");
    let session = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = attached_conn(&hub, &session).await;
    Rig {
        hub,
        conn,
        session,
        mock,
    }
}

async fn rig(handler: Handler) -> Rig {
    rig_with(handler, |_| {}).await
}

impl Rig {
    async fn request(&self, req: Request) -> Result<Value, ref_server::api::ApiError> {
        api::handle(&self.hub, &self.conn, req).await
    }

    async fn answer(
        &self,
        answers: Option<Vec<Vec<&str>>>,
    ) -> Result<Value, ref_server::api::ApiError> {
        let answers = answers.map(|a| {
            a.into_iter()
                .map(|e| e.into_iter().map(String::from).collect())
                .collect()
        });
        self.request(Request::QuestionReply {
            session_id: self.session.id.clone(),
            call_id: CALL.into(),
            answers,
        })
        .await
    }

    /// Waits until the model's question is pending.
    async fn asked(&self) -> QuestionRequest {
        wait_session(&self.session, "question pending", |s| {
            !s.lock().questions.is_empty()
        })
        .await;
        self.session.lock().questions[0].request.clone()
    }

    fn tool_state(&self) -> ToolState {
        match tool_parts(&self.session).remove(0) {
            Part::Tool { state, .. } => state,
            other => panic!("not a tool: {other:?}"),
        }
    }

    fn events(&self) -> Vec<SessionEvent> {
        events(&self.conn)
    }

    /// The result of the question as the model saw it in its next request.
    fn result_seen_by_the_model(&self) -> String {
        let bodies = self.mock.bodies();
        let results = tool_results(&bodies[1]);
        results[0]["content"].as_str().unwrap().to_string()
    }
}

fn is_resolved(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, SessionEvent::QuestionResolved { call_id } if call_id == CALL))
}

#[tokio::test]
async fn the_session_waits_for_the_answer_and_the_model_gets_it() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    let request = rig.asked().await;
    assert_eq!(request.call_id, CALL);
    assert_eq!(request.questions[0].options[1].label, "B");
    assert!(request.questions[0].options[1].default);

    assert_eq!(rig.session.info().status, SessionStatus::WaitingQuestion);
    assert!(rig.session.lock().run.is_some(), "the run waits");
    assert_eq!(rig.tool_state(), ToolState::Running);
    let listed = rig.hub.infos();
    assert!(
        listed
            .iter()
            .any(|i| i.status == SessionStatus::WaitingQuestion)
    );
    assert!(
        rig.events()
            .iter()
            .any(|e| matches!(e, SessionEvent::Question { request: r } if r.call_id == CALL))
    );

    // A window that attaches now sees the question again.
    let late = rig.hub.add_conn();
    late.lock().hello = true;
    let attach = Request::Attach {
        session_id: rig.session.id.clone(),
        foreground: true,
        limit: None,
        goal: None,
    };
    let res = api::handle(&rig.hub, &late, attach).await.unwrap();
    assert_eq!(res["snapshot"]["pending_questions"][0]["call_id"], CALL);

    rig.answer(Some(vec![vec!["A"]])).await.unwrap();
    wait_idle(&rig.session).await;
    assert_eq!(rig.tool_state(), ToolState::Done);
    assert_eq!(last_text(&rig.session), "thanks");
    assert_eq!(
        rig.result_seen_by_the_model(),
        "User has answered your questions: \"Which?\"=\"A\"."
    );
    assert!(is_resolved(&rig.events()));
    assert!(rig.session.lock().questions.is_empty());
    assert_eq!(rig.session.info().status, SessionStatus::Idle);
}

#[tokio::test]
async fn a_typed_answer_is_passed_on_as_text() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;
    rig.answer(Some(vec![vec![" my own idea "]])).await.unwrap();
    wait_idle(&rig.session).await;
    assert!(
        rig.result_seen_by_the_model()
            .contains("\"Which?\"=\"my own idea\"")
    );
}

#[tokio::test]
async fn a_dismissed_question_is_a_denied_call_and_the_turn_goes_on() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;
    rig.answer(None).await.unwrap();
    wait_idle(&rig.session).await;
    assert_eq!(rig.tool_state(), ToolState::Denied);
    assert!(rig.result_seen_by_the_model().contains("dismissed"));
    assert_eq!(last_text(&rig.session), "thanks");
}

#[tokio::test]
async fn the_first_valid_reply_wins_and_a_bad_one_changes_nothing() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;

    let two = rig.answer(Some(vec![vec!["A", "B"]])).await.unwrap_err();
    assert!(two.message.contains("one answer"), "{two}");
    assert_eq!(two.code, None);
    let count = rig.answer(Some(vec![])).await.unwrap_err();
    assert!(count.message.contains("Expected 1"), "{count}");
    assert_eq!(count.code, None);
    assert_eq!(rig.session.lock().questions.len(), 1, "still waiting");

    rig.answer(Some(vec![vec!["B"]])).await.unwrap();
    let late = rig.answer(Some(vec![vec!["A"]])).await.unwrap_err();
    assert_eq!(late.code, Some(ref_proto::ERR_NO_PENDING_QUESTION));
    wait_idle(&rig.session).await;
    assert!(rig.result_seen_by_the_model().contains("\"Which?\"=\"B\""));
}

#[tokio::test]
async fn an_interrupt_ends_the_wait_and_tells_the_clients() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;
    rig.events();
    let abort = Request::Abort {
        session_id: rig.session.id.clone(),
    };
    rig.request(abort).await.unwrap();
    wait_idle(&rig.session).await;
    assert_eq!(rig.tool_state(), ToolState::Cancelled);
    assert!(is_resolved(&rig.events()));
    assert!(rig.session.lock().questions.is_empty());
    let late = rig.answer(None).await.unwrap_err();
    assert_eq!(late.code, Some(ref_proto::ERR_NO_PENDING_QUESTION));
}

#[tokio::test]

async fn undo_ends_the_wait_too() {
    let rig = rig(asking(one_question())).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;
    rig.events();
    let undo = Request::Undo {
        session_id: rig.session.id.clone(),
        message_id: None,
    };
    rig.request(undo).await.unwrap();
    assert!(is_resolved(&rig.events()));
    assert!(rig.session.lock().questions.is_empty());
    assert!(messages(&rig.session).is_empty());
    assert_eq!(rig.session.info().status, SessionStatus::Idle);
}

#[tokio::test]
async fn a_malformed_call_goes_back_to_the_model_without_waiting() {
    let rig = rig(asking(json!({"purpose": "ask", "questions": []}))).await;
    prompt(&rig.hub, &rig.session, "go");
    wait_idle(&rig.session).await;
    assert_eq!(rig.tool_state(), ToolState::Error);
    assert!(rig.result_seen_by_the_model().contains("1 to 4"));
}

#[tokio::test]
async fn a_denying_permission_removes_the_tool() {
    let tool_names = |rig: &Rig| -> Vec<String> {
        rig.mock.bodies()[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect()
    };
    let open = rig(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    prompt(&open.hub, &open.session, "go");
    wait_idle(&open.session).await;
    assert!(tool_names(&open).contains(&"question".to_string()));

    let closed = rig_with(Arc::new(|_, _| Reply::Text("ok".into())), |cfg| {
        cfg.agents.get_mut(BUILD).unwrap().permission = perms(json!({"question": "deny"}));
    })
    .await;
    prompt(&closed.hub, &closed.session, "go");
    wait_idle(&closed.session).await;
    assert!(!tool_names(&closed).contains(&"question".to_string()));
}

#[tokio::test]
async fn a_window_that_is_not_looking_gets_a_notification() {
    let rig = rig(asking(one_question())).await;
    let away = rig.hub.add_conn();
    {
        let mut c = away.lock();
        c.hello = true;
        c.notify = [NotifyKind::Question].into_iter().collect();
    }
    prompt(&rig.hub, &rig.session, "go");
    rig.asked().await;
    let notes: Vec<_> = away
        .out
        .drain()
        .into_iter()
        .filter_map(|f| match f {
            ServerFrame::Notify {
                notify_kind,
                detail,
                ..
            } => Some((notify_kind, detail)),
            _ => None,
        })
        .collect();
    assert_eq!(notes, [(NotifyKind::Question, Some("Which?".to_string()))]);

    // The same question shown in a window in front is not announced.
    rig.answer(Some(vec![vec!["A"]])).await.unwrap();
    wait_idle(&rig.session).await;
    let focus = Request::SetFocus {
        focused: true,
        sessions: vec![rig.session.id.clone()],
    };
    api::handle(&rig.hub, &away, focus).await.unwrap();
    away.out.drain();
    rig.mock.bodies.lock().unwrap().clear();
    prompt(&rig.hub, &rig.session, "again");
    wait_until("asked again", TIMEOUT, {
        let s = rig.session.clone();
        move || s.lock().questions.len() == 1
    })
    .await;
    assert!(
        away.out
            .drain()
            .iter()
            .all(|f| !matches!(f, ServerFrame::Notify { .. }))
    );
}

#[tokio::test]
async fn late_permission_reply_has_the_error_code_and_text() {
    let rig = rig(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let err = rig
        .request(Request::PermissionReply {
            session_id: rig.session.id.clone(),
            call_id: "missing".into(),
            allow: true,
            always: false,
        })
        .await
        .unwrap_err();
    assert_eq!(err.message, ref_proto::NO_PENDING_PERMISSION);
    assert_eq!(err.code, Some(ref_proto::ERR_NO_PENDING_PERMISSION));
}

#[tokio::test]
async fn late_question_reply_over_websocket_carries_error_code() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let dir = temp_dir("q-ws-code");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (auth, _) = ref_server::ws::resolve_hosts(&["127.0.0.1".into()], String::new());
    let r = ref_server::start(hub_options(config(&m.url), &dir), "127.0.0.1", 0, auth)
        .await
        .unwrap();
    let url = format!("ws://127.0.0.1:{}/", r.addr.port());
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    async fn send(ws: &mut Ws, id: u64, req: Request) {
        let t = serde_json::to_string(&ref_proto::ClientFrame { id: Some(id), req }).unwrap();
        ws.send(WsMsg::text(t)).await.unwrap();
    }
    async fn next_resp(ws: &mut Ws, target: u64) -> Value {
        while let Some(Ok(WsMsg::Text(t))) = ws.next().await {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["kind"] == "response" && v["id"] == target {
                return v;
            }
        }
        panic!("socket closed before response {target}");
    }
    send(
        &mut ws,
        1,
        Request::Hello {
            client: "test".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: work.to_string_lossy().into(),
            token: None,
            notify: vec![],
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    )
    .await;
    assert_eq!(next_resp(&mut ws, 1).await["ok"], true);

    send(
        &mut ws,
        2,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
    )
    .await;
    let created = next_resp(&mut ws, 2).await;
    let sid = created["result"]["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    send(
        &mut ws,
        3,
        Request::QuestionReply {
            session_id: sid,
            call_id: "missing".into(),
            answers: None,
        },
    )
    .await;
    let resp = next_resp(&mut ws, 3).await;
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"], ref_proto::NO_PENDING_QUESTION);
    assert_eq!(resp["code"], ref_proto::ERR_NO_PENDING_QUESTION);
}
