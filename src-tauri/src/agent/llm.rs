//! The OpenAI-compatible chat client (`/v1/chat/completions` with tool calling) behind a trait,
//! so every test can run on scripted answers instead of a real model.

use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use super::config::AgentConfig;
use super::endpoint::Endpoint;
use super::http;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The model's argument text exactly as sent. It may be broken JSON: the tool layer decides.
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    System(String),
    User(String),
    Assistant { content: Option<String>, tool_calls: Vec<ToolCall> },
    Tool { call_id: String, content: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Msg>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatReply {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

pub trait LlmClient {
    fn chat(&self, req: &ChatRequest) -> Result<ChatReply, String>;
}

fn message_json(m: &Msg) -> Value {
    match m {
        Msg::System(t) => json!({"role": "system", "content": t}),
        Msg::User(t) => json!({"role": "user", "content": t}),
        Msg::Assistant { content, tool_calls } => {
            let mut v = json!({"role": "assistant", "content": content.as_deref().unwrap_or("")}); // never null: Ollama answers HTTP 400 to it
            if !tool_calls.is_empty() {
                v["tool_calls"] = tool_calls
                    .iter()
                    .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments}}))
                    .collect();
            }
            v
        }
        Msg::Tool { call_id, content } => json!({"role": "tool", "tool_call_id": call_id, "content": content}),
    }
}

/// The JSON body of one `/chat/completions` request.
pub fn request_body(model: &str, req: &ChatRequest) -> Value {
    let mut body = json!({
        "model": model,
        "messages": req.messages.iter().map(message_json).collect::<Vec<_>>(),
        "temperature": 0.2,
        "stream": false,
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
            .collect();
        body["tool_choice"] = json!("auto");
    }
    body
}

/// Reads the first choice of an answer. Small models are sloppy, so this is lenient where that is
/// harmless: object-valued arguments become text, a missing call id is made up.
pub fn parse_reply(body: &[u8]) -> Result<ChatReply, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the model server did not answer with JSON: {e}"))?;
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(Value::as_str).or_else(|| err.as_str()).unwrap_or("unknown error");
        return Err(format!("the model server reported an error: {}", clip(msg, 300)));
    }
    let msg = v.pointer("/choices/0/message").ok_or("the answer has no choices")?;
    let content = msg.get("content").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let mut tool_calls = Vec::new();
    for (i, c) in msg.get("tool_calls").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let f = c.get("function").unwrap_or(c);
        let Some(name) = f.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) else { continue };
        let arguments = match f.get("arguments") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let id = c.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| format!("call_{i}"));
        tool_calls.push(ToolCall { id, name: name.to_string(), arguments });
    }
    Ok(ChatReply { content, tool_calls })
}

pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

/// The real client. It cannot be built for an address the configuration does not allow.
pub struct OpenAiClient {
    cfg: AgentConfig,
    ep: Endpoint,
}

impl OpenAiClient {
    pub fn new(cfg: &AgentConfig) -> Result<Self, String> {
        let ep = cfg.validate()?;
        Ok(Self { cfg: cfg.clone(), ep })
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        match self.cfg.api_key.as_deref().filter(|k| !k.is_empty()) {
            Some(k) => vec![("Authorization", format!("Bearer {k}"))],
            None => Vec::new(),
        }
    }

    fn send(&self, method: &str, suffix: &str, body: Option<&[u8]>) -> Result<http::Response, String> {
        let owned = self.headers();
        let extra: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
        http::request(&self.ep, method, suffix, &extra, body, Duration::from_secs(self.cfg.timeout_secs))
    }

    /// `GET /models`: the names the server offers.
    pub fn list_models(&self) -> Result<Vec<String>, String> {
        let r = self.send("GET", "/models", None)?;
        if r.status != 200 {
            return Err(status_error(&r));
        }
        parse_models(&r.body)
    }
}

fn status_error(r: &http::Response) -> String {
    let detail = serde_json::from_slice::<Value>(&r.body)
        .ok()
        .and_then(|v| v.pointer("/error/message").or_else(|| v.get("error")).and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| clip(String::from_utf8_lossy(&r.body).trim(), 200));
    match r.status {
        401 | 403 => format!("the model server refused the request (HTTP {}); check the API key", r.status),
        404 => format!("the model server has no such endpoint or model (HTTP 404) {}", clip(&detail, 200)),
        s => format!("the model server answered HTTP {s}: {detail}"),
    }
}

/// Both `{"data":[{"id":..}]}` (OpenAI, LM Studio, llama.cpp) and `{"models":[{"name":..}]}` (Ollama native).
pub fn parse_models(body: &[u8]) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the model list is not JSON: {e}"))?;
    let list = v.get("data").or_else(|| v.get("models")).and_then(Value::as_array).ok_or("the model list has an unexpected shape")?;
    Ok(list
        .iter()
        .filter_map(|m| m.get("id").or_else(|| m.get("name")).and_then(Value::as_str).map(String::from))
        .collect())
}

impl LlmClient for OpenAiClient {
    fn chat(&self, req: &ChatRequest) -> Result<ChatReply, String> {
        if self.cfg.model.is_empty() {
            return Err("No model is set. Choose one in the agent settings".into());
        }
        let body = serde_json::to_vec(&request_body(&self.cfg.model, req)).map_err(|e| e.to_string())?;
        let r = self.send("POST", "/chat/completions", Some(&body))?;
        if r.status != 200 {
            return Err(status_error(&r));
        }
        parse_reply(&r.body)
    }
}

#[cfg(test)]
pub mod mock {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    /// Plays back scripted answers and records what it was asked. When the script runs out it
    /// keeps repeating `repeat` (to model a model that never stops calling tools).
    pub struct MockLlm {
        script: RefCell<VecDeque<Result<ChatReply, String>>>,
        repeat: Option<ChatReply>,
        pub seen: RefCell<Vec<ChatRequest>>,
    }

    impl MockLlm {
        pub fn new(script: Vec<ChatReply>) -> Self {
            Self { script: RefCell::new(script.into_iter().map(Ok).collect()), repeat: None, seen: RefCell::default() }
        }
        pub fn failing(msg: &str) -> Self {
            Self { script: RefCell::new(VecDeque::from([Err(msg.to_string())])), repeat: None, seen: RefCell::default() }
        }
        pub fn endless(call: ChatReply) -> Self {
            Self { script: RefCell::default(), repeat: Some(call), seen: RefCell::default() }
        }
        pub fn calls(&self) -> usize {
            self.seen.borrow().len()
        }
        /// The `Tool` message contents sent back to the model, in order.
        pub fn tool_results(&self) -> Vec<String> {
            self.seen
                .borrow()
                .last()
                .map(|r| r.messages.iter().filter_map(|m| if let Msg::Tool { content, .. } = m { Some(content.clone()) } else { None }).collect())
                .unwrap_or_default()
        }
    }

    impl LlmClient for MockLlm {
        fn chat(&self, req: &ChatRequest) -> Result<ChatReply, String> {
            self.seen.borrow_mut().push(req.clone());
            match self.script.borrow_mut().pop_front() {
                Some(r) => r,
                None => self.repeat.clone().ok_or_else(|| "the mock ran out of answers".to_string()),
            }
        }
    }

    pub fn call(name: &str, args: &str) -> ToolCall {
        ToolCall { id: format!("id_{name}"), name: name.into(), arguments: args.into() }
    }
    pub fn calls(cs: Vec<ToolCall>) -> ChatReply {
        ChatReply { content: None, tool_calls: cs }
    }
    pub fn say(text: &str) -> ChatReply {
        ChatReply { content: Some(text.into()), tool_calls: vec![] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_body_follows_the_openai_shape_with_tools() {
        let req = ChatRequest {
            messages: vec![
                Msg::System("sys".into()),
                Msg::User("hi".into()),
                Msg::Assistant { content: None, tool_calls: vec![ToolCall { id: "c1".into(), name: "scan_summary".into(), arguments: "{}".into() }] },
                Msg::Tool { call_id: "c1".into(), content: "{\"apps\":[]}".into() },
            ],
            tools: vec![ToolSpec { name: "scan_summary", description: "d", parameters: json!({"type": "object", "properties": {}}) }],
        };
        let b = request_body("qwen", &req);
        assert_eq!((b["model"].as_str(), b["stream"].as_bool(), b["tool_choice"].as_str()), (Some("qwen"), Some(false), Some("auto")));
        assert_eq!(b["messages"][2]["content"], "", "a tool-call-only assistant message sends an empty string, not null");
        assert_eq!(b["messages"][2]["tool_calls"][0]["function"]["name"], "scan_summary");
        assert_eq!(b["messages"][2]["tool_calls"][0]["type"], "function");
        assert_eq!((b["messages"][3]["role"].as_str(), b["messages"][3]["tool_call_id"].as_str()), (Some("tool"), Some("c1")));
        assert_eq!(b["tools"][0]["function"]["parameters"]["type"], "object");
        // No tools: no tool_choice either.
        let plain = request_body("m", &ChatRequest { messages: vec![Msg::User("x".into())], tools: vec![] });
        assert!(plain.get("tools").is_none() && plain.get("tool_choice").is_none());
    }

    #[test]
    fn replies_with_text_tool_calls_and_sloppy_arguments_are_read() {
        let text = parse_reply(br#"{"choices":[{"message":{"role":"assistant","content":"  done  "}}]}"#).unwrap();
        assert_eq!((text.content.as_deref(), text.tool_calls.len()), (Some("done"), 0));

        let calls = parse_reply(
            br#"{"choices":[{"message":{"content":null,"tool_calls":[
                {"id":"a","type":"function","function":{"name":"scan_summary","arguments":"{\"limit\":5}"}},
                {"function":{"name":"check_path_safety","arguments":{"path":"/etc/fstab"}}},
                {"id":"","function":{"name":"get_restore_failures"}},
                {"function":{"name":""}}]}}]}"#,
        )
        .unwrap();
        assert_eq!(calls.content, None);
        assert_eq!(calls.tool_calls.len(), 3, "the nameless call is dropped");
        assert_eq!((calls.tool_calls[0].id.as_str(), calls.tool_calls[0].arguments.as_str()), ("a", r#"{"limit":5}"#));
        assert_eq!((calls.tool_calls[1].id.as_str(), calls.tool_calls[1].arguments.as_str()), ("call_1", r#"{"path":"/etc/fstab"}"#));
        assert_eq!((calls.tool_calls[2].id.as_str(), calls.tool_calls[2].arguments.as_str()), ("call_2", ""));
    }

    #[test]
    fn server_errors_and_junk_become_clear_messages() {
        assert!(parse_reply(b"<html>").unwrap_err().contains("did not answer with JSON"));
        assert!(parse_reply(br#"{"error":{"message":"model 'x' not found"}}"#).unwrap_err().contains("not found"));
        assert!(parse_reply(br#"{"choices":[]}"#).unwrap_err().contains("no choices"));
        let r = http::Response { status: 401, body: br#"{"error":{"message":"bad key"}}"#.to_vec() };
        assert!(status_error(&r).contains("API key"));
        let r = http::Response { status: 404, body: br#"{"error":{"message":"model not found"}}"#.to_vec() };
        assert!(status_error(&r).contains("model not found"));
        assert!(status_error(&http::Response { status: 500, body: b"boom".to_vec() }).contains("HTTP 500: boom"));
    }

    #[test]
    fn the_model_list_is_read_from_openai_and_ollama_shapes() {
        assert_eq!(parse_models(br#"{"data":[{"id":"a"},{"id":"b"}]}"#).unwrap(), ["a", "b"]);
        assert_eq!(parse_models(br#"{"models":[{"name":"llama3:8b"}]}"#).unwrap(), ["llama3:8b"]);
        assert!(parse_models(br#"{"x":1}"#).is_err());
    }

    #[test]
    fn the_real_client_cannot_be_built_for_a_remote_address() {
        let remote = AgentConfig { base_url: "http://203.0.113.5:11434/v1".into(), ..Default::default() };
        assert!(OpenAiClient::new(&remote).is_err());
        assert!(OpenAiClient::new(&AgentConfig::default()).is_ok());
        // No model chosen: a clear message before any connection is attempted.
        let err = OpenAiClient::new(&AgentConfig::default()).unwrap().chat(&ChatRequest { messages: vec![], tools: vec![] }).unwrap_err();
        assert!(err.contains("No model"));
    }

    #[test]
    fn clip_cuts_on_characters_not_bytes() {
        assert_eq!(clip("abc", 5), "abc");
        assert_eq!(clip("ççççç", 2), "çç…");
    }
}
