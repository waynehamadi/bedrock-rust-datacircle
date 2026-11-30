//! The tools in a Bedrock conversation through the AWS SDK's own client, on a stand-in for Bedrock's Converse API on
//! 127.0.0.1 (`tests/converse_stand_in.py`, scripted: it calls the tools a prompt's `CALL` lines name, then answers
//! `DONE` and each tool result; it refuses what Bedrock refuses, like a tool use left unanswered). Converse and
//! ConverseStream, by `Accumulator` and by `collect`, beside an app's own tool. The tools call a stub of the API, and
//! the API itself with `DATACIRCLE_LIVE=1`. Needs `python3`.

mod common;

use std::{
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};

use aws_sdk_bedrockruntime::{
    Client,
    config::{BehaviorVersion, Credentials, Region},
    types::{
        ContentBlock, ConversationRole, Message, Tool, ToolConfiguration, ToolInputSchema, ToolResultContentBlock,
        ToolSpecification,
    },
};
use bedrock_datacircle::{Accumulator, Datacircle, collect, to_document, to_value, tool_uses};
use common::{Answer, Request, closed_address, serve};
use serde_json::{Value, json};
use tokio::process::{Child, Command};

/// The stand-in, stopped when dropped.
struct StandIn {
    _child: Child,
    endpoint: String,
    log: PathBuf,
}

impl StandIn {
    async fn start(name: &str) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let log = std::env::temp_dir().join(format!("bedrock-datacircle-{name}-{port}.jsonl"));
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/converse_stand_in.py");
        let child = Command::new("python3")
            .args(["-I", script, &port.to_string(), log.to_str().unwrap(), "scripted"])
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("python3");
        let started = Instant::now();
        while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the stand-in never answered"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            _child: child,
            endpoint: format!("http://127.0.0.1:{port}"),
            log,
        }
    }

    /// The SDK's own client, its endpoint the stand-in: any credentials, the signature is not read.
    fn client(&self) -> Client {
        let config = aws_sdk_bedrockruntime::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("AKIDSTANDIN", "stand-in", None, None, "stand-in"))
            .endpoint_url(&self.endpoint)
            .build();
        Client::from_conf(config)
    }

    /// The requests the stand-in read, one JSON object each.
    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// The app's own tool, beside the four.
fn get_time() -> Tool {
    Tool::ToolSpec(
        ToolSpecification::builder()
            .name("get_time")
            .description("The time now in a time zone.")
            .input_schema(ToolInputSchema::Json(to_document(
                &json!({"type": "object", "properties": {"zone": {"type": "string"}}}),
            )))
            .build()
            .unwrap(),
    )
}

fn user(text: &str) -> Message {
    Message::builder()
        .role(ConversationRole::User)
        .content(ContentBlock::Text(text.to_owned()))
        .build()
        .unwrap()
}

fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

async fn stub() -> String {
    serve(|request: Request| async move {
        match request.path() {
            "/apis" => Answer::json(200, r#"[{"api":"Employee email","slug":"email-finder","plans":3}]"#),
            "/apis/email-finder/best" => {
                Answer::json(200, r#"{"api":"Employee email","plans":[{"provider":"GetProspect","rank":1}]}"#)
            }
            "/plans" => Answer::json(200, r#"{"total":1,"plans":[{"provider":"Bright Data","plan":"Growth"}]}"#),
            "/providers/bright-data" => Answer::json(
                200,
                r#"{"provider":"Bright Data","apis":[{"api":"Employee email","rank":4,"plans":[{"plan":"A","rank":4}]}]}"#,
            ),
            _ => Answer::json(404, r#"{"error":"no API has the slug nope"}"#),
        }
    })
    .await
}

const PROMPT: &str = r#"Which email finder API is best?
CALL datacircle_list_apis {"query": "email"}
CALL datacircle_best_plans {"slug": "email-finder", "limit": 3}
CALL datacircle_search_plans {"query": "bright data", "sort": "price", "limit": 2}
CALL datacircle_provider {"slug": "Bright Data", "limit": 2}
CALL get_time {"zone": "UTC"}"#;

/// One turn of the tools and the model's answer after it, by Converse.
async fn by_converse(client: &Client, datacircle: &Datacircle, prompt: &str) -> (Message, Message) {
    let tools = ToolConfiguration::builder()
        .set_tools(Some([datacircle.tools(), vec![get_time()]].concat()))
        .build()
        .unwrap();
    let mut messages = vec![user(prompt)];
    let mut first = None;
    loop {
        let out = client
            .converse()
            .model_id("amazon.nova-pro-v1:0")
            .set_messages(Some(messages.clone()))
            .tool_config(tools.clone())
            .send()
            .await
            .unwrap();
        let message = out.output.unwrap().as_message().unwrap().clone();
        messages.push(message.clone());
        let Some(answers) = datacircle
            .results_with(&message, |tool_use| async move {
                assert_eq!(tool_use.name, "get_time");
                Ok::<_, String>(r#"{"time": "12:00"}"#.to_owned())
            })
            .await
        else {
            return (first.expect("a turn of tool uses"), message);
        };
        first.get_or_insert(answers.clone());
        messages.push(answers);
    }
}

/// The same by ConverseStream: each stream read by an Accumulator, its text as it came, or by collect.
async fn by_stream(
    client: &Client,
    datacircle: &Datacircle,
    prompt: &str,
    accumulate: bool,
) -> (Message, Message, String) {
    let tools = ToolConfiguration::builder()
        .set_tools(Some([datacircle.tools(), vec![get_time()]].concat()))
        .build()
        .unwrap();
    let mut messages = vec![user(prompt)];
    let mut first = None;
    let mut shown = String::new();
    loop {
        let mut out = client
            .converse_stream()
            .model_id("amazon.nova-pro-v1:0")
            .set_messages(Some(messages.clone()))
            .tool_config(tools.clone())
            .send()
            .await
            .unwrap();
        let message = if accumulate {
            let mut events = Accumulator::new();
            while let Some(event) = out.stream.recv().await.unwrap() {
                shown.push_str(events.add(&event));
            }
            events.message()
        } else {
            collect(&mut out.stream).await.unwrap()
        };
        messages.push(message.clone());
        let Some(answers) = datacircle
            .results_with(&message, |_| async {
                Ok::<_, String>(r#"{"time": "12:00"}"#.to_owned())
            })
            .await
        else {
            return (first.expect("a turn of tool uses"), message, shown);
        };
        first.get_or_insert(answers.clone());
        messages.push(answers);
    }
}

fn result_texts(answers: &Message) -> Vec<String> {
    answers
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::ToolResult(result) => match &result.content[..] {
                [ToolResultContentBlock::Text(text)] => text.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

/// What each of the five answers holds, on the stub.
fn check_stub(how: &str, answers: &Message, last: &Message) {
    let texts = result_texts(answers);
    assert_eq!(texts.len(), 5, "{how}: {texts:?}");
    assert!(texts[0].contains(r#""slug":"email-finder""#), "{how}: {texts:?}");
    assert!(texts[1].contains(r#""provider":"GetProspect""#), "{how}: {texts:?}");
    assert!(texts[2].contains(r#""plan":"Growth""#), "{how}: {texts:?}");
    assert!(texts[3].contains("Bright Data has plans on 1 APIs"), "{how}: {texts:?}");
    assert_eq!(texts[4], r#"{"time": "12:00"}"#, "{how}");
    let answer = text_of(last);
    assert!(answer.starts_with("DONE "), "{how}: {answer}");
    assert!(
        answer.contains("GetProspect") && answer.contains("12:00"),
        "{how}: {answer}"
    );
}

#[tokio::test]
async fn converse_and_stream() {
    let stand_in = StandIn::start("turns").await;
    let client = stand_in.client();
    let datacircle = Datacircle::builder().base_url(stub().await).build();

    let (answers, last) = by_converse(&client, &datacircle, PROMPT).await;
    check_stub("converse", &answers, &last);
    let (answers, last, shown) = by_stream(&client, &datacircle, PROMPT, true).await;
    check_stub("stream, accumulated", &answers, &last);
    assert!(shown.starts_with("Calling.DONE "), "the text as it came: {shown}");
    let (answers, last, _) = by_stream(&client, &datacircle, PROMPT, false).await;
    check_stub("stream, collected", &answers, &last);

    // Each request's tools, as Bedrock read them, and the answers it took.
    let log = stand_in.log();
    assert_eq!(log.len(), 6, "{log:?}");
    for entry in &log {
        assert!(entry.get("refused").is_none(), "{entry}");
        let names: Vec<&String> = entry["tools"].as_object().unwrap().keys().collect();
        assert_eq!(names.len(), 5, "{entry}");
        assert_eq!(entry["tools"]["datacircle_best_plans"]["required"], json!(["slug"]));
    }
    assert_eq!(log[1]["results"].as_array().unwrap().len(), 5);
    assert_eq!(log[3]["stream"], true);
}

/// A streamed tool use with no input: one empty piece, or none at all.
#[tokio::test]
async fn empty_inputs() {
    let stand_in = StandIn::start("empty").await;
    let client = stand_in.client();
    let datacircle = Datacircle::builder().base_url(stub().await).build();
    for prompt in ["CALL datacircle_list_apis {}", "nodelta\nCALL datacircle_list_apis {}"] {
        let (answers, last, _) = by_stream(&client, &datacircle, prompt, true).await;
        let texts = result_texts(&answers);
        assert!(texts[0].contains(r#""total":1"#), "{prompt}: {texts:?}");
        assert!(text_of(&last).starts_with("DONE {"), "{prompt}");
        let (answers, _) = by_converse(&client, &datacircle, prompt).await;
        assert!(result_texts(&answers)[0].contains(r#""total":1"#), "{prompt}");
    }
    assert!(stand_in.log().iter().all(|entry| entry.get("refused").is_none()));
}

/// The API's failures reach the model as `{"error": ...}`, which Bedrock takes; and the stand-in refuses a turn left
/// unanswered, as Bedrock does, so the turns above were checked.
#[tokio::test]
async fn failures_and_refusals() {
    let stand_in = StandIn::start("failures").await;
    let client = stand_in.client();
    let down = Datacircle::builder().base_url(closed_address().await).build();
    let (answers, last) = by_converse(
        &client,
        &down,
        "CALL datacircle_best_plans {\"slug\": \"email-finder\"}",
    )
    .await;
    assert!(result_texts(&answers)[0].starts_with(r#"{"error":"Datacircle's API could not be reached: "#));
    assert!(text_of(&last).contains("could not be reached"));

    let wrong = Datacircle::builder().base_url(stub().await).build();
    let (answers, _) = by_converse(&client, &wrong, "CALL datacircle_best_plans {\"slug\": \"nope\"}").await;
    assert!(
        result_texts(&answers)[0].contains("no API has the slug nope. datacircle_list_apis gives every API's slug.")
    );

    let tools = ToolConfiguration::builder()
        .set_tools(Some(wrong.tools()))
        .build()
        .unwrap();
    let out = client
        .converse()
        .model_id("amazon.nova-pro-v1:0")
        .messages(user("CALL datacircle_list_apis {}"))
        .tool_config(tools.clone())
        .send()
        .await
        .unwrap();
    let message = out.output.unwrap().as_message().unwrap().clone();
    assert_eq!(tool_uses(&message).len(), 1);
    assert_eq!(to_value(&tool_uses(&message)[0].input), json!({}));
    let refused = client
        .converse()
        .model_id("amazon.nova-pro-v1:0")
        .messages(user("CALL datacircle_list_apis {}"))
        .messages(message)
        .messages(user("And now?"))
        .tool_config(tools)
        .send()
        .await
        .expect_err("a tool use left unanswered");
    let words = format!("{:?}", refused.into_service_error());
    assert!(
        words.contains("ValidationException") && words.contains("Expected toolResult blocks"),
        "{words}"
    );
}

/// The five calls of one turn on the API itself: `DATACIRCLE_LIVE=1 cargo test --test converse live -- --nocapture`.
#[tokio::test]
async fn live() {
    if std::env::var("DATACIRCLE_LIVE").is_err() {
        eprintln!("DATACIRCLE_LIVE is unset: no call of the API itself");
        return;
    }
    let stand_in = StandIn::start("live").await;
    let client = stand_in.client();
    let datacircle = Datacircle::new();
    for how in ["converse", "stream"] {
        let (answers, last) = if how == "converse" {
            by_converse(&client, &datacircle, PROMPT).await
        } else {
            let (answers, last, _) = by_stream(&client, &datacircle, PROMPT, true).await;
            (answers, last)
        };
        let texts = result_texts(&answers);
        for text in &texts {
            println!("{how}: {text:.240}");
        }
        assert!(texts[0].contains(r#""slug":"email-finder""#), "{how}: {texts:?}");
        assert!(texts[1].contains(r#""rank":1"#), "{how}: {texts:?}");
        assert!(texts[2].contains(r#""provider":"Bright Data""#), "{how}: {texts:?}");
        assert!(texts[3].contains("Bright Data has plans on"), "{how}: {texts:?}");
        assert!(
            texts[..4].iter().all(|text| !text.starts_with(r#"{"error""#)),
            "{how}: {texts:?}"
        );
        assert!(text_of(&last).starts_with("DONE "), "{how}");
    }
}
