use serde_json::json;

/// A call that gave no data. Its words are what the model reads, as `{"error": ...}`: the API's own, or what to send
/// instead, so that it can call again.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Input no call can take, like an empty slug or a tool of another name: what to send instead.
    #[error("{0}")]
    Advice(String),
    /// A 4xx answer, with the API's words, and what to send instead where the tool knows it.
    #[error("{message}")]
    Api {
        /// Its HTTP status.
        status: u16,
        /// Its words.
        message: String,
    },
    /// Another answer than 200 or a 4xx.
    #[error("Datacircle's API answered {0}: try again later")]
    Status(u16),
    /// No answer in time.
    #[error("Datacircle's API did not answer in time: try again later")]
    Timeout,
    /// The API could not be reached.
    #[error("Datacircle's API could not be reached: {0}")]
    Network(String),
    /// An answer that is no JSON of the API's.
    #[error("Datacircle's API answered no JSON: {0}")]
    Decode(String),
}

impl Error {
    pub(crate) fn from_reqwest(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Network(error.without_url().to_string())
        }
    }
}

/// What the model reads for a failure: `{"error": its words}`.
pub(crate) fn error_text(words: &str) -> String {
    json!({ "error": words }).to_string()
}
