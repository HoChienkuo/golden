//! Shared HTTP transport settings.

use std::time::Duration;

/// HTTP transport settings shared by every provider.
///
/// Use [`with_http_client`](crate::DeepSeekLlm::with_http_client) on any provider
/// to configure proxies, DNS, TLS, pooling and connection timeouts externally.
/// Calling `with_http_config` before or after injection has the same effect.
///
/// The defaults impose no timeout. With an injected client, only `timeout`
/// applies, overriding the client's total timeout for non-streaming requests
/// when set. Client timeouts can still limit streams.
///
/// ```
/// use std::time::Duration;
///
/// use golden_agent::{DeepSeekLlm, HttpConfig};
///
/// let config = HttpConfig::new()
///     .timeout(Duration::from_secs(60))
///     .connect_timeout(Duration::from_secs(10));
///
/// let llm = DeepSeekLlm::new("api-key").with_http_config(config);
///
/// // Keep the 60-second non-streaming timeout, but let the client manage connections.
/// let client = golden_agent::reqwest::Client::new();
/// let llm = llm.with_http_client(client.clone());
/// let local = golden_agent::OllamaLlm::new().with_http_client(client);
/// ```
#[derive(Debug, Clone, Default)]
pub struct HttpConfig {
    /// A total timeout applied to each non-streaming request.
    ///
    /// Streaming requests ignore this value, because a long generation is
    /// expected to keep the response body open. Configure
    /// [`connect_timeout`](Self::connect_timeout) to bound their connection.
    pub timeout: Option<Duration>,
    /// A timeout applied while establishing a connection, for every request.
    /// Ignored when a client is injected.
    pub connect_timeout: Option<Duration>,
}

impl HttpConfig {
    /// Creates the default configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the total timeout applied to non-streaming requests.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Sets the connection-establishment timeout.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Builds the `reqwest` client implied by this configuration.
    pub(crate) fn build_client(&self) -> reqwest::Client {
        let mut builder = reqwest::Client::builder();
        if let Some(connect_timeout) = self.connect_timeout {
            builder = builder.connect_timeout(connect_timeout);
        }
        builder.build().expect("failed to build the HTTP client")
    }

    /// Applies the configured total timeout, for non-streaming requests only.
    pub(crate) fn bound(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.timeout {
            Some(timeout) => builder.timeout(timeout),
            None => builder,
        }
    }
}

/// Keeps application-owned clients intact when request settings change.
#[derive(Clone, Default)]
pub(crate) struct HttpTransport {
    pub(crate) client: reqwest::Client,
    pub(crate) config: HttpConfig,
    injected: bool,
}

impl HttpTransport {
    pub(crate) fn set_client(&mut self, client: reqwest::Client) {
        self.client = client;
        self.injected = true;
    }

    pub(crate) fn set_config(&mut self, config: HttpConfig) {
        if !self.injected {
            self.client = config.build_client();
        }
        self.config = config;
    }
}

/// Send a prepared request, preserving the provider's error body on failure.
/// Callers apply non-streaming timeouts before passing the request here.
pub(super) async fn send(
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, crate::Error> {
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.json::<crate::ApiErrorBody>().await.ok();
        return Err(crate::Error::api(status, body));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_transport_has_no_timeouts() {
        let http = HttpTransport::default();
        assert!(!http.injected);
        assert_eq!(http.config.connect_timeout, None);
        assert_eq!(http.config.timeout, None);
        let request = http
            .config
            .bound(http.client.get("http://localhost"))
            .build()
            .unwrap();
        assert!(request.timeout().is_none());
    }
}
