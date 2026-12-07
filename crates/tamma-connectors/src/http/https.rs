//! Blocking connector I/O. The daemon calls this port on its blocking worker pool.
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::blocking::{Client, ClientBuilder};
use reqwest::{redirect, Method, Url};

use super::{
    retry_after_seconds, HttpRequest, HttpResponse, HttpTransport, TransportError,
    MAX_RESPONSE_BYTES,
};

/// A shared pool, initialized on the first blocking call (daemon setup is async).
#[derive(Default, Debug)]
pub struct HttpsTransport {
    client: OnceLock<Result<Client, TransportError>>,
}

fn builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .referer(false)
        .retry(reqwest::retry::never())
        .redirect(redirect::Policy::custom(|attempt| {
            let previous = attempt.previous();
            if previous.len() > 3
                || !attempt.url().username().is_empty()
                || attempt.url().password().is_some()
                || previous
                    .first()
                    .is_none_or(|url| url.origin() != attempt.url().origin())
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
}

fn build_client(builder: ClientBuilder) -> Result<Client, TransportError> {
    builder
        .build()
        .map_err(|_| TransportError::Offline("HTTPS client unavailable".into()))
}

impl HttpsTransport {
    #[cfg(feature = "test-fixtures")]
    pub fn loopback_fixture(
        host: &str,
        addr: std::net::SocketAddr,
        root_der: &[u8],
    ) -> Result<Self, reqwest::Error> {
        assert!(addr.ip().is_loopback());
        let client = builder()
            .no_proxy()
            .resolve(host, addr)
            .add_root_certificate(reqwest::Certificate::from_der(root_der)?)
            .build()?;
        Ok(Self {
            client: OnceLock::from(Ok(client)),
        })
    }
    fn request(
        &self,
        req: &HttpRequest,
        replayable: bool,
        timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        let invalid = || TransportError::Offline("invalid provider request".into());
        let url = Url::parse(&req.url).map_err(|_| invalid())?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(invalid());
        }
        let method = Method::from_bytes(req.method.as_bytes()).map_err(|_| invalid())?;
        let client = self
            .client
            .get_or_init(|| build_client(builder()))
            .as_ref()
            .map_err(Clone::clone)?;
        for attempt in 0..=2 {
            let mut request = client.request(method.clone(), url.clone());
            if let Some(timeout) = timeout {
                request = request.timeout(timeout);
            }
            for (name, value) in &req.headers {
                request = request.header(name, value);
            }
            if let Some(body) = &req.body {
                request = request.body(body.clone());
            }
            let response = request.send().map_err(|error| {
                if error.is_builder() || error.is_connect() {
                    TransportError::Offline("provider connection failed".into())
                } else {
                    TransportError::LostAfterSend("provider response unavailable".into())
                }
            })?;
            let status = response.status();
            if replayable && attempt < 2 && (status.as_u16() == 429 || status.is_server_error()) {
                let backoff = Duration::from_millis(250 << attempt);
                let delay = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(retry_after_seconds)
                    .map(Duration::from_secs)
                    .unwrap_or_default()
                    .max(backoff);
                // A long cooldown belongs in the account budget. Return it to the caller.
                if delay <= Duration::from_secs(2) {
                    drop(response);
                    std::thread::sleep(delay);
                    continue;
                }
            }
            let headers = response
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_owned())))
                .collect();
            let mut body = Vec::new();
            response
                .take(MAX_RESPONSE_BYTES as u64 + 1)
                .read_to_end(&mut body)
                .map_err(|_| {
                    TransportError::LostAfterSend("provider response interrupted".into())
                })?;
            if body.len() > MAX_RESPONSE_BYTES {
                return Err(TransportError::ResponseTooLarge);
            }
            return Ok(HttpResponse {
                status: status.as_u16(),
                headers,
                body,
            });
        }
        unreachable!("last attempt always returns")
    }
}

impl HttpTransport for HttpsTransport {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.request(req, req.method == "GET", None)
    }

    fn send_with_timeout(
        &self,
        req: &HttpRequest,
        timeout: Duration,
    ) -> Result<HttpResponse, TransportError> {
        self.request(req, false, Some(timeout))
    }

    fn send_read(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.request(req, true, None)
    }
}

#[cfg(test)]
mod tests;
