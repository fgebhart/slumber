use crate::{
    collection::Authentication,
    http::{BodyStream, HttpMethod, RenderedBody, RequestBuildErrorKind},
};
use bytes::BytesMut;
use futures::TryStreamExt;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use slumber_template::StreamSource;
use std::borrow::Cow;

pub(crate) const CURL_CMD_CHAR_LIMIT_MULTILINE_AFTER: usize = 100;
/// Builder pattern for constructing cURL commands from a recipe
pub struct CurlBuilder {
    /// Command argument groups. Each group represents a logical unit (e.g., a
    /// flag and its value) that will be joined on a single line. Groups are
    /// then joined with backslash continuations for readability.
    groups: Vec<Vec<Cow<'static, str>>>,
}

impl CurlBuilder {
    /// Start building a new cURL command for an HTTP method
    pub fn new(method: HttpMethod) -> Self {
        let mut slf = Self { groups: vec![] };
        slf.push(["curl".into(), format!("-X{method}").into()]);
        slf
    }

    /// Add the URL, with query parameters, to the command
    pub fn url(
        mut self,
        mut url: reqwest::Url,
        query: &[(String, String)],
    ) -> Self {
        // Add a query string. The empty check prevents a dangling ? if there
        // are no query params
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.push(["--url".into(), format!("'{url}'").into()]);
        self
    }

    /// Add an entire map of headers to the command
    pub fn headers(
        mut self,
        headers: &HeaderMap,
    ) -> Result<Self, RequestBuildErrorKind> {
        for (name, value) in headers {
            self = self.header(name, value)?;
        }
        Ok(self)
    }

    /// Add a header to the command
    pub fn header(
        mut self,
        name: &HeaderName,
        value: &HeaderValue,
    ) -> Result<Self, RequestBuildErrorKind> {
        let value = as_text(value.as_bytes())?;
        self.push(["--header".into(), format!("'{name}: {value}'").into()]);
        Ok(self)
    }

    /// Add an authentication scheme to the command
    pub fn authentication(
        mut self,
        authentication: &Authentication<String>,
    ) -> Self {
        match authentication {
            Authentication::Basic { username, password } => {
                self.push([
                    "--user".into(),
                    format!(
                        "'{username}:{password}'",
                        password = password.as_deref().unwrap_or_default()
                    )
                    .into(),
                ]);
                self
            }
            Authentication::Bearer { token } => self
                .header(
                    &header::AUTHORIZATION,
                    // The token is base64-encoded so we know it's valid
                    &HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
                )
                // Failure isn't possible because we know the value is UTF-8
                .unwrap(),
        }
    }

    /// Add a body to the command. This is async because the body may be an
    /// stream that needs to be resolved.
    pub async fn body(
        mut self,
        body: RenderedBody,
    ) -> Result<Self, RequestBuildErrorKind> {
        match body {
            RenderedBody::Raw(bytes) => {
                let body = as_text(&bytes)?;
                self.push(["--data".into(), format!("'{body}'").into()]);
            }
            // We know how to stream files to curl
            RenderedBody::Stream(BodyStream {
                source: Some(StreamSource::File { path }),
                ..
            }) => {
                // Stream the file
                self.push([
                    "--data".into(),
                    format!("'@{path}'", path = path.to_string_lossy()).into(),
                ]);
            }
            // Any other type of has to be resolved eagerly since curl
            // doesn't support them natively
            RenderedBody::Stream(stream) => {
                let bytes = stream
                    .stream
                    .try_collect::<BytesMut>()
                    .await
                    .map_err(RequestBuildErrorKind::BodyStream)?;
                let body = as_text(&bytes)?;
                self.push(["--data".into(), format!("'{body}'").into()]);
            }
            RenderedBody::Json(json) => {
                // Pretty-print the JSON for better readability
                let pretty_json = prettify_json(&json);
                self.push(["--json".into(), format!("'{pretty_json}'").into()]);
            }
            // Use the first-class form support where possible
            RenderedBody::FormUrlencoded(form) => {
                for (field, value) in form {
                    self.push([
                        "--data-urlencode".into(),
                        format!("'{field}={value}'").into(),
                    ]);
                }
            }
            RenderedBody::FormMultipart(form) => {
                for (field, stream) in form {
                    let argument = if let Some(StreamSource::File { path }) =
                        stream.source
                    {
                        // Files can be passed directly to curl
                        let path = path.to_string_lossy();
                        format!("'{field}=@{path}'")
                    } else {
                        let bytes = stream
                            .stream
                            .try_collect::<BytesMut>()
                            .await
                            .map_err(RequestBuildErrorKind::BodyStream)?;
                        let text = as_text(&bytes)?;
                        format!("'{field}={text}'")
                    };
                    self.push(["-F".into(), argument.into()]);
                }
            }
        }
        Ok(self)
    }

    /// Finalize and return the command. Uses multiline format with backslash
    /// continuations for long commands (> 120 chars) for better readability.
    pub fn build(self) -> String {
        let groups: Vec<String> =
            self.groups.into_iter().map(|g| g.join(" ")).collect();

        // Build single-line version first
        let single_line = groups.join(" ");

        // Use multiline only if the command exceeds the threshold
        if single_line.len() > CURL_CMD_CHAR_LIMIT_MULTILINE_AFTER {
            groups.join(" \\\n  ")
        } else {
            single_line
        }
    }

    /// Push a group of arguments onto the list. Each group will be rendered
    /// on its own line in the output.
    fn push<const N: usize>(&mut self, arguments: [Cow<'static, str>; N]) {
        self.groups.push(arguments.into());
    }
}

/// Pretty-print a JSON value for better readability
fn prettify_json(json: &serde_json::Value) -> String {
    serde_json::to_string_pretty(json).unwrap_or_else(|_| json.to_string())
}

/// Convert bytes to text, or return an error if it's not UTF-8
fn as_text(bytes: &[u8]) -> Result<&str, RequestBuildErrorKind> {
    std::str::from_utf8(bytes).map_err(RequestBuildErrorKind::CurlInvalidUtf8)
}
