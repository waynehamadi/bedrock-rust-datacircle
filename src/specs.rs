//! The four tools as the model reads them: their names, what each gives, and their input schemas.

use aws_sdk_bedrockruntime::types::{Tool, ToolInputSchema, ToolSpecification};
use serde_json::{Value, json};

use crate::document::to_document;

/// `datacircle_list_apis`' name.
pub const LIST_APIS: &str = "datacircle_list_apis";
/// `datacircle_best_plans`' name.
pub const BEST_PLANS: &str = "datacircle_best_plans";
/// `datacircle_search_plans`' name.
pub const SEARCH_PLANS: &str = "datacircle_search_plans";
/// `datacircle_provider`'s name.
pub const PROVIDER: &str = "datacircle_provider";

/// The four tools' names, in the order [`crate::Datacircle::tools`] gives them.
pub const NAMES: [&str; 4] = [LIST_APIS, BEST_PLANS, SEARCH_PLANS, PROVIDER];

fn about(name: &str) -> &'static str {
    match name {
        LIST_APIS => {
            "Lists the GTM APIs on Datacircle's sheet (https://datacircle.dev), with each API's slug, how many plans and providers it has and its best plan. Call it for an API's slug you don't know: datacircle_best_plans takes a slug, like email-finder. A provider's plans are in datacircle_search_plans and datacircle_provider."
        }
        BEST_PLANS => {
            "Gives an API's plans best first by their score out of 100 on Datacircle's benchmark (https://datacircle.dev), each with its rank, provider, plan, $ per 1,000 calls and its page. perThousand is a plan's price of 1,000 items in dollars, pay the plan's whole price in its currency."
        }
        SEARCH_PLANS => {
            "Searches every plan on Datacircle's sheet (https://datacircle.dev), or one API's, by provider or plan name, sorted by score, provider or price. Gives how many were found and up to limit of them. perThousand is a plan's price of 1,000 items in dollars, pay the plan's whole price in its currency."
        }
        _ => {
            "Gives the APIs one provider sells and its rank on each on Datacircle's benchmark (https://datacircle.dev), with its best plan there, its best rank first. total counts the APIs it sells, ranked those where it has a rank (its place among the API's providers, 1 the best)."
        }
    }
}

fn text(about: &str) -> Value {
    json!({ "type": "string", "description": about })
}

fn count(low: i64, high: Option<i64>, about: &str) -> Value {
    let mut field = json!({ "type": "integer", "minimum": low, "description": about });
    if let Some(high) = high {
        field["maximum"] = json!(high);
    }
    field
}

/// A tool's input schema, a JSON schema of an object, as Bedrock takes it.
pub fn schema(name: &str) -> Value {
    let (properties, required): (Value, &[&str]) = match name {
        LIST_APIS => (
            json!({
                "query": text("Words of the API's name or slug, like email or linkedin profile: the APIs that hold the most of them come first. The sheet's order when left out"),
                "limit": count(1, Some(200), "How many APIs to give, 1 to 200. 10 when left out: the sheet has about 150"),
            }),
            &[],
        ),
        BEST_PLANS => (
            json!({
                "slug": text("The API's slug, like email-finder or linkedin-profile, as datacircle_list_apis gives it"),
                "limit": count(1, Some(50), "How many plans to give, 1 to 50. 10 when left out"),
            }),
            &["slug"],
        ),
        SEARCH_PLANS => (
            json!({
                "api": text("Only this API's plans: its name or slug, like email-finder. A provider's name goes in query, never here. Every API when left out"),
                "query": text("Words that must all appear in the provider's or plan's name, like bright data"),
                "sort": {
                    "type": "string",
                    "enum": ["score", "provider", "price"],
                    "description": "score (best first, the default), provider (A to Z) or price ($ per 1,000, lowest first)",
                },
                "limit": count(1, Some(50), "How many plans to give, 1 to 50. 10 when left out"),
                "offset": count(0, None, "How many found plans to skip first. 0 when left out"),
            }),
            &[],
        ),
        _ => (
            json!({
                "slug": text("The provider's slug, like bright-data, or its name, like Bright Data: the name is made a slug"),
                "limit": count(1, Some(200), "How many of its APIs to give, its best rank first, 1 to 200. 10 when left out"),
            }),
            &["slug"],
        ),
    };
    let mut schema = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

/// The tool spec of one of the four tools.
pub fn tool(name: &'static str) -> Tool {
    let spec = ToolSpecification::builder()
        .name(name)
        .description(about(name))
        .input_schema(ToolInputSchema::Json(to_document(&schema(name))))
        .build()
        .expect("a tool spec with its name");
    Tool::ToolSpec(spec)
}
