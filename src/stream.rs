//! A ConverseStream's events gathered into the model's message, as Converse gives it.

use std::collections::BTreeMap;

use aws_sdk_bedrockruntime::{
    primitives::{Blob, event_stream::EventReceiver},
    types::{
        ContentBlock, ContentBlockDelta, ContentBlockStart, ConversationRole, ConverseStreamOutput, Message,
        ReasoningContentBlock, ReasoningContentBlockDelta, ReasoningTextBlock, StopReason, ToolUseBlock, ToolUseType,
        error::ConverseStreamOutputError,
    },
};
use serde_json::Value;

use crate::document::to_document;

/// Gathers a ConverseStream's events into the model's message, as Converse gives it: its text, its reasoning, with the
/// signature Bedrock wants back beside a tool use, and each tool use, whose input comes in pieces of JSON. Other blocks
/// (citations, images, a system tool's use and result, which Bedrock runs itself) are left out.
#[derive(Debug, Default)]
pub struct Accumulator {
    stop_reason: Option<StopReason>,
    blocks: BTreeMap<i32, Streamed>,
}

/// One content block of the stream, by its index.
#[derive(Debug, Default)]
struct Streamed {
    text: String,
    reasoning: String,
    signature: String,
    redacted: Vec<u8>,
    input: String,
    /// A tool use's id and name, from its start.
    tool_use: Option<(String, String)>,
    /// A system tool's use or result: left out.
    system: bool,
}

impl Accumulator {
    /// An accumulator with no event yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the stream's next event, and gives the text it adds to the model's answer, for an app that shows the
    /// answer as it comes: empty for an event with no text.
    pub fn add<'e>(&mut self, event: &'e ConverseStreamOutput) -> &'e str {
        match event {
            ConverseStreamOutput::ContentBlockStart(event) => {
                let block = self.blocks.entry(event.content_block_index).or_default();
                match &event.start {
                    Some(ContentBlockStart::ToolUse(start)) => {
                        if matches!(start.r#type, Some(ToolUseType::ServerToolUse)) {
                            block.system = true;
                        } else {
                            block.tool_use = Some((start.tool_use_id.clone(), start.name.clone()));
                        }
                    }
                    Some(ContentBlockStart::ToolResult(_)) => block.system = true,
                    _ => {}
                }
            }
            ConverseStreamOutput::ContentBlockDelta(event) => {
                let block = self.blocks.entry(event.content_block_index).or_default();
                match &event.delta {
                    Some(ContentBlockDelta::Text(text)) => {
                        block.text.push_str(text);
                        return text;
                    }
                    Some(ContentBlockDelta::ToolUse(delta)) => block.input.push_str(&delta.input),
                    Some(ContentBlockDelta::ReasoningContent(reasoning)) => match reasoning {
                        ReasoningContentBlockDelta::Text(text) => block.reasoning.push_str(text),
                        ReasoningContentBlockDelta::Signature(signature) => block.signature.push_str(signature),
                        ReasoningContentBlockDelta::RedactedContent(blob) => {
                            block.redacted.extend_from_slice(blob.as_ref())
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            ConverseStreamOutput::MessageStop(event) => self.stop_reason = Some(event.stop_reason.clone()),
            _ => {}
        }
        ""
    }

    /// The stream's stop reason, from its last event: `ToolUse` when the model used tools.
    pub fn stop_reason(&self) -> Option<&StopReason> {
        self.stop_reason.as_ref()
    }

    /// The model's message the events make, for the next request's messages and for
    /// [`Datacircle::results`](crate::Datacircle::results). A tool use's input that is no JSON object, like none at
    /// all, is given as `{}`: Bedrock takes only an object. A blank text is left out, as Bedrock refuses it.
    pub fn message(&self) -> Message {
        let mut content = Vec::new();
        for block in self.blocks.values().filter(|block| !block.system) {
            if let Some((id, name)) = &block.tool_use {
                let input = match serde_json::from_str::<Value>(&block.input) {
                    Ok(input @ Value::Object(_)) => input,
                    _ => Value::Object(Default::default()),
                };
                let tool_use = ToolUseBlock::builder()
                    .tool_use_id(id)
                    .name(name)
                    .input(to_document(&input))
                    .build()
                    .expect("a tool use with its id, name and input");
                content.push(ContentBlock::ToolUse(tool_use));
            } else if !block.redacted.is_empty() {
                content.push(ContentBlock::ReasoningContent(ReasoningContentBlock::RedactedContent(
                    Blob::new(block.redacted.clone()),
                )));
            } else if !block.reasoning.is_empty() || !block.signature.is_empty() {
                let reasoning = ReasoningTextBlock::builder()
                    .text(&block.reasoning)
                    .set_signature(Some(block.signature.clone()).filter(|signature| !signature.is_empty()))
                    .build()
                    .expect("a reasoning block with its text");
                content.push(ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(
                    reasoning,
                )));
            } else if !block.text.trim().is_empty() {
                content.push(ContentBlock::Text(block.text.clone()));
            }
        }
        Message::builder()
            .role(ConversationRole::Assistant)
            .set_content(Some(content))
            .build()
            .expect("a message with its role and content")
    }
}

/// Reads a ConverseStream's events to its end and gives the model's message they make, or the stream's error.
// The SDK's own error, as its `recv()` gives it: boxed, an app's `?` on the SDK's calls and on this one would differ.
#[allow(clippy::result_large_err)]
pub async fn collect(
    stream: &mut EventReceiver<ConverseStreamOutput, ConverseStreamOutputError>,
) -> Result<Message, aws_sdk_bedrockruntime::Error> {
    let mut events = Accumulator::new();
    while let Some(event) = stream.recv().await? {
        events.add(&event);
    }
    Ok(events.message())
}
