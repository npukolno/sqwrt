#![cfg(unix)]
//! A Devin account against a fake Devin CLI that speaks ACP on stdio: the
//! sign-in through Devin's browser page, the model list of a new session, a
//! turn that ends in a tool call written as an envelope, the turn after its
//! result, and a session token the CLI does not accept.

use std::path::PathBuf;

use futures::StreamExt;
use serde_json::json;
use sqwrt_llm::{ContentBlock, LlmError, Message, Provider, Request, Role, StopReason, StreamEvent, ToolSpec};
use sqwrt_providers::oauth::{self, Login, OAuthToken};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, devin};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SCRIPT: &str = r#"#!/bin/sh
log='LOG'
echo "ARGS $*|HOME=$HOME|KEY=$WINDSURF_API_KEY" >> "$log"
if [ "$1" = auth ]; then
  if [ "$WINDSURF_API_KEY" = 'devin-session-token$good' ]; then
    printf 'Logged in (via Devin).\n\nUser:\n  Name:              dev\n  Email:             dev@x\n\nAccount:\n  Plan:              Max\n'
  else
    echo 'Not logged in.'
  fi
  exit 0
fi
say() { printf '%s\n' "$1"; }
chunk() { say '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"'"$1"'","content":{"type":"text","text":"'"$2"'"}}}}'; }
while IFS= read -r line; do
  printf 'IN %s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) say '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1}}' ;;
    *'"method":"session/new"'*)
      if [ "$WINDSURF_API_KEY" != 'devin-session-token$good' ]; then
        say '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32000,"message":"Authentication required"}}'
      else
        say '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"s1","configOptions":[{"id":"mode","options":[]},{"id":"model","options":[{"value":"claude-opus-5-5-medium","name":"Claude Opus 5.5","_meta":{"cognition.ai/supportsImages":true}},{"value":"swe-2-flash-medium","name":"SWE-2 Flash","_meta":{"cognition.ai/supportsImages":false}}]}]}}'
      fi ;;
    *'"method":"session/prompt"'*'[Result of bash]'*)
      chunk agent_message_chunk 'Two files: '
      chunk agent_message_chunk 'a.rs'
      say '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn","usage":{"inputTokens":20,"outputTokens":4}}}' ;;
    *'"method":"session/prompt"'*)
      say '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"s1"}}'
      IFS= read -r reply
      printf 'REPLY %s\n' "$reply" >> "$log"
      chunk agent_thought_chunk 'Listing first.'
      chunk agent_message_chunk '<to'
      chunk agent_message_chunk 'ol>{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}</tool>'
      say '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":5,"cachedReadTokens":2}}}' ;;
  esac
done
"#;

/// The fake CLI, once per test binary, and the file it writes what it saw to.
fn fake_cli() -> PathBuf {
    static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sqwrt-fake-devin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let bin = dir.join("devin");
        std::fs::write(&bin, SCRIPT.replace("'LOG'", &format!("'{}'", log.display()))).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        devin::use_binary_for_tests(bin);
        log
    })
    .clone()
}

fn token(key: &str) -> OAuthToken {
    serde_json::from_value(json!({ "service": "devin", "email": "dev@x", "access_token": key })).unwrap()
}

fn pool(key: &str) -> Pool {
    let mut creds = Credentials::default();
    creds.set("devin", "dev@x", Secret::OAuth(token(key)));
    let config = ProviderConfig {
        id: "devin".into(),
        protocol: Protocol::Acp,
        base_url: devin::BASE.into(),
        strategy: sqwrt_providers::Strategy::FillFirst,
        accounts: vec!["dev@x".into()],
        models: vec![],
    };
    Pool::new(reqwest::Client::new(), &config, &creds).unwrap()
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        model: "claude-opus-5-5-medium".into(),
        system: Some("You are sqwrt.".into()),
        messages,
        tools: vec![ToolSpec { name: "bash".into(), description: "run a command".into(), input_schema: json!({ "type": "object" }) }],
        max_tokens: 1000,
        effort: None,
        cache_key: None,
        web_search: false,
    }
}

#[tokio::test]
async fn a_turn_through_the_devin_cli_ends_in_a_tool_call_and_the_next_in_an_answer() {
    let log = fake_cli();
    let pool = pool("devin-session-token$good");

    let models = pool.models().await.unwrap();
    assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-opus-5-5-medium", "swe-2-flash-medium"]);
    assert_eq!((models[0].name.as_deref(), models[0].vision, models[1].vision), (Some("Claude Opus 5.5"), Some(true), Some(false)));

    let events: Vec<StreamEvent> = pool.stream(request(vec![Message::user_text("list files")])).map(|e| e.unwrap()).collect().await;
    assert_eq!(events[0], StreamEvent::Account("dev@x".into()));
    assert!(events.contains(&StreamEvent::ReasoningDelta("Listing first.".into())));
    let call = events.iter().find_map(|e| match e {
        StreamEvent::ToolUse { id, name, input } => Some((id.clone(), name.clone(), input.clone())),
        _ => None,
    });
    let (id, name, input) = call.expect("a tool call");
    assert_eq!((name.as_str(), input["command"].as_str()), ("bash", Some("ls")));
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::TextDelta(t) if t.contains("<to"))), "the envelope is not shown: {events:?}");
    assert!(events.iter().any(|e| matches!(e, StreamEvent::Usage(t) if t.input == 10 && t.output == 5 && t.cache_read == 2)));
    assert_eq!(events.last(), Some(&StreamEvent::Done { stop: StopReason::ToolUse }));

    let seen = std::fs::read_to_string(&log).unwrap();
    let run = seen.lines().rev().find(|l| l.starts_with("ARGS acp")).unwrap();
    assert!(run.contains("--agent-type summarizer") && run.contains("--model claude-opus-5-5-medium"), "{run}");
    assert!(run.contains("KEY=devin-session-token$good"), "{run}");
    let home = dirs::home_dir().unwrap();
    assert!(!run.contains(&format!("HOME={}|", home.display())), "the CLI runs in a home of its own: {run}");
    assert!(seen.contains(r#"REPLY {"id":99,"jsonrpc":"2.0","result":{"outcome":{"outcome":"cancelled"}}}"#), "nothing is permitted:\n{seen}");
    let prompt = seen.lines().rev().find(|l| l.contains("session/prompt")).unwrap();
    assert!(prompt.contains("[Tools]") && prompt.contains("You are sqwrt.") && prompt.contains("list files"), "{prompt}");

    // The result goes back, and the model answers.
    let next = request(vec![
        Message::user_text("list files"),
        Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: id.clone(), name, input }] },
        Message { role: Role::User, content: vec![ContentBlock::ToolResult { tool_use_id: id, content: "a.rs".into(), is_error: false }] },
    ]);
    let events: Vec<StreamEvent> = pool.stream(next).map(|e| e.unwrap()).collect().await;
    let text: String = events.iter().filter_map(|e| if let StreamEvent::TextDelta(t) = e { Some(t.as_str()) } else { None }).collect();
    assert_eq!(text, "Two files: a.rs");
    assert_eq!(events.last(), Some(&StreamEvent::Done { stop: StopReason::EndTurn }));
}

#[tokio::test]
async fn a_token_the_cli_refuses_signs_the_account_out() {
    fake_cli();
    let pool = pool("devin-session-token$stale");
    let mut events = pool.stream(request(vec![Message::user_text("hi")]));
    assert_eq!(events.next().await.unwrap().unwrap(), StreamEvent::Account("dev@x".into()));
    let err = events.next().await.unwrap().unwrap_err();
    assert!(matches!(&err, LlmError::Api { status: 401, body } if body.contains("Authentication required")), "{err}");
    drop(events);
    let err = pool.stream(request(vec![Message::user_text("again")])).next().await.unwrap().unwrap_err();
    assert!(matches!(err, LlmError::Api { status: 401, .. }), "it is not tried again");
}

#[tokio::test]
async fn devin_signs_in_through_its_browser_page_and_the_cli_names_the_account() {
    fake_cli();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let ok = req.starts_with("POST /auth/cli/token") && req.contains(r#""code":"dc""#) && req.contains("code_verifier");
            let body = if ok { json!({ "token": "good" }) } else { json!({ "error": "bad" }) }.to_string();
            let status = if ok { "200 OK" } else { "400 Bad Request" };
            let resp = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    oauth::use_server_for_tests(base);

    let http = reqwest::Client::new();
    let login = Login::start(&http, "devin", None).await.unwrap();
    assert!(!login.polls() && !login.wants_paste());
    let url = login.url().to_owned();
    assert!(url.contains("/auth/cli/continue?redirect_uri=http%3A%2F%2F127.0.0.1%3A59653%2Fcallback") && url.contains("code_challenge_method=S256"), "{url}");
    let state = url.split("state=").nth(1).unwrap().split('&').next().unwrap().to_owned();
    assert!(login.pasted("http://127.0.0.1:59653/callback?code=dc&state=other").is_err(), "another sign-in's answer");
    let browser = tokio::spawn(async move {
        reqwest::get(format!("http://127.0.0.1:59653/callback?code=dc&state={state}")).await.unwrap().text().await.unwrap()
    });
    let cb = login.callback().await.unwrap();
    assert!(browser.await.unwrap().contains("Signed in"));
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.access_token.as_str(), t.email.as_str(), t.plan().as_str()), ("devin-session-token$good", "dev@x", "Devin · Max"));
}
