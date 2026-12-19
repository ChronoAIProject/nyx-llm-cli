//! Antigravity speaks Gemini. NyxID platform models expose Chat Completions.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::Read;
use tiny_http::{Header, Request, Response};

const INPUT_LIMIT: usize = 1024 * 1024;
const OUTPUT_LIMIT: usize = 8 * INPUT_LIMIT;

fn normalize_schema(schema: &mut Value) {
    if let Some(Value::String(kind)) = schema.get_mut("type") {
        kind.make_ascii_lowercase();
    }
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for field in properties.values_mut() {
            normalize_schema(field);
        }
    }
    if let Some(items) = schema.get_mut("items") {
        normalize_schema(items);
    }
}

fn chat(body: &Value, model: &str) -> Result<Value> {
    let mut messages = Vec::new();
    if let Some(system) = body.get("systemInstruction") {
        let mut text = String::new();
        for part in system["parts"].as_array().context("system parts")? {
            text.push_str(part["text"].as_str().context("system text")?);
        }
        messages.push(json!({"role":"system","content":text}));
    }
    let mut pending = Vec::<(String, String)>::new();
    for turn in body["contents"].as_array().context("missing contents")? {
        let role = match turn["role"].as_str().unwrap_or("user") {
            "user" => "user",
            "model" => "assistant",
            _ => bail!("unsupported role"),
        };
        let mut text = String::new();
        let mut calls = Vec::new();
        for part in turn["parts"].as_array().context("missing parts")? {
            if let Some(value) = part["text"].as_str() {
                text.push_str(value);
            } else if let Some(call) = part.get("functionCall") {
                ensure!(role == "assistant");
                let name = call["name"].as_str().context("missing function")?;
                let id = call["id"].as_str().context("missing tool call id")?;
                pending.push((id.into(), name.into()));
                calls.push(json!({"id":id,"type":"function","function":{
                    "name":name,"arguments":call["args"].to_string()
                }}));
            } else if let Some(result) = part.get("functionResponse") {
                let index = pending
                    .iter()
                    .position(|(id, name)| {
                        result["name"] == *name && result["id"].as_str().is_none_or(|key| key == id)
                    })
                    .context("unmatched tool response")?;
                let (id, _) = pending.remove(index);
                messages.push(json!({"role":"tool","tool_call_id":id,
                    "content":result["response"].to_string()}));
            } else {
                bail!("unsupported part");
            }
        }
        if !text.is_empty() || !calls.is_empty() {
            let mut message = json!({"role":role,"content":text});
            if !calls.is_empty() {
                message["tool_calls"] = json!(calls);
            }
            messages.push(message);
        }
    }
    ensure!(pending.is_empty() && !messages.is_empty());
    let mut tools = Vec::new();
    for group in body.get("tools").map_or(Ok(&[][..]), |v| {
        v.as_array().map(Vec::as_slice).context("invalid tools")
    })? {
        for entry in group["functionDeclarations"]
            .as_array()
            .context("unsupported tool")?
        {
            let mut schema = entry
                .get("parametersJsonSchema")
                .or_else(|| entry.get("parameters"))
                .cloned()
                .unwrap_or_else(|| json!({"type":"object","properties":{}}));
            normalize_schema(&mut schema);
            tools.push(json!({"type":"function","function":{
                "name":entry["name"].as_str().context("missing function name")?,
                "description":entry["description"].as_str().unwrap_or_default(),
                "parameters":schema
            }}));
        }
    }
    let config = &body["generationConfig"];
    ensure!(config["candidateCount"].as_u64().unwrap_or(1) == 1);
    let max = config["maxOutputTokens"].as_u64().unwrap_or(8192);
    ensure!(max > 0);
    let mut request = json!({"model":model,"messages":messages,"max_tokens":max});
    if !tools.is_empty() {
        request["tools"] = json!(tools);
    }
    Ok(request)
}

fn gemini(reply: &Value, model: &str) -> Result<Value> {
    ensure!(reply["model"] == model);
    let choice = &reply["choices"][0];
    let message = &choice["message"];
    let mut parts = Vec::new();
    if let Some(text) = message["content"].as_str().filter(|s| !s.is_empty()) {
        parts.push(json!({"text":text}));
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        for call in calls {
            let function = &call["function"];
            let args: Value =
                serde_json::from_str(function["arguments"].as_str().context("arguments")?)?;
            ensure!(args.is_object());
            parts.push(json!({"functionCall":{
                "name":function["name"].as_str().context("name")?,
                "id":call["id"].as_str().context("id")?, "args":args
            }}));
        }
    }
    ensure!(!parts.is_empty());
    let reason = match choice["finish_reason"].as_str() {
        Some("stop" | "tool_calls") => "STOP",
        Some("length") => "MAX_TOKENS",
        _ => bail!("incomplete response"),
    };
    let usage = &reply["usage"];
    Ok(json!({"modelVersion":model.trim_start_matches("nyxid/"),
        "candidates":[{"index":0,"content":{"role":"model","parts":parts},"finishReason":reason}],
        "usageMetadata":{"promptTokenCount":usage["prompt_tokens"],
            "candidatesTokenCount":usage["completion_tokens"],"totalTokenCount":usage["total_tokens"]}}))
}

fn exchange(req: &mut Request, send: ureq::Request, model: &str) -> Result<Value, u16> {
    let read = |input: &mut dyn Read, limit: usize| {
        let mut buf = Vec::new();
        input.take(limit as u64 + 1).read_to_end(&mut buf).ok()?;
        if buf.len() > limit {
            return None;
        }
        serde_json::from_slice::<Value>(&buf).ok()
    };
    if req.body_length().is_some_and(|n| n > INPUT_LIMIT) {
        return Err(413);
    }
    let body = read(req.as_reader(), INPUT_LIMIT).ok_or(400u16)?;
    let chat = chat(&body, model).map_err(|_| 400u16)?;
    let response = match send.send_json(chat) {
        Ok(res) if res.status() == 200 => res,
        Err(ureq::Error::Status(code, _)) => return Err(code),
        _ => return Err(502),
    };
    let reply = read(&mut response.into_reader(), OUTPUT_LIMIT).ok_or(502u16)?;
    gemini(&reply, model).map_err(|_| 502)
}

pub fn forward(mut request: Request, send: ureq::Request, model: &str) {
    // Emit a complete Gemini event only after all tool arguments have been validated.
    let stream = request
        .url()
        .split('?')
        .next()
        .unwrap_or_default()
        .ends_with(":streamGenerateContent");
    let (status, content_type, body) = match exchange(&mut request, send, model) {
        Ok(value) if stream => (200, "text/event-stream", format!("data: {value}\n\n")),
        Ok(value) => (200, "application/json", value.to_string()),
        Err(code) => {
            let body = json!({"error":{"code":code,"message":format!("NyxID platform model request failed (HTTP {code})")}});
            (code, "application/json", body.to_string())
        }
    };
    let _ = request.respond(
        Response::from_string(body)
            .with_status_code(status)
            .with_header(Header::from_bytes("Content-Type", content_type).unwrap()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "nyxid/example";

    #[test]
    fn function_response_keeps_the_issued_call_id_and_arguments() -> Result<()> {
        let reply = json!({"model":MODEL,"choices":[{"finish_reason":"tool_calls",
            "message":{"tool_calls":[{"id":"call-A","type":"function",
                "function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}}]});
        let converted = gemini(&reply, MODEL)?;
        let body = json!({
            "systemInstruction":{"parts":[{"text":"system"}]},
            "contents":[
                {"role":"user","parts":[{"text":"go"}]},
                converted["candidates"][0]["content"],
                {"role":"user","parts":[{"functionResponse":{"name":"read","response":{"ok":true}}}]}
            ],
            "tools":[{"functionDeclarations":[{"name":"read","parameters":{
                "type":"OBJECT","properties":{"path":{"type":"STRING"}}}}]}],
            "generationConfig":{"maxOutputTokens":123}
        });
        let request = chat(&body, MODEL)?;
        assert_eq!(request["model"], MODEL);
        assert_eq!(request["max_tokens"], 123);
        assert_eq!(
            request["messages"][0],
            json!({"role":"system","content":"system"})
        );
        assert_eq!(
            request["messages"][2]["tool_calls"],
            reply["choices"][0]["message"]["tool_calls"]
        );
        assert_eq!(request["messages"][3]["tool_call_id"], "call-A");
        assert_eq!(
            request["tools"][0]["function"]["parameters"]["properties"]["path"]["type"],
            "string"
        );
        Ok(())
    }

    #[test]
    fn invalid_parts_and_wrong_model_fail_closed() {
        let mut body = json!({"contents":[{"parts":[{"text":"hello"},{"fileData":{}}]}]});
        assert!(chat(&body, MODEL).is_err());
        body["contents"][0]["parts"][1] =
            json!({"functionResponse":{"name":"unknown","response":{}}});
        assert!(chat(&body, MODEL).is_err());
        let reply = json!({"model":"nyxid/other","choices":[{"finish_reason":"stop","message":{"content":"ok"}}]});
        assert!(gemini(&reply, MODEL).is_err());
    }
}
