//! Each tool on a stub of the API on 127.0.0.1, run as a model's tool use is (`Datacircle::result`) and by name
//! (`Datacircle::run`): its answers, its failures (404, 429, 502, down, a timeout) and what the model reads of each; a
//! model's message answered by `results`; a stream's events gathered by `Accumulator`; every call asking a packed
//! answer. `DATACIRCLE_LIVE=1` calls the API itself too.

mod common;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use aws_sdk_bedrockruntime::types::{
    ContentBlock, ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStart, ContentBlockStartEvent,
    ContentBlockStopEvent, ConversationRole, ConverseStreamOutput, Message, MessageStopEvent, ReasoningContentBlock,
    ReasoningContentBlockDelta, StopReason, Tool, ToolInputSchema, ToolResultBlock, ToolResultContentBlock,
    ToolResultStatus, ToolUseBlock, ToolUseBlockDelta, ToolUseBlockStart, ToolUseType,
};
use aws_smithy_types::Document;
use bedrock_datacircle::{Accumulator, Datacircle, NAMES, to_document, to_value, tool_uses};
use common::{Answer, Request, closed_address, serve};
use serde_json::{Value, json};

fn tool_use(id: &str, name: &str, input: Document) -> ToolUseBlock {
    ToolUseBlock::builder()
        .tool_use_id(id)
        .name(name)
        .input(input)
        .build()
        .unwrap()
}

fn assistant(content: Vec<ContentBlock>) -> Message {
    Message::builder()
        .role(ConversationRole::Assistant)
        .set_content(Some(content))
        .build()
        .unwrap()
}

/// What the model reads of a tool use: the tool result's text, and whether it is an error.
async fn as_model(datacircle: &Datacircle, name: &str, input: &str) -> (bool, String) {
    let input: Value = serde_json::from_str(input).unwrap();
    let result = datacircle
        .result(&tool_use("tooluse_1", name, to_document(&input)))
        .await
        .unwrap();
    assert_eq!(result.tool_use_id, "tooluse_1");
    assert_eq!(result.content.len(), 1);
    let ToolResultContentBlock::Text(text) = &result.content[0] else {
        panic!("no text: {result:?}")
    };
    (text.starts_with(r#"{"error":"#), text.clone())
}

/// What `run` gives for the same input: its answer as JSON, or its error's words as the model reads them.
async fn by_name(datacircle: &Datacircle, name: &str, input: &str) -> (bool, String) {
    match datacircle.run(name, serde_json::from_str(input).unwrap()).await {
        Ok(answer) => (false, answer.to_string()),
        Err(error) => (true, json!({ "error": error.to_string() }).to_string()),
    }
}

async fn stub(paths: Arc<Mutex<Vec<String>>>) -> String {
    serve(move |request: Request| {
        let paths = Arc::clone(&paths);
        async move {
            paths.lock().unwrap().push(request.target.clone());
            let api = request.query("api").unwrap_or_default();
            let query = request.query("query").unwrap_or_default();
            match request.path() {
                "/apis" => Answer::json(
                    200,
                    r#"[{"api":"Employee profile","slug":"linkedin-profile","sheetPage":"s"},{"api":"Employee email","slug":"email-finder","plans":3}]"#,
                ),
                "/apis/email-finder/best" => {
                    Answer::json(200, r#"{"api":"Employee email","plans":[{"provider":"A","rank":1,"terms":"long"}]}"#)
                }
                "/plans" if api == "Bright Data" || api == "bright-data" => {
                    Answer::json(400, r#"{"error":"api must be one of: Employee email"}"#)
                }
                "/plans" if query.contains('-') => Answer::json(200, r#"{"total":0,"plans":[]}"#),
                "/plans" => Answer::json(200, r#"{"total":1,"plans":[{"provider":"Bright Data","rank":2}]}"#),
                // As the API answers plans=best: each API's best plan alone, and how many it has there.
                "/providers/bright-data" if request.query("plans").as_deref() == Some("best") => Answer::json(
                    200,
                    r#"{"provider":"Bright Data","apis":[{"api":"Employee profile","planCount":1,"plans":[{"plan":"C"}]},{"api":"Employee email","rank":4,"planCount":2,"plans":[{"plan":"A","rank":4}]}]}"#,
                ),
                "/providers/bright-data" if request.query("plans").as_deref() == Some("none") => Answer::json(
                    200,
                    r#"{"provider":"Bright Data","apis":[{"api":"Employee email","rank":4,"planCount":2}]}"#,
                ),
                // An API's entry with no plans key, as plans=none gives it.
                "/providers/bare" => Answer::json(200, r#"{"provider":"Bare","apis":[{"api":"Employee email","rank":2,"planCount":5}]}"#),
                "/providers/bright-data" => Answer::json(
                    200,
                    r#"{"provider":"Bright Data","apis":[{"api":"Employee profile","plans":[{"plan":"C"}]},{"api":"Employee email","rank":4,"plans":[{"plan":"B","rank":9},{"plan":"A","rank":4}]}]}"#,
                ),
                "/providers/down" => Answer::status(502),
                "/providers/html" => Answer::status(200).header("Content-Type", "text/html"),
                _ => Answer::json(404, r#"{"error":"no API has the slug nope"}"#),
            }
        }
    })
    .await
}

#[test]
fn specs() {
    let tools = Datacircle::new().tools();
    let mut names = Vec::new();
    for tool in &tools {
        let Tool::ToolSpec(spec) = tool else {
            panic!("no tool spec: {tool:?}")
        };
        names.push(spec.name.clone());
        assert!(
            spec.description()
                .unwrap_or_default()
                .contains("https://datacircle.dev"),
            "{}",
            spec.name
        );
        let Some(ToolInputSchema::Json(schema)) = &spec.input_schema else {
            panic!("no schema: {spec:?}")
        };
        let schema = to_value(schema);
        assert_eq!(schema["type"], "object", "{}", spec.name);
        assert!(schema["properties"]["limit"]["type"] == "integer", "{}", spec.name);
        let required = schema["required"].clone();
        match spec.name.as_str() {
            "datacircle_best_plans" | "datacircle_provider" => assert_eq!(required, json!(["slug"])),
            _ => assert_eq!(required, Value::Null, "{}", spec.name),
        }
    }
    assert_eq!(names, NAMES);
    assert!(NAMES.iter().all(|name| Datacircle::handles(name)));
    assert!(!Datacircle::handles("get_time"));
}

#[tokio::test]
async fn calls() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let base = stub(Arc::clone(&paths)).await;
    let datacircle = Datacircle::builder().base_url(&base).build();
    let cases: &[(&str, &str, bool, &str)] = &[
        ("datacircle_list_apis", r#"{"query":"email"}"#, false, r#""total":1"#),
        ("datacircle_list_apis", r#"{}"#, false, r#""total":2"#),
        (
            "datacircle_best_plans",
            r#"{"slug":"Email Finder","limit":"2"}"#,
            false,
            r#""provider":"A""#,
        ),
        (
            "datacircle_search_plans",
            r#"{"api":"Bright Data"}"#,
            false,
            "No API is named",
        ),
        (
            "datacircle_search_plans",
            r#"{"api":"Bright Data","query":"growth"}"#,
            true,
            r#"No API is named \"Bright Data\". datacircle_list_apis gives every API's name and slug."#,
        ),
        (
            "datacircle_search_plans",
            r#"{"api":"bright-data","query":null}"#,
            false,
            r#"these are the plans whose name holds \"bright data\".","plans":[{"provider":"Bright Data""#,
        ),
        (
            "datacircle_search_plans",
            r#"{"query":"bright-data","sort":"price","limit":null}"#,
            false,
            r#""plans":[{"provider":"Bright Data""#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"Bright Data"}"#,
            false,
            r#""apis":[{"api":"Employee email","best":{"plan":"A""#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"bright-data"}"#,
            false,
            r#""best":{"plan":"A"},"plans":2,"rank":4"#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"bare"}"#,
            false,
            r#""apis":[{"api":"Employee email","plans":5,"rank":2}]"#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"bright-data","limit":1}"#,
            false,
            r#""ranked":1"#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"bright-data","limit":1}"#,
            false,
            "Bright Data has plans on 2 APIs on Datacircle and a rank on 1 of them (1 is the best). Its best rank: 4, on Employee email.",
        ),
        (
            "datacircle_best_plans",
            r#"{"slug":"nope"}"#,
            true,
            "no API has the slug nope. datacircle_list_apis gives every API's slug. A provider's plans: datacircle_search_plans",
        ),
        (
            "datacircle_best_plans",
            r#"{"slug":"bright data"}"#,
            true,
            "Bright Data is a provider, not an API: datacircle_provider with slug bright-data gives its rank and best plan on each API. datacircle_list_apis gives every API's slug.",
        ),
        (
            "datacircle_best_plans",
            r#"{"provider":"Bright Data","limit":2}"#,
            true,
            "Give an API's slug, like email-finder: datacircle_list_apis gives every slug. A provider's plans:",
        ),
        (
            "datacircle_list_apis",
            r#"{"query":"Bright Data"}"#,
            false,
            r#""note":"No API's name holds every word of \"Bright Data\". A provider's plans: datacircle_search_plans"#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"down"}"#,
            true,
            r#"{"error":"Datacircle's API answered 502: try again later"}"#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"html"}"#,
            true,
            r#"{"error":"Datacircle's API answered no JSON: "#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"nope"}"#,
            true,
            "no API has the slug nope. datacircle_search_plans with words of its name as query gives each plan's provider.",
        ),
        ("datacircle_list_apis", "null", false, r#""total":2"#),
        (
            "datacircle_list_apis",
            r#"{"query":"employee email"}"#,
            false,
            r#""apis":[{"api":"Employee email""#,
        ),
        (
            "datacircle_best_plans",
            r#"{"slug":"email-finder","limit":[2]}"#,
            true,
            r#"{"error":"datacircle_best_plans's input doesn't fit: a whole number."}"#,
        ),
        (
            "datacircle_best_plans",
            r#"["email-finder"]"#,
            true,
            r#"{"error":"datacircle_best_plans's input is a JSON object, not [\"email-finder\"]."}"#,
        ),
    ];
    for (how, call) in [("as a tool use", 0), ("by name", 1)] {
        paths.lock().unwrap().clear();
        for (name, input, fails, has) in cases {
            let (failed, text) = if call == 0 {
                as_model(&datacircle, name, input).await
            } else {
                by_name(&datacircle, name, input).await
            };
            assert_eq!(failed, *fails, "{how} {name}({input}) = {text}");
            assert!(
                text.contains(has),
                "{how} {name}({input}) = {text}, want it to hold {has}"
            );
            assert!(
                !text.contains("terms") && !text.contains("sheetPage"),
                "{how} {name} kept a key it drops: {text}"
            );
        }
        let (_, text) = as_model(&datacircle, "datacircle_list_apis", r#"{"query":"employee email"}"#).await;
        assert!(
            !text.contains("note"),
            "{how}: a note on a query an API's name holds every word of: {text}"
        );
        let paths = paths.lock().unwrap().clone();
        assert_eq!(paths[2], "/apis/email-finder/best?limit=2", "{how}");
        assert_eq!(paths[10], "/plans?query=bright+data&sort=price", "{how}");
        assert_eq!(paths[11], "/providers/bright-data?plans=best", "{how}");
        assert!(
            paths.iter().any(|path| path == "/providers/bright-data?plans=none"),
            "{how}: a provider sent as an API, read by name alone: {paths:?}"
        );
    }
    let (failed, text) = by_name(&datacircle, "get_time", "{}").await;
    assert!(
        failed && text.contains("No tool is named \\\"get_time\\\" here. Datacircle's tools: datacircle_list_apis"),
        "{text}"
    );
    assert!(
        datacircle
            .result(&tool_use("t", "get_time", Document::Null))
            .await
            .is_none()
    );
}

/// A model's message answered whole: each of its tool uses in order, the app's own by its function, a system tool's
/// left to Bedrock.
#[tokio::test]
async fn results() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let datacircle = Datacircle::builder().base_url(stub(Arc::clone(&paths)).await).build();
    let input = |value: Value| to_document(&value);
    let system = ToolUseBlock::builder()
        .tool_use_id("tooluse_web")
        .name("nova_grounding")
        .input(Document::Object(Default::default()))
        .r#type(ToolUseType::ServerToolUse)
        .build()
        .unwrap();
    let answered = ToolResultBlock::builder()
        .tool_use_id("tooluse_answered")
        .content(ToolResultContentBlock::Text("sunny".into()))
        .status(ToolResultStatus::Success)
        .build()
        .unwrap();
    let message = assistant(vec![
        ContentBlock::Text("Calling.".into()),
        ContentBlock::ToolUse(tool_use(
            "tooluse_a",
            "datacircle_list_apis",
            input(json!({"query": "email"})),
        )),
        ContentBlock::ToolUse(tool_use(
            "tooluse_b",
            "datacircle_best_plans",
            input(json!({"slug": "email-finder"})),
        )),
        ContentBlock::ToolUse(tool_use("tooluse_c", "get_time", input(json!({"zone": "UTC"})))),
        ContentBlock::ToolUse(tool_use("tooluse_d", "datacircle_search_plans", Document::Null)),
        ContentBlock::ToolUse(tool_use(
            "tooluse_e",
            "datacircle_provider",
            input(json!({"slug": "Bright Data"})),
        )),
        ContentBlock::ToolUse(system),
        ContentBlock::ToolUse(tool_use("tooluse_answered", "get_weather", input(json!({})))),
        ContentBlock::ToolResult(answered),
    ]);
    let ids: Vec<&str> = tool_uses(&message).iter().map(|u| u.tool_use_id.as_str()).collect();
    assert_eq!(ids, ["tooluse_a", "tooluse_b", "tooluse_c", "tooluse_d", "tooluse_e"]);

    let texts = |answer: Message| -> Vec<(String, String)> {
        assert_eq!(answer.role, ConversationRole::User);
        answer
            .content
            .into_iter()
            .map(|block| match block {
                ContentBlock::ToolResult(result) => match &result.content[..] {
                    [ToolResultContentBlock::Text(text)] => (result.tool_use_id.clone(), text.clone()),
                    other => panic!("{other:?}"),
                },
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let plain = texts(datacircle.results(&message).await.unwrap());
    let ids: Vec<&str> = plain.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["tooluse_a", "tooluse_b", "tooluse_c", "tooluse_d", "tooluse_e"]);
    assert!(plain[0].1.contains(r#""slug":"email-finder""#), "{plain:?}");
    assert!(plain[1].1.contains(r#""provider":"A""#), "{plain:?}");
    assert_eq!(plain[2].1, r#"{"error":"No tool is named \"get_time\" here."}"#);
    assert!(plain[3].1.contains(r#""total":1"#), "an empty input: {plain:?}");
    assert!(plain[4].1.contains("Bright Data has plans on 2 APIs"), "{plain:?}");

    let mut seen = Vec::new();
    let own = texts(
        datacircle
            .results_with(&message, |tool_use| {
                seen.push(to_value(&tool_use.input));
                async { Ok::<_, String>(r#"{"time":"12:00"}"#.to_owned()) }
            })
            .await
            .unwrap(),
    );
    assert_eq!(seen, [json!({"zone": "UTC"})]);
    assert_eq!(own[2].1, r#"{"time":"12:00"}"#);
    let failed = texts(
        datacircle
            .results_with(&message, |_| async { Err::<String, _>("no clock here") })
            .await
            .unwrap(),
    );
    assert_eq!(failed[2].1, r#"{"error":"no clock here"}"#);
    let blank = texts(
        datacircle
            .results_with(&message, |_| async { Ok::<_, String>("  ".into()) })
            .await
            .unwrap(),
    );
    assert_eq!(blank[2].1, "{}", "a blank answer, which Bedrock refuses");

    assert!(
        datacircle
            .results(&assistant(vec![ContentBlock::Text("Done.".into())]))
            .await
            .is_none()
    );
}

fn start(index: i32, id: &str, name: &str, system: bool) -> ConverseStreamOutput {
    let mut start = ToolUseBlockStart::builder().tool_use_id(id).name(name);
    if system {
        start = start.r#type(ToolUseType::ServerToolUse);
    }
    ConverseStreamOutput::ContentBlockStart(
        ContentBlockStartEvent::builder()
            .content_block_index(index)
            .start(ContentBlockStart::ToolUse(start.build().unwrap()))
            .build()
            .unwrap(),
    )
}

fn delta(index: i32, delta: ContentBlockDelta) -> ConverseStreamOutput {
    ConverseStreamOutput::ContentBlockDelta(
        ContentBlockDeltaEvent::builder()
            .content_block_index(index)
            .delta(delta)
            .build()
            .unwrap(),
    )
}

fn piece(index: i32, input: &str) -> ConverseStreamOutput {
    delta(
        index,
        ContentBlockDelta::ToolUse(ToolUseBlockDelta::builder().input(input).build().unwrap()),
    )
}

fn stop(index: i32) -> ConverseStreamOutput {
    ConverseStreamOutput::ContentBlockStop(
        ContentBlockStopEvent::builder()
            .content_block_index(index)
            .build()
            .unwrap(),
    )
}

#[test]
fn accumulator() {
    let events = vec![
        delta(
            0,
            ContentBlockDelta::ReasoningContent(ReasoningContentBlockDelta::Text("Need the ".into())),
        ),
        delta(
            0,
            ContentBlockDelta::ReasoningContent(ReasoningContentBlockDelta::Text("slug.".into())),
        ),
        delta(
            0,
            ContentBlockDelta::ReasoningContent(ReasoningContentBlockDelta::Signature("sig".into())),
        ),
        stop(0),
        delta(1, ContentBlockDelta::Text("Call".into())),
        delta(1, ContentBlockDelta::Text("ing.".into())),
        stop(1),
        start(2, "tooluse_a", "datacircle_best_plans", false),
        piece(2, r#"{"slug": "ema"#),
        piece(2, r#"il-finder", "limit": 3}"#),
        stop(2),
        start(3, "tooluse_b", "datacircle_list_apis", false),
        stop(3),
        start(4, "tooluse_c", "datacircle_list_apis", false),
        piece(4, ""),
        stop(4),
        start(5, "tooluse_web", "nova_grounding", true),
        piece(5, "{}"),
        stop(5),
        delta(6, ContentBlockDelta::Text("   ".into())),
        stop(6),
        delta(
            7,
            ContentBlockDelta::ReasoningContent(ReasoningContentBlockDelta::RedactedContent(vec![1, 2].into())),
        ),
        stop(7),
        ConverseStreamOutput::MessageStop(
            MessageStopEvent::builder()
                .stop_reason(StopReason::ToolUse)
                .build()
                .unwrap(),
        ),
    ];
    let mut accumulator = Accumulator::new();
    let shown: String = events.iter().map(|event| accumulator.add(event).to_owned()).collect();
    assert_eq!(shown, "Calling.   ");
    assert_eq!(accumulator.stop_reason(), Some(&StopReason::ToolUse));
    let message = accumulator.message();
    assert_eq!(message.role, ConversationRole::Assistant);
    let content = &message.content;
    assert_eq!(content.len(), 6, "{content:?}");
    let ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(reasoning)) = &content[0] else {
        panic!("{content:?}")
    };
    assert_eq!(
        (reasoning.text.as_str(), reasoning.signature.as_deref()),
        ("Need the slug.", Some("sig"))
    );
    assert_eq!(content[1], ContentBlock::Text("Calling.".into()));
    let inputs: Vec<(String, Value)> = content[2..5]
        .iter()
        .map(|block| match block {
            ContentBlock::ToolUse(u) => (format!("{} {}", u.tool_use_id, u.name), to_value(&u.input)),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        inputs,
        [
            (
                "tooluse_a datacircle_best_plans".into(),
                json!({"slug": "email-finder", "limit": 3})
            ),
            ("tooluse_b datacircle_list_apis".into(), json!({})),
            ("tooluse_c datacircle_list_apis".into(), json!({})),
        ]
    );
    let ContentBlock::ReasoningContent(ReasoningContentBlock::RedactedContent(blob)) = &content[5] else {
        panic!("{content:?}")
    };
    assert_eq!(blob.as_ref(), [1, 2]);
    assert_eq!(tool_uses(&message).len(), 3);
}

/// Every call asks for a packed answer and reads it unpacked: some of the API's answers pass 10 MB whole.
#[tokio::test]
async fn gzip() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let base = serve(move |request: Request| {
        let seen = Arc::clone(&seen);
        async move {
            seen.lock().unwrap().push((request.target.clone(), request.gzip()));
            // 2,000 APIs: about 200 kB whole, a few kB packed.
            let many: Vec<String> = (0..2000)
                .map(|n| format!(r#"{{"api":"API {n}","slug":"api-{n}","plans":3,"sheetPage":"https://datacircle.dev/{n}"}}"#))
                .collect();
            match request.path() {
                "/apis" => Answer::json(200, format!("[{}]", many.join(","))),
                "/apis/email-finder/best" => {
                    Answer::json(200, r#"{"api":"Employee email","plans":[{"provider":"A","rank":1}]}"#)
                }
                "/plans" => Answer::json(200, r#"{"total":1,"plans":[{"provider":"Bright Data","rank":2}]}"#),
                "/providers/bright-data" => Answer::json(
                    200,
                    r#"{"provider":"Bright Data","apis":[{"api":"Employee email","rank":4,"planCount":2,"plans":[{"plan":"A","rank":4}]}]}"#,
                ),
                _ => Answer::json(404, r#"{"error":"no API has the slug nope"}"#),
            }
        }
    })
    .await;
    let datacircle = Datacircle::builder().base_url(&base).build();
    let cases = [
        ("datacircle_list_apis", "{}", false, r#""total":2000"#),
        (
            "datacircle_best_plans",
            r#"{"slug":"email-finder"}"#,
            false,
            r#""provider":"A""#,
        ),
        (
            "datacircle_search_plans",
            r#"{"query":"bright"}"#,
            false,
            r#""provider":"Bright Data""#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"bright-data"}"#,
            false,
            r#""plans":2"#,
        ),
        // A 404's words, packed too.
        (
            "datacircle_best_plans",
            r#"{"slug":"nope"}"#,
            true,
            "no API has the slug nope.",
        ),
    ];
    for (how, call) in [("as a tool use", 0), ("by name", 1)] {
        asked.lock().unwrap().clear();
        for (name, input, fails, has) in cases {
            let (failed, text) = if call == 0 {
                as_model(&datacircle, name, input).await
            } else {
                by_name(&datacircle, name, input).await
            };
            assert_eq!(failed, fails, "{how} {name}({input}) = {text}");
            assert!(text.contains(has), "{how} {name}({input}) = {text:.300}");
        }
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 6, "{how}: {asked:?}");
        assert!(
            asked.iter().all(|(_, gzip)| *gzip),
            "{how}: a call asked no gzip: {asked:?}"
        );
    }
}

/// A 429 is waited for once, as its Retry-After says; a second one is the model's to read.
#[tokio::test]
async fn rate_limit() {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let base = serve(move |request: Request| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        async move {
            match (request.path(), n) {
                ("/apis", 0) => {
                    Answer::json(429, r#"{"error":"Too many calls: 60 a minute"}"#).header("Retry-After", "1")
                }
                ("/apis", _) => Answer::json(200, r#"[{"api":"Employee email","slug":"email-finder"}]"#),
                _ => Answer::json(429, r#"{"error":"Too many calls: 60 a minute"}"#).header("Retry-After", "1"),
            }
        }
    })
    .await;
    let datacircle = Datacircle::builder().base_url(&base).build();
    let started = Instant::now();
    let (failed, text) = as_model(&datacircle, "datacircle_list_apis", "{}").await;
    assert!(started.elapsed() >= Duration::from_secs(1), "no wait");
    assert!(!failed && text.contains("email-finder"), "{text}");
    assert_eq!(seen.load(Ordering::SeqCst), 2);

    let (failed, text) = as_model(&datacircle, "datacircle_best_plans", r#"{"slug":"email-finder"}"#).await;
    assert_eq!(
        seen.load(Ordering::SeqCst),
        4,
        "called once again after a 429, never twice"
    );
    assert!(failed);
    assert_eq!(text, r#"{"error":"Too many calls: 60 a minute"}"#);
}

#[tokio::test]
async fn down_and_timeout() {
    let down = Datacircle::builder().base_url(closed_address().await).build();
    let (failed, text) = as_model(&down, "datacircle_list_apis", "{}").await;
    assert!(
        failed && text.starts_with(r#"{"error":"Datacircle's API could not be reached: "#),
        "{text}"
    );

    let slow = serve(|_| async { Answer::json(200, "[]").after(Duration::from_secs(3)) }).await;
    let slow = Datacircle::builder()
        .base_url(slow)
        .timeout(Duration::from_millis(300))
        .build();
    let started = Instant::now();
    let (failed, text) = as_model(&slow, "datacircle_list_apis", "{}").await;
    assert!(failed);
    assert_eq!(
        text,
        r#"{"error":"Datacircle's API did not answer in time: try again later"}"#
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// Each tool once on the API itself: `DATACIRCLE_LIVE=1 cargo test --test tools live -- --nocapture`.
#[tokio::test]
async fn live() {
    if std::env::var("DATACIRCLE_LIVE").is_err() {
        eprintln!("DATACIRCLE_LIVE is unset: no call of the API itself");
        return;
    }
    let datacircle = Datacircle::new();
    let cases: &[(&str, &str, bool, &str)] = &[
        (
            "datacircle_list_apis",
            r#"{"query":"email finder","limit":3}"#,
            false,
            r#""slug":"email-finder""#,
        ),
        (
            "datacircle_best_plans",
            r#"{"slug":"email-finder","limit":3}"#,
            false,
            r#""rank":1"#,
        ),
        (
            "datacircle_search_plans",
            r#"{"query":"bright data","sort":"price","limit":3}"#,
            false,
            r#""provider":"Bright Data""#,
        ),
        (
            "datacircle_provider",
            r#"{"slug":"Bright Data","limit":3}"#,
            false,
            r#"{"about":"Bright Data has plans on"#,
        ),
        (
            "datacircle_best_plans",
            r#"{"slug":"bright-data"}"#,
            true,
            r#"{"error":"Bright Data is a provider, not an API: datacircle_provider with slug bright-data"#,
        ),
    ];
    for (how, call) in [("as a tool use", 0), ("by name", 1)] {
        for (name, input, fails, has) in cases {
            let (failed, text) = if call == 0 {
                as_model(&datacircle, name, input).await
            } else {
                by_name(&datacircle, name, input).await
            };
            println!("{how} {name}({input}) = {text:.300}");
            assert_eq!(failed, *fails, "{how} {name}({input}) = {text}");
            assert!(
                text.contains(has),
                "{how} {name}({input}) = {text}, want it to hold {has}"
            );
        }
    }
}
