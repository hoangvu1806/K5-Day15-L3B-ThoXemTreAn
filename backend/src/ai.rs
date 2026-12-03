use crate::domain::*;
use adk_core::{
    Content as AdkContent, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, UsageMetadata,
};
use adk_rust::prelude::LlmAgentBuilder;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use anyhow::{Context, Result};
use futures::StreamExt;
use litellm_rust::{ChatRequest, ChatResponse, LiteLLM, ProviderConfig, ProviderKind};
use serde_json::{Value as V, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub struct Usage {
    calls: AtomicU64,
    tools: AtomicU64,
    input: AtomicU64,
    output: AtomicU64,
}
impl Usage {
    pub fn json(&self) -> V {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        json!({"model_calls":get(&self.calls),"tool_calls":get(&self.tools),"tokens_in":get(&self.input),"tokens_out":get(&self.output)})
    }
}

pub struct Gateway {
    pub name: String,
    pub key: String,
    client: Option<LiteLLM>,
    timeout: Duration,
    temperature: f32,
}
impl Gateway {
    pub fn new() -> Result<Self> {
        let provider = env("MODEL_PROVIDER", "fake").to_lowercase();
        anyhow::ensure!(
            matches!(provider.as_str(), "fake" | "openrouter"),
            "MODEL_PROVIDER phải là fake hoặc openrouter"
        );
        let name = if provider == "fake" {
            "fake".into()
        } else {
            env("MODEL_NAME", "")
                .trim_start_matches("openrouter/")
                .to_owned()
        };
        let key = env("API_KEY", &env("OPENROUTER_API_KEY", ""));
        let client = if provider == "fake" {
            None
        } else {
            anyhow::ensure!(
                !key.is_empty() && !name.is_empty(),
                "Thiếu MODEL_NAME hoặc API_KEY"
            );
            Some(
                LiteLLM::new()?.with_provider(
                    "openrouter",
                    ProviderConfig::default()
                        .with_kind(ProviderKind::OpenAICompatible)
                        .with_base_url(env(
                            "GROWSAFE_MODEL_BASE_URL",
                            "https://openrouter.ai/api/v1",
                        ))
                        .with_api_key(&key),
                ),
            )
        };
        Ok(Self {
            name,
            key,
            client,
            timeout: Duration::from_secs(env("MODEL_TIMEOUT", "20").parse()?),
            temperature: env("MODEL_TEMPERATURE", "0.3").parse()?,
        })
    }
    pub fn fake(&self) -> bool {
        self.client.is_none()
    }
    async fn complete(&self, mut request: ChatRequest, usage: &Usage) -> Result<ChatResponse> {
        let client = self.client.as_ref().context("model fake")?;
        request.temperature.get_or_insert(self.temperature);
        usage.calls.fetch_add(1, Ordering::Relaxed);
        let response = tokio::time::timeout(self.timeout, client.completion(request)).await??;
        usage
            .input
            .fetch_add(response.usage.prompt_tokens.unwrap_or(0), Ordering::Relaxed);
        usage.output.fetch_add(
            response.usage.completion_tokens.unwrap_or(0),
            Ordering::Relaxed,
        );
        Ok(response)
    }
    pub async fn role(&self, policy: &str, text: &str, usage: &Usage) -> Option<String> {
        let req = ChatRequest::new(format!("openrouter/{}", self.name))
            .message("system", s(&POLICY[policy]))
            .message("user", text);
        match self.complete(req, usage).await {
            Ok(response) => Some(response.content),
            Err(_) => {
                if !self.fake() {
                    tracing::warn!(role = policy, "model unavailable");
                }
                None
            }
        }
    }
}

struct AdkModel {
    gateway: Arc<Gateway>,
    usage: Arc<Usage>,
    remaining: AtomicU64,
}
#[async_trait::async_trait]
impl Llm for AdkModel {
    fn name(&self) -> &str {
        &self.gateway.name
    }
    async fn generate_content(
        &self,
        req: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .map_err(|_| adk_core::AdkError::model("Agent exceeded model call limit"))?;
        let mut request = ChatRequest::new(format!("openrouter/{}", self.gateway.name));
        for content in req.contents {
            let role = if content.role == "model" {
                "assistant"
            } else {
                content.role.as_str()
            };
            let mut text = Vec::new();
            let mut calls = Vec::new();
            let mut replies = Vec::new();
            for part in content.parts {
                match part {
                    Part::Text { text: t } => text.push(t),
                    Part::FunctionCall { name, args, id, .. } => calls.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})),
                    Part::FunctionResponse { function_response, id, .. } => replies.push(json!({"role":"tool","content":function_response.response.to_string(),"tool_call_id":id})),
                    _ => {}
                }
            }
            let mut messages = Vec::new();
            if !text.is_empty() || !calls.is_empty() {
                let mut message = json!({"role":role,"content":text.join("\n")});
                if !calls.is_empty() {
                    message["tool_calls"] = json!(calls);
                }
                messages.push(message);
            }
            messages.extend(replies);
            for m in messages {
                request.messages.push(
                    serde_json::from_value(m)
                        .map_err(|_| adk_core::AdkError::model("Invalid chat message"))?,
                );
            }
        }
        let tools: Vec<_> = req.tools.iter().map(|(name, schema)| json!({
            "type":"function","function":{"name":name,"description":schema["description"],
            "parameters":schema.get("parameters").cloned().unwrap_or_else(||json!({"type":"object","properties":{}}))}
        })).collect();
        if !tools.is_empty() {
            request.tools = Some(json!(tools));
        }
        let response = self
            .gateway
            .complete(request, &self.usage)
            .await
            .map_err(|_| adk_core::AdkError::model("Model gateway unavailable"))?;
        let mut content = AdkContent::new("model");
        if !response.content.is_empty() {
            content = content.with_text(response.content);
        }
        for call in response.tool_calls.as_ref().map(a).unwrap_or_default() {
            let args = serde_json::from_str(s(&call["function"]["arguments"]))
                .map_err(|_| adk_core::AdkError::model("Invalid tool arguments"))?;
            content.parts.push(Part::FunctionCall {
                name: s(&call["function"]["name"]).into(),
                args,
                id: call["id"].as_str().map(str::to_owned),
                thought_signature: None,
            });
        }
        let count = |v: Option<u64>| v.unwrap_or(0).min(i32::MAX as u64) as i32;
        let output = LlmResponse {
            content: Some(content),
            turn_complete: true,
            model: Some(self.gateway.name.clone()),
            usage_metadata: Some(UsageMetadata {
                prompt_token_count: count(response.usage.prompt_tokens),
                candidates_token_count: count(response.usage.completion_tokens),
                total_token_count: count(response.usage.total_tokens),
                ..Default::default()
            }),
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(output)])))
    }
}

pub fn parse_json(text: &str) -> Option<V> {
    serde_json::from_str(text.get(text.find('{')?..=text.rfind('}')?)?).ok()
}
pub async fn judge(
    model: &Gateway,
    age: &str,
    situation: &str,
    actions: &[V],
    text: &str,
    usage: &Usage,
) -> V {
    let fallback = keyword_judge(actions, text);
    if model.fake() {
        return fallback;
    }
    let input = format!(
        "Nhóm tuổi: {age}\nTình huống: {situation}\nHành động: {}\nLời của trẻ: {text}",
        json!(actions)
    );
    let Some(mut result) = model
        .role("agent.JUDGE", &input, usage)
        .await
        .and_then(|raw| parse_json(&raw))
    else {
        return fallback;
    };
    let verdict = s(&result["ket_luan"]);
    if POLICY["agent.VERDICT_TEXT"][verdict].is_null()
        || !result["da_lam"].is_array()
        || !result["con_thieu"].is_array()
    {
        return fallback;
    }
    let done: Vec<_> = actions
        .iter()
        .map(|a| &a["code"])
        .filter(|code| a(&result["da_lam"]).contains(code))
        .cloned()
        .collect();
    let missed: Vec<_> = actions
        .iter()
        .map(|a| &a["code"])
        .filter(|code| {
            !done.contains(code) && (verdict != "dat" || a(&result["con_thieu"]).contains(code))
        })
        .cloned()
        .collect();
    result["da_lam"] = json!(done);
    result["con_thieu"] = json!(missed);
    result
}
pub async fn narrate(
    gateway: Arc<Gateway>,
    usage: Arc<Usage>,
    rules: V,
    input: &str,
) -> Result<String> {
    let budget = gateway.timeout * 2;
    let tool_usage = usage.clone();
    let tool = adk_tool::FunctionTool::new(
        "search_safety_guideline",
        "Lấy quy tắc đã duyệt cho tình huống hiện tại",
        move |_, _| {
            let rules = rules.clone();
            let usage = tool_usage.clone();
            async move {
                usage.tools.fetch_add(1, Ordering::Relaxed);
                Ok(rules)
            }
        },
    );
    let agent = LlmAgentBuilder::new("tin")
        .instruction(s(&POLICY["agent.SYSTEM"]))
        .model(Arc::new(AdkModel {
            gateway,
            usage,
            remaining: AtomicU64::new(6),
        }))
        .tool(Arc::new(tool))
        .build()?;
    let sessions = Arc::new(InMemorySessionService::new());
    let sid = id();
    sessions
        .create(CreateRequest {
            app_name: "growsafe".into(),
            user_id: "player".into(),
            session_id: Some(sid.clone()),
            state: Default::default(),
        })
        .await?;
    let runner = adk_runner::RunnerConfigBuilder::new()
        .app_name("growsafe")
        .agent(Arc::new(agent))
        .session_service(sessions)
        .build()?;
    tokio::time::timeout(budget, async {
        let mut events = runner
            .run(
                "player".try_into()?,
                sid.as_str().try_into()?,
                AdkContent::new("user").with_text(input),
            )
            .await?;
        let mut output = String::new();
        while let Some(event) = events.next().await {
            let event = event?;
            if event.is_final_response() {
                if let Some(content) = event.llm_response.content {
                    output = content
                        .parts
                        .into_iter()
                        .filter_map(|p| match p {
                            Part::Text { text } => Some(text),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                }
            }
        }
        Ok(output)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};

    #[tokio::test]
    async fn adk_litellm_roundtrip_preserves_tools_usage_and_public_text() {
        async fn completion(Json(request): Json<V>) -> Json<V> {
            assert_eq!(request["model"], "openai/test");
            assert_eq!(
                request["tools"][0]["function"]["name"],
                "search_safety_guideline"
            );
            let answer = if let Some(message) =
                a(&request["messages"]).iter().find(|m| m["role"] == "tool")
            {
                assert_eq!(message["tool_call_id"], "call_rules");
                assert!(s(&message["content"]).contains("R01"));
                json!({"role":"assistant","content":"Tớ nghe cậu rồi.","reasoning":"private reasoning"})
            } else {
                json!({"role":"assistant","content":null,"tool_calls":[{"id":"call_rules","type":"function",
                    "function":{"name":"search_safety_guideline","arguments":"{}"}}]})
            };
            let finish = if answer.get("tool_calls").is_some() {
                "tool_calls"
            } else {
                "stop"
            };
            Json(
                json!({"id":"mock","object":"chat.completion","model":"openai/test",
                "choices":[{"index":0,"message":answer,"finish_reason":finish}],
                "usage":{"prompt_tokens":11,"completion_tokens":5,"total_tokens":16}}),
            )
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mock = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/chat/completions", post(completion)),
            )
            .await
            .unwrap();
        });
        let client = LiteLLM::new().unwrap().with_provider(
            "openrouter",
            ProviderConfig::default()
                .with_kind(ProviderKind::OpenAICompatible)
                .with_base_url(url)
                .with_api_key("test"),
        );
        let model = Arc::new(Gateway {
            name: "openai/test".into(),
            key: "test".into(),
            client: Some(client),
            timeout: Duration::from_secs(5),
            temperature: 0.0,
        });
        let usage = Arc::new(Usage::default());
        let output = narrate(
            model,
            usage.clone(),
            json!([{"code":"R01"}]),
            "Tra quy tắc giúp tớ.",
        )
        .await
        .unwrap();
        mock.abort();
        assert_eq!(output, "Tớ nghe cậu rồi.");
        assert_eq!(
            usage.json(),
            json!({"model_calls":2,"tool_calls":1,"tokens_in":22,"tokens_out":10})
        );
    }
}
