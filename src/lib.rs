//! Four tools on Datacircle's open API for Amazon Bedrock's Converse API in the AWS SDK for Rust: find the best GTM
//! APIs.
//!
//! We benchmark all the GTM APIs and we put the results on our website, <https://datacircle.dev>. The API needs no key
//! and no account: <https://api.datacircle.dev/v1> (its spec: <https://api.datacircle.dev/v1/openapi.json>).
//!
//! | Tool | Call | What it gives |
//! |---|---|---|
//! | `datacircle_list_apis` | `GET /apis` | every API on the sheet, its slug and its best plan |
//! | `datacircle_best_plans` | `GET /apis/{slug}/best` | an API's plans, best first |
//! | `datacircle_search_plans` | `GET /plans` | plans by API, provider or plan name, by score, name or price |
//! | `datacircle_provider` | `GET /providers/{slug}?plans=best` | the APIs one provider sells, its rank and best plan on each |
//!
//! [`Datacircle::tools`] gives their tool specs for a request's `ToolConfiguration`. Bedrock runs no tool:
//! [`Datacircle::results`] runs each tool use of the model's message and gives the user message that answers them,
//! for the next request. [`Accumulator`] and [`collect`] make the model's message of a `ConverseStream`.

// The README's examples, compiled as doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

mod client;
mod document;
mod error;
mod logic;
mod specs;
mod stream;

pub use client::BASE_URL;
pub use document::{to_document, to_value};
pub use error::Error;
pub use logic::{BestPlansArgs, ListApisArgs, ProviderArgs, SearchPlansArgs};
pub use specs::{BEST_PLANS, LIST_APIS, NAMES, PROVIDER, SEARCH_PLANS};
pub use stream::{Accumulator, collect};

use std::{collections::HashSet, fmt::Display, future::Future, sync::Arc, time::Duration};

use aws_sdk_bedrockruntime::types::{
    ContentBlock, ConversationRole, Message, Tool, ToolResultBlock, ToolResultContentBlock, ToolUseBlock, ToolUseType,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::error_text;

/// Datacircle's open API: its four tools for Bedrock, and its calls as they run them. Cheap to clone: its clones share
/// one HTTP client.
#[derive(Clone, Debug)]
pub struct Datacircle {
    client: Arc<client::Client>,
}

impl Default for Datacircle {
    fn default() -> Self {
        Self::new()
    }
}

impl Datacircle {
    /// Calls [`BASE_URL`], each call waiting 30 s at most.
    pub fn new() -> Self {
        Self::builder().build()
    }

    /// Sets where the tools call, and how long a call may take.
    pub fn builder() -> DatacircleBuilder {
        DatacircleBuilder::default()
    }

    /// The four tool specs, for a request's `ToolConfiguration`, beside the app's own tools.
    pub fn tools(&self) -> Vec<Tool> {
        NAMES.iter().map(|name| specs::tool(name)).collect()
    }

    /// Whether `name` is one of the four tools'.
    pub fn handles(name: &str) -> bool {
        NAMES.contains(&name)
    }

    /// Answers one tool use of the model's message, when it calls one of the four tools: the tool's result as JSON
    /// text, or `{"error": ...}` with the API's words or the failure's, which the model reads and can call again on.
    /// `None` is a use of another tool, for the app to answer.
    pub async fn result(&self, tool_use: &ToolUseBlock) -> Option<ToolResultBlock> {
        if !Self::handles(&tool_use.name) {
            return None;
        }
        let text = match self.run(&tool_use.name, input(tool_use)).await {
            Ok(answer) => answer.to_string(),
            Err(error) => error_text(&error.to_string()),
        };
        Some(text_result(&tool_use.tool_use_id, text))
    }

    /// Answers each tool use of the model's message, in order, in one user message of tool results, for the next
    /// request's messages. `None` is a message with no tool use to answer: the model's answer.
    ///
    /// Bedrock wants every tool use of a turn answered in the next message: a use of another tool than the four is
    /// answered `{"error": "No tool is named ..."}`. [`Self::results_with`] answers the app's own tools.
    pub async fn results(&self, message: &Message) -> Option<Message> {
        self.results_with(message, |tool_use| async move {
            Err::<String, _>(format!("No tool is named {:?} here.", tool_use.name))
        })
        .await
    }

    /// As [`Self::results`], each use of another tool than the four answered by `own`: its answer as text, often
    /// JSON, or an error the model reads as `{"error": its words}`.
    pub async fn results_with<F, Fut, E>(&self, message: &Message, mut own: F) -> Option<Message>
    where
        F: FnMut(ToolUseBlock) -> Fut,
        Fut: Future<Output = Result<String, E>>,
        E: Display,
    {
        let uses = tool_uses(message);
        if uses.is_empty() {
            return None;
        }
        let mut content = Vec::with_capacity(uses.len());
        for tool_use in uses {
            let result = match self.result(tool_use).await {
                Some(result) => result,
                None => {
                    let text = match own(tool_use.clone()).await {
                        Ok(text) => text,
                        Err(error) => error_text(&error.to_string()),
                    };
                    text_result(&tool_use.tool_use_id, text)
                }
            };
            content.push(ContentBlock::ToolResult(result));
        }
        Some(
            Message::builder()
                .role(ConversationRole::User)
                .set_content(Some(content))
                .build()
                .expect("a message with its role and content"),
        )
    }

    /// Runs one of the four tools by its name, with its input as JSON, as a model's tool use does: its answer as
    /// JSON.
    pub async fn run(&self, name: &str, input: Value) -> Result<Value, Error> {
        match name {
            LIST_APIS => self.list_apis(args(name, input)?).await,
            BEST_PLANS => self.best_plans(args(name, input)?).await,
            SEARCH_PLANS => self.search_plans(args(name, input)?).await,
            PROVIDER => self.provider(args(name, input)?).await,
            _ => Err(Error::Advice(format!(
                "No tool is named {name:?} here. Datacircle's tools: {}.",
                NAMES.join(", ")
            ))),
        }
    }

    /// `datacircle_list_apis`: the APIs on the sheet, those whose name holds the most of `query`'s words first.
    pub async fn list_apis(&self, args: ListApisArgs) -> Result<Value, Error> {
        logic::list_apis(&self.client, args).await
    }

    /// `datacircle_best_plans`: an API's plans, best first.
    pub async fn best_plans(&self, args: BestPlansArgs) -> Result<Value, Error> {
        logic::best_plans(&self.client, args).await
    }

    /// `datacircle_search_plans`: the plans of every API or one, by provider or plan name.
    pub async fn search_plans(&self, args: SearchPlansArgs) -> Result<Value, Error> {
        logic::search_plans(&self.client, args).await
    }

    /// `datacircle_provider`: the APIs one provider sells and its rank on each, its best rank first.
    pub async fn provider(&self, args: ProviderArgs) -> Result<Value, Error> {
        logic::provider(&self.client, args).await
    }
}

/// The tool uses of the model's message that the app answers, in order: each tool use, but a system tool's, which
/// Bedrock runs and answers in the same message.
pub fn tool_uses(message: &Message) -> Vec<&ToolUseBlock> {
    let answered: HashSet<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult(result) => Some(result.tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse(tool_use)
                if !answered.contains(tool_use.tool_use_id.as_str())
                    && !matches!(tool_use.r#type, Some(ToolUseType::ServerToolUse)) =>
            {
                Some(tool_use)
            }
            _ => None,
        })
        .collect()
}

/// A tool use's input as JSON: `{}` when it has none.
fn input(tool_use: &ToolUseBlock) -> Value {
    match to_value(&tool_use.input) {
        Value::Null => Value::Object(Default::default()),
        input => input,
    }
}

/// A tool's input as its arguments, or what to send instead: none at all, null, is `{}`.
fn args<T: DeserializeOwned>(name: &str, input: Value) -> Result<T, Error> {
    let input = if input.is_null() {
        Value::Object(Default::default())
    } else {
        input
    };
    if !input.is_object() {
        return Err(Error::Advice(format!("{name}'s input is a JSON object, not {input}.")));
    }
    serde_json::from_value(input).map_err(|error| Error::Advice(format!("{name}'s input doesn't fit: {error}.")))
}

/// A tool result of one text block. A blank text is sent as `{}`: Bedrock refuses a blank one.
fn text_result(id: &str, text: String) -> ToolResultBlock {
    let text = if text.trim().is_empty() { "{}".to_owned() } else { text };
    ToolResultBlock::builder()
        .tool_use_id(id)
        .content(ToolResultContentBlock::Text(text))
        .build()
        .expect("a tool result with its id and content")
}

/// Builds a [`Datacircle`]: where it calls and how long a call may take.
#[derive(Debug, Default)]
pub struct DatacircleBuilder {
    base_url: Option<String>,
    timeout: Option<Duration>,
    http: Option<reqwest::Client>,
}

impl DatacircleBuilder {
    /// The API's address, [`BASE_URL`] when left out.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// How long one call may take, 30 s when left out. A 429 is waited for once on top of it, as its Retry-After
    /// says, a minute at most.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// An HTTP client of the app's own (its proxy, its TLS): its own timeout then holds, [`Self::timeout`] none.
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = Some(http);
        self
    }

    /// The [`Datacircle`] these settings make.
    pub fn build(self) -> Datacircle {
        let base = self
            .base_url
            .unwrap_or_else(|| BASE_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let http = self.http.unwrap_or_else(|| {
            reqwest::Client::builder()
                .timeout(self.timeout.unwrap_or(Duration::from_secs(30)))
                .build()
                .unwrap_or_default()
        });
        Datacircle {
            client: Arc::new(client::Client::new(base, http)),
        }
    }
}
