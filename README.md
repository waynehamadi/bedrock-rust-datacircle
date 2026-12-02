# Datacircle tools for Amazon Bedrock in the AWS SDK for Rust

Find the best GTM APIs. We benchmark all the GTM APIs and we put the results on our website.

Our website: https://datacircle.dev

This Rust crate gives Amazon Bedrock's Converse API four tools that call Datacircle's open API, https://api.datacircle.dev/v1. You pass the tools to `converse` or `converse_stream` of the [AWS SDK for Rust](https://github.com/awslabs/aws-sdk-rust). This crate runs each Datacircle tool call from the model. Bedrock runs no tools on the model's behalf. You get each tool result, ready to send back to the model. You need no key and no account.

| Tool | What the tool gives | Call |
| --- | --- | --- |
| `datacircle_list_apis` | Every GTM API on Datacircle, with the API's slug, number of plans, number of providers and best plan | `GET /apis` |
| `datacircle_best_plans` | One API's plans, sorted by score out of 100, best first. Each plan comes with a rank and a price per 1,000 calls | `GET /apis/{slug}/best` |
| `datacircle_search_plans` | Plans that match a provider or plan name, on all APIs or on one API. You can sort them by score, provider or price | `GET /plans` |
| `datacircle_provider` | The APIs a provider sells, with the provider's rank and best plan on each API | `GET /providers/{slug}?plans=best` |

## Install

```sh
cargo add bedrock-datacircle --git https://github.com/waynehamadi/bedrock-rust-datacircle --tag v0.1.1
cargo add aws-config aws-sdk-bedrockruntime
cargo add tokio --features full
```

The crate needs Rust 1.88 or later and `aws-sdk-bedrockruntime` 1.115 or later.

## Use the tools with Converse

Put `datacircle.tools()` in the `ToolConfiguration`. Add the model's message to your messages. Then add the user message from `datacircle.results`:

```rust,no_run
use aws_config::BehaviorVersion;
use aws_sdk_bedrockruntime::types::{ContentBlock, ConversationRole, Message, ToolConfiguration};
use bedrock_datacircle::Datacircle;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockruntime::Client::new(&config);
    let datacircle = Datacircle::new();

    let question = ContentBlock::Text("Who are the 3 best providers for the email-finder API?".into());
    let mut messages = vec![Message::builder().role(ConversationRole::User).content(question).build()?];
    let tools = ToolConfiguration::builder().set_tools(Some(datacircle.tools())).build()?;
    loop {
        let out = client
            .converse()
            .model_id("amazon.nova-pro-v1:0")
            .set_messages(Some(messages.clone()))
            .tool_config(tools.clone())
            .send()
            .await?;
        let Some(message) = out.output.and_then(|output| output.as_message().ok().cloned()) else {
            break;
        };
        messages.push(message.clone());
        match datacircle.results(&message).await {
            Some(answers) => messages.push(answers),
            None => {
                for block in &message.content {
                    if let ContentBlock::Text(text) = block {
                        println!("{text}");
                    }
                }
                break;
            }
        }
    }
    Ok(())
}
```

`datacircle.results` gives one user message. That message holds one tool result for each tool call, in the order of the tool calls. `datacircle.results` gives `None` for a model reply with no tool call. The AWS SDK reads your region and credentials from your AWS config, like `AWS_REGION` and `AWS_PROFILE`.

## Use the tools with ConverseStream

Give each event of the stream to an `Accumulator`. `add` gives the text of the event. Print the text of each event to show the answer during the stream. After the stream ends, `message` gives the model's message:

```rust,no_run
use aws_config::BehaviorVersion;
use aws_sdk_bedrockruntime::types::{ContentBlock, ConversationRole, Message, ToolConfiguration};
use bedrock_datacircle::{Accumulator, Datacircle};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockruntime::Client::new(&config);
    let datacircle = Datacircle::new();

    let question = ContentBlock::Text("Which provider has the cheapest email-finder plan?".into());
    let mut messages = vec![Message::builder().role(ConversationRole::User).content(question).build()?];
    let tools = ToolConfiguration::builder().set_tools(Some(datacircle.tools())).build()?;
    loop {
        let mut out = client
            .converse_stream()
            .model_id("amazon.nova-pro-v1:0")
            .set_messages(Some(messages.clone()))
            .tool_config(tools.clone())
            .send()
            .await?;
        let mut events = Accumulator::new();
        while let Some(event) = out.stream.recv().await? {
            print!("{}", events.add(&event));
        }
        let message = events.message();
        messages.push(message.clone());
        match datacircle.results(&message).await {
            Some(answers) => messages.push(answers),
            None => break,
        }
    }
    println!();
    Ok(())
}
```

The message holds the text and the reasoning. The message also holds each tool use. The reasoning keeps the model's signature. Bedrock needs that signature back when the model reasons before a tool call. The stream sends each tool input in pieces of JSON. The message holds the whole input. An empty input is `{}`.

`bedrock_datacircle::collect(&mut out.stream)` reads the stream to the end. Then `collect` gives the message. Use `collect` when your code does not print the answer during the stream.

## Your own tools

Bedrock needs an answer to each tool the model used in a turn. If you add tools of your own, call `datacircle.results_with` in place of `datacircle.results`. Pass a function to `datacircle.results_with`. That function gets each use of one of your tools. That function returns the answer as text. If the function returns an error, the model reads `{"error": "..."}`:

```rust,no_run
use aws_sdk_bedrockruntime::types::{Message, Tool, ToolConfiguration};
use bedrock_datacircle::{Datacircle, to_value};

fn tools(datacircle: &Datacircle, your_tool: Tool) -> Result<ToolConfiguration, Box<dyn std::error::Error>> {
    let mut tools = datacircle.tools();
    tools.push(your_tool);
    Ok(ToolConfiguration::builder().set_tools(Some(tools)).build()?)
}

async fn answers(datacircle: &Datacircle, message: &Message) -> Option<Message> {
    datacircle
        .results_with(message, |tool_use| async move {
            if tool_use.name != "get_time" {
                return Err(format!("No tool is named {}", tool_use.name));
            }
            let input = to_value(&tool_use.input);
            Ok(format!(r#"{{"zone": {}, "time": "12:00"}}"#, input["zone"]))
        })
        .await
}
```

`datacircle.results` gives the model an error for each use of one of your tools. `Datacircle::handles(name)` returns true for a Datacircle tool named `name`. `datacircle.result(&tool_use)` answers one use of a Datacircle tool. `bedrock_datacircle::tool_uses(&message)` lists the tool uses in a message for your code to answer. The list leaves out system tools. Bedrock answers system tools itself.

## Make each call yourself

You can make each call without a model. Give `run` the tool's name and the input as JSON. You get the tool's answer as JSON:

```rust,no_run
use bedrock_datacircle::{BEST_PLANS, Datacircle};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), bedrock_datacircle::Error> {
    let answer = Datacircle::new().run(BEST_PLANS, json!({"slug": "email-finder", "limit": 3})).await?;
    println!("{answer:#}");
    Ok(())
}
```

`list_apis`, `best_plans`, `search_plans` and `provider` each call one tool with typed input instead of JSON.

## What the model reads

Each tool gives the model a JSON object as the text of the tool result. Each plan comes with a rank, provider, plan, score, price per 1,000 (`perThousand`, in dollars) and a page on datacircle.dev. That page lists every field. Each tool also takes an API's name or a provider's name in place of a slug.

For an unknown slug, the model reads `{"error": "..."}` with the API's message and what to send instead. On a network failure, the model reads the network's message in the error. The model can read the error, call the tool again and keep going. `run` gives the API's message or the network's message as the error.

`Datacircle::builder()` sets the API's address and the timeout of each call. The timeout defaults to 30 seconds. The builder also takes your own `reqwest::Client`, for example one with a proxy.

## Network

Each tool call sends HTTPS GET requests to https://api.datacircle.dev/v1 and nowhere else. Most calls send one request. `datacircle_search_plans` sends up to three requests when the first search finds nothing. The requests hold only the tool's input from the model: no key and nothing from your messages. The API takes up to 60 calls a minute from one IP address. The tool waits once, for a minute at most, when the API says to wait. The crate stores nothing.

The calls use rustls. Turn off the default features and turn on `native-tls` to use your system's TLS.

## Links

- Datacircle: https://datacircle.dev
- The API: https://datacircle.dev/api
- The API's spec: https://api.datacircle.dev/v1/openapi.json
- What each key means: https://datacircle.dev/fields

MIT license.
