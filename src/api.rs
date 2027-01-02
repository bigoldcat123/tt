use crate::{history::Input, message::Usage};
use anyhow::{Context, Result, bail, ensure};
use curl::easy::{Easy, List};
use serde_json::{Value, json};
use std::io::Read;
use std::{
    cell::Cell,
    env,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    pub fn next(self) -> Self {
        match self {
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Low,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub url: String,
    pub key: String,
    pub model: String,
    pub effort: Effort,
    pub(crate) summary_unsupported: Arc<AtomicBool>,
}

fn endpoint(base: &str) -> String {
    let base = base.trim_end_matches('/');
    let base = base
        .strip_suffix("/chat/completions")
        .or_else(|| base.strip_suffix("/responses"))
        .unwrap_or(base);
    format!("{base}/responses")
}

impl Config {
    pub fn load() -> Self {
        let base =
            env::var("OPENAI_BASE_URL").unwrap_or_else(|_| "https://api.openai.com/v1".into());
        Self {
            url: endpoint(&base),
            key: env::var("OPENAI_API_KEY").unwrap_or_default(),
            model: env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-5-mini".into()),
            effort: Effort::Medium,
            summary_unsupported: Default::default(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.key.trim().is_empty(),
            "未设置 OPENAI_API_KEY，请设置后重启"
        );
        ensure!(!self.key.contains(char::is_control), "API Key 含有无效字符");
        ensure!(!self.model.trim().is_empty(), "请设置 OPENAI_MODEL");
        ensure!(
            self.url.starts_with("https://") || self.url.starts_with("http://"),
            "无效的 OPENAI_BASE_URL"
        );
        Ok(())
    }

    pub fn request(
        &self,
        input: &mut Input,
        instructions: &str,
        tools: &[Value],
        stop: &AtomicBool,
        mut delta: impl FnMut(Delta<'_>),
    ) -> Result<Vec<Value>> {
        self.validate()?;
        let mut options = json!({
            "model":self.model,"stream":true,"store":false,
            "reasoning":{"effort":self.effort.as_str()},
            "include":["reasoning.encrypted_content"],
            "instructions":instructions,"tools":tools
        });
        if !self.summary_unsupported.load(Ordering::Relaxed) {
            options["reasoning"]["summary"] = json!("auto");
        }
        let mut retries = 0;
        loop {
            let mut emitted = false;
            let (code, mut stream) = post_with_retry(stop, &mut retries, &mut delta, |delta| {
                emitted = false;
                self.post(input, &options, stop, &mut |part| {
                    emitted = true;
                    delta(part);
                })
            })?;
            if (200..300).contains(&code) {
                return stream.finish(&mut delta);
            }
            stream.other.extend_from_slice(&stream.pending);
            let message = String::from_utf8_lossy(&stream.other);
            if code == 413 || message.contains("context_length_exceeded") {
                bail!(
                    "HTTP {code}  完整历史超出网关或模型限制。记录已保留，可用 /new 开始新对话。"
                );
            }
            if !emitted
                && options["reasoning"].get("summary").is_some()
                && rejects_summary(code, &message)
            {
                self.summary_unsupported.store(true, Ordering::Relaxed);
                options["reasoning"]
                    .as_object_mut()
                    .unwrap()
                    .remove("summary");
                continue;
            }
            bail!(
                "HTTP {code}  {}",
                message.chars().take(420).collect::<String>()
            );
        }
    }

    fn post(
        &self,
        input: &mut Input,
        options: &Value,
        stop: &AtomicBool,
        delta: &mut impl FnMut(Delta<'_>),
    ) -> Result<(u32, Stream)> {
        let (length, mut payload) = input.payload(options)?;
        let mut http = Easy::new();
        http.url(&self.url)?;
        http.connect_timeout(Duration::from_secs(15))?;
        http.progress(true)?;
        let mut headers = List::new();
        headers.append("Content-Type: application/json")?;
        headers.append("Accept: text/event-stream")?;
        // Avoid waiting for 100 Continue on large uploads to compatible gateways.
        headers.append("Expect:")?;
        headers.append(&format!("Authorization: Bearer {}", self.key))?;
        http.http_headers(headers)?;
        http.post(true)?;
        http.post_field_size(length)?;
        let mut stream = Stream::default();
        let mut failure = None;
        let idle = ReceiveTimeout::new(Instant::now());
        let result = {
            let mut transfer = http.transfer();
            transfer
                .read_function(|buf| payload.read(buf).map_err(|_| curl::easy::ReadError::Abort))?;
            transfer.progress_function(|_, _, _, _| {
                !stop.load(Ordering::Relaxed) && !idle.expired(Instant::now())
            })?;
            transfer.write_function(|bytes| {
                if !bytes.is_empty() && !idle.received(Instant::now()) {
                    return Ok(0);
                }
                if let Err(e) = stream.feed(bytes, delta) {
                    failure = Some(e);
                    return Ok(0);
                }
                Ok(bytes.len())
            })?;
            transfer.perform()
        };
        ensure!(!stop.load(Ordering::Relaxed), "已取消");
        if let Some(e) = failure {
            return Err(e);
        }
        // 回调中止会返回取消或写入错误，统一转为 CURLE_OPERATION_TIMEDOUT 以便重试。
        let result = if idle.timed_out.get() {
            Err(curl::Error::new(28))
        } else {
            result
        };
        // 已收到 response.completed 时，连接迟迟未关闭也无需重新生成。
        if !matches!(&result, Err(e) if e.is_operation_timedout() && stream.output.is_some()) {
            result.context("请求 Responses API 失败")?;
        }
        let code = http.response_code()?;
        Ok((code, stream))
    }
}

struct ReceiveTimeout {
    last_received: Cell<Instant>,
    timed_out: Cell<bool>,
}

impl ReceiveTimeout {
    fn new(now: Instant) -> Self {
        Self {
            last_received: Cell::new(now),
            timed_out: Cell::new(false),
        }
    }

    fn expired(&self, now: Instant) -> bool {
        if now.duration_since(self.last_received.get()) >= Duration::from_secs(5) {
            self.timed_out.set(true);
        }
        self.timed_out.get()
    }

    fn received(&self, now: Instant) -> bool {
        // 数据可能在超时后、下一次进度回调前到达。
        if self.expired(now) {
            return false;
        }
        self.last_received.set(now);
        true
    }
}

fn post_with_retry<F: FnMut(Delta<'_>)>(
    stop: &AtomicBool,
    retries: &mut usize,
    delta: &mut F,
    mut post: impl FnMut(&mut F) -> Result<(u32, Stream)>,
) -> Result<(u32, Stream)> {
    const MAX_RETRIES: usize = 5;
    loop {
        ensure!(!stop.load(Ordering::Relaxed), "已取消");
        let result = post(delta);
        let timed_out = match &result {
            Ok((code, _)) => matches!(code, 408 | 504),
            Err(err) => err
                .downcast_ref::<curl::Error>()
                .is_some_and(curl::Error::is_operation_timedout),
        };
        if !timed_out || *retries >= MAX_RETRIES {
            return result;
        }
        *retries += 1;
        delta(Delta::Retry(format!(
            "Responses API 超时，1 秒后重试（{retries}/{MAX_RETRIES}）"
        )));
        // 等待期间仍允许用户中断任务。
        for _ in 0..20 {
            ensure!(!stop.load(Ordering::Relaxed), "已取消");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn rejects_summary(code: u32, body: &str) -> bool {
    if !matches!(code, 400 | 403 | 422) {
        return false;
    }
    let body = body.to_lowercase();
    let error = serde_json::from_str::<Value>(&body).unwrap_or_default();
    let param = error.pointer("/error/param").and_then(Value::as_str);
    if let Some(param) = param {
        return matches!(param, "reasoning.summary" | "summary");
    }
    (body.contains("summary") || body.contains("reasoning summaries"))
        && [
            "unsupported",
            "not supported",
            "does not support",
            "unknown parameter",
            "unknown field",
            "unrecognized",
            "not permitted",
            "extra_forbidden",
            "must be verified",
            "不支持",
        ]
        .iter()
        .any(|phrase| body.contains(phrase))
}

fn response_usage(value: &Value) -> Option<Usage> {
    let input = value["input_tokens"].as_u64();
    let total = value["total_tokens"]
        .as_u64()
        .or_else(|| input?.checked_add(value["output_tokens"].as_u64()?))?;
    let cached = value["input_tokens_details"]["cached_tokens"].as_u64();
    let (tracked_input, cached) = input
        .zip(cached)
        .filter(|(i, c)| c <= i)
        .unwrap_or_default();
    Some(Usage {
        total,
        tracked_input,
        cached,
    })
}

pub enum Delta<'a> {
    Retry(String),
    Usage(Usage),
    Answer(&'a str),
    Summary(&'a str),
    Reasoning(&'a str),
    ReasoningDone(&'a str),
}

#[derive(Default)]
struct Stream {
    summary_part: Option<(u64, u64)>,
    pending: Vec<u8>,
    data: String,
    other: Vec<u8>,
    output: Option<Vec<Value>>,
    received: usize,
}

impl Stream {
    fn feed(&mut self, bytes: &[u8], delta: &mut impl FnMut(Delta<'_>)) -> Result<()> {
        self.received += bytes.len();
        ensure!(self.received <= 8 * 1024 * 1024, "响应超过 8 MiB");
        for chunk in bytes.split_inclusive(|b| *b == b'\n') {
            self.pending.extend_from_slice(chunk);
            if !chunk.ends_with(b"\n") {
                continue;
            }
            let line = std::str::from_utf8(&self.pending)?.trim_end_matches(['\r', '\n']);
            if line.is_empty() && !self.data.is_empty() {
                let data = std::mem::take(&mut self.data);
                if data.trim() != "[DONE]" {
                    self.event(
                        serde_json::from_str(&data).context("无效的 SSE 数据")?,
                        delta,
                    )?;
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                self.data.push_str(value);
                self.data.push('\n');
            } else if !["event:", ":", "id:", "retry:"]
                .iter()
                .any(|p| line.starts_with(p))
            {
                self.other.extend_from_slice(&self.pending);
            }
            self.pending.clear();
        }
        Ok(())
    }

    fn event(&mut self, mut event: Value, delta: &mut impl FnMut(Delta<'_>)) -> Result<()> {
        let kind = event["type"].as_str().unwrap_or("");
        if matches!(
            kind,
            "response.completed" | "response.incomplete" | "response.failed"
        ) && self.output.is_none()
            && let Some(usage) = response_usage(&event["response"]["usage"])
        {
            delta(Delta::Usage(usage));
        }
        let reasoning = match kind {
            "response.reasoning_content.delta" | "response.reasoning_text.delta" => {
                event["delta"].as_str()
            }
            "response.completed" => None,
            _ => event["reasoning_content"]
                .as_str()
                .or_else(|| event.pointer("/delta/reasoning_content")?.as_str())
                .or_else(|| {
                    event
                        .pointer("/choices/0/delta/reasoning_content")?
                        .as_str()
                }),
        };
        if let Some(text) = reasoning.filter(|text| !text.is_empty()) {
            delta(Delta::Reasoning(text));
        }
        match kind {
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = event["delta"].as_str() {
                    delta(Delta::Answer(text));
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(text) = event["delta"].as_str().filter(|s| !s.is_empty()) {
                    let part = (
                        event["output_index"].as_u64().unwrap_or_default(),
                        event["summary_index"].as_u64().unwrap_or_default(),
                    );
                    if self
                        .summary_part
                        .replace(part)
                        .is_some_and(|prev| prev != part)
                    {
                        delta(Delta::Summary("\n\n"));
                    }
                    delta(Delta::Summary(text));
                }
            }
            "response.completed" => {
                let items = output(&mut event["response"])?;
                let content = items
                    .iter()
                    .filter(|item| matches!(item["type"].as_str(), Some("message" | "reasoning")))
                    .filter_map(|item| item["reasoning_content"].as_str())
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !content.is_empty() {
                    delta(Delta::ReasoningDone(&content));
                } else if let Some(text) = event["response"]["reasoning_content"]
                    .as_str()
                    .or_else(|| event["reasoning_content"].as_str())
                    .filter(|text| !text.trim().is_empty())
                {
                    delta(Delta::ReasoningDone(text));
                }
                self.output = Some(items);
            }
            "error" | "response.failed" | "response.incomplete" => {
                let reason = event
                    .pointer("/response/error/message")
                    .or_else(|| event.pointer("/response/incomplete_details/reason"))
                    .or_else(|| event.get("message"))
                    .unwrap_or(&event["type"]);
                bail!("模型请求未完成  {reason}");
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(mut self, delta: &mut impl FnMut(Delta<'_>)) -> Result<Vec<Value>> {
        self.feed(b"\n\n", delta)?;
        if let Some(items) = self.output {
            return Ok(items);
        }
        // Some compatible endpoints ignore stream=true and return a JSON response.
        if let Ok(response) = serde_json::from_slice::<Value>(&self.other) {
            let status = match response["status"].as_str() {
                None | Some("completed") => "response.completed",
                Some("failed") => "response.failed",
                _ => "response.incomplete",
            };
            let mut event = json!({"type":status});
            event["response"] = response;
            self.event(event, delta)?;
            return self.output.context("缺少完整响应");
        }
        bail!("响应流中断，未收到 response.completed")
    }
}

fn output(response: &mut Value) -> Result<Vec<Value>> {
    match response["output"].take() {
        Value::Array(items) if !items.is_empty() => Ok(items),
        _ => bail!("Responses API 未返回有效 output"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_timeout_restarts_on_each_chunk() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let idle = ReceiveTimeout::new(start);
        assert!(!idle.expired(at(239)));
        assert!(idle.expired(at(240)));

        let idle = ReceiveTimeout::new(start);
        assert!(idle.received(at(200)));
        assert!(!idle.expired(at(300)));
        assert!(idle.received(at(400)));
        assert!(!idle.expired(at(639)));
        assert!(!idle.received(at(640)));
        assert!(idle.timed_out.get());
    }

    #[test]
    fn retry_timeout_then_success() -> Result<()> {
        let mut calls = 0;
        let mut notices = Vec::new();
        let start = std::time::Instant::now();
        let (code, _) = post_with_retry(
            &false.into(),
            &mut 0,
            &mut |part| {
                if let Delta::Retry(text) = part {
                    notices.push(text);
                }
            },
            |_| {
                calls += 1;
                if calls == 1 {
                    // CURLE_OPERATION_TIMEDOUT
                    return Err(curl::Error::new(28)).context("请求 Responses API 失败");
                }
                Ok((200, Stream::default()))
            },
        )?;
        assert_eq!((calls, code), (2, 200));
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("1/5"));
        assert!(start.elapsed() >= Duration::from_secs(1));
        Ok(())
    }

    #[test]
    fn retry_limit_preserves_last_timeout() -> Result<()> {
        let mut calls = 0;
        let mut notices = 0;
        let (code, _) = post_with_retry(
            &false.into(),
            &mut 0,
            &mut |part| {
                assert!(matches!(part, Delta::Retry(_)));
                notices += 1;
            },
            |_| {
                calls += 1;
                Ok((if calls == 1 { 408 } else { 504 }, Stream::default()))
            },
        )?;
        assert_eq!((calls, notices, code), (6, 5, 504));
        Ok(())
    }

    #[test]
    fn retry_respects_cancellation_and_ignores_other_errors() -> Result<()> {
        let stop = AtomicBool::new(false);
        let (code, _) = post_with_retry(&stop, &mut 0, &mut |_| panic!(), |_| {
            Ok((503, Stream::default()))
        })?;
        assert_eq!(code, 503);
        let mut calls = 0;
        let result = post_with_retry(
            &stop,
            &mut 0,
            &mut |_| stop.store(true, Ordering::Relaxed),
            |_| {
                calls += 1;
                Ok((504, Stream::default()))
            },
        );
        assert_eq!(result.err().unwrap().to_string(), "已取消");
        assert_eq!(calls, 1);
        Ok(())
    }

    #[test]
    fn summary_rejection_is_specific() {
        assert!(rejects_summary(400, "Unknown parameter: reasoning.summary"));
        assert!(rejects_summary(
            422,
            r#"{"error":{"param":"reasoning.summary"}}"#
        ));
        assert!(!rejects_summary(
            400,
            "Unsupported parameter: reasoning.effort"
        ));
        assert!(!rejects_summary(403, "Permission denied"));
        assert!(!rejects_summary(500, "summary unsupported"));
    }

    #[test]
    fn only_responses() {
        for suffix in ["", "/", "/responses", "/chat/completions/"] {
            assert_eq!(
                endpoint(&format!("https://example.test/v1{suffix}")),
                "https://example.test/v1/responses"
            );
        }
    }

    #[test]
    fn json_usage_without_cache_details() -> Result<()> {
        let mut stream = Stream::default();
        let mut usages = vec![];
        let mut collect = |delta: Delta<'_>| {
            if let Delta::Usage(usage) = delta {
                usages.push(usage);
            }
        };
        stream.feed(
            br#"{"output":[{"type":"message"}],"usage":{"input_tokens":35,"output_tokens":12}}"#,
            &mut collect,
        )?;
        stream.finish(&mut collect)?;
        assert_eq!(
            usages,
            [Usage {
                total: 47,
                ..Usage::default()
            }]
        );
        Ok(())
    }

    #[test]
    fn fragmented_stream() -> Result<()> {
        let mut stream = Stream::default();
        let mut text = String::new();
        let data = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"你好\"}\r\n\r\n";
        for chunk in data.as_bytes().chunks(1) {
            stream.feed(chunk, &mut |d| match d {
                Delta::Answer(s) => text.push_str(s),
                _ => panic!(),
            })?;
        }
        assert_eq!(text, "你好");
        let completed = b"data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\"}]}}\n\n";
        for chunk in completed.chunks(1) {
            stream.feed(chunk, &mut |d| match d {
                Delta::Answer(s) => text.push_str(s),
                _ => panic!(),
            })?;
        }
        assert_eq!(stream.finish(&mut |_| {})?[0]["type"], "message");
        assert_eq!(text, "你好");
        Ok(())
    }

    #[test]
    fn rejects_incomplete() {
        for data in [
            "data: [DONE]\n\n",
            "data: {\"type\":\"response.incomplete\"}\n\n",
        ] {
            let mut stream = Stream::default();
            assert!(
                stream
                    .feed(data.as_bytes(), &mut |_| {})
                    .and_then(|_| stream.finish(&mut |_| {}))
                    .is_err()
            );
        }
    }
}
