/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::tools::{
    engine::{ToolEngine, ToolResult},
    spec::ArgName,
};
use serde_json::Value;
use std::time::Duration;
use url::Url;
use websearch::{SearchOptions, providers::DuckDuckGoProvider, web_search};

impl ToolEngine {
    pub(super) async fn websearch_tool(args: &Value) -> ToolResult {
        let query = match args.get(ArgName::Query).and_then(Value::as_str) {
            Some(q) => q,
            None => return Self::required_arg(ArgName::Query),
        };
        let max_results = match args.get(ArgName::MaxResults) {
            None => 5,
            Some(v) => match v.as_u64().filter(|&n| n > 0 && n <= u32::MAX as u64) {
                Some(n) => n as u32,
                None => {
                    return ToolResult::Failure(
                        "max_results must be a positive integer".to_string(),
                    );
                }
            },
        };
        let results = web_search(SearchOptions {
            query: query.to_string(),
            max_results: Some(max_results),
            provider: Box::new(DuckDuckGoProvider::new()),
            ..Default::default()
        })
        .await;

        match results {
            Ok(results) => ToolResult::Text(
                results
                    .iter()
                    .map(|r| {
                        format!(
                            "{}\n{}\n{}",
                            r.title,
                            r.url,
                            r.snippet.as_deref().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            Err(e) => ToolResult::Error(format!("Web search failed: {e}")),
        }
    }

    pub(super) async fn webfetch_tool(args: &Value) -> ToolResult {
        let url_str = match args.get(ArgName::Url).and_then(|v| v.as_str()) {
            Some(u) => u,
            None => return Self::required_arg(ArgName::Url),
        };

        let parsed = match Url::parse(url_str) {
            Ok(u) => u,
            Err(e) => return ToolResult::Failure(format!("Invalid url: {e}")),
        };

        match parsed.scheme() {
            "http" | "https" => {}
            other => return ToolResult::Failure(format!("Unsupported url scheme: {other}")),
        }

        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("gaius-webfetch/0.1")
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolResult::Error(format!("Failed to build http client: {e}")),
        };

        let resp = match client.get(parsed).send().await {
            Ok(r) => r,
            Err(e) => return ToolResult::Error(format!("Request failed: {e}")),
        };

        let status = resp.status();
        if !status.is_success() {
            return ToolResult::Error(format!("Request returned non-success status: {status}"));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => return ToolResult::Error(format!("Failed to read response body: {e}")),
        };

        let text = match String::from_utf8(bytes.to_vec()) {
            Ok(t) => t,
            Err(e) => return ToolResult::Error(format!("Response body is not valid UTF-8: {e}")),
        };

        const MAX_CHARS: usize = 50_000;
        let truncate = |s: String| -> String {
            if s.chars().count() > MAX_CHARS {
                let end = s
                    .char_indices()
                    .nth(MAX_CHARS)
                    .map(|(i, _)| i)
                    .unwrap_or(s.len());
                format!("[truncated to first {} chars]\n{}", MAX_CHARS, &s[..end])
            } else {
                s
            }
        };

        if content_type.to_ascii_lowercase().contains("text/html") {
            let cleaned = html2md::rewrite_html(&text, false);
            ToolResult::Text(truncate(cleaned))
        } else {
            // Non-HTML responses (JSON, plain text, XML, etc.) are returned as-is.
            ToolResult::Text(truncate(text))
        }
    }
}
