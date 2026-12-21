use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("Chrome was not found: {0}")]
    NotFound(String),
    #[error("could not launch Chrome: {0}")]
    Launch(String),
    /// Chrome exited or the DevTools connection dropped.
    #[error("the browser crashed or disconnected: {0}")]
    Crashed(String),
    /// A CDP command failed.
    #[error("{0}")]
    Cdp(String),
    /// The action cannot be done; the text is shown to the model.
    #[error("{0}")]
    Action(String),
}

impl From<chromey::error::CdpError> for BrowserError {
    fn from(e: chromey::error::CdpError) -> Self {
        Self::Cdp(e.to_string())
    }
}

impl BrowserError {
    /// The text for a tool result.
    pub(crate) fn for_model(&self) -> String {
        match self {
            Self::Action(m) => {
                if m.starts_with("Error:") {
                    m.clone()
                } else {
                    format!("Error: {m}")
                }
            }
            other => format!("Error: {other}"),
        }
    }
}
