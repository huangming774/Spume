//! 生图上游。
//!
//! 配了 `CLOUDFLARE_AI_TOKEN` 时优先用 Cloudflare Workers AI。
//! 其次是 Agnes（`AGNES_API_KEY`），最后是百炼的通义万相多模态接口。
//! 三个都没配时，接口告诉前端生图还不能用。

use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use thiserror::Error;

use crate::config::Config;

const AGNES_FAILED: &str = "生图上游暂时失败了，请稍后再试。";
pub const PROMPT_REJECTED_MESSAGE: &str = "提示词被 Agnes 拒绝了，可能包含不适合的内容或过于接近敏感描述。请修改为更安全、更中性的说法后重试。";

/// Cloudflare Workers AI 当前默认生图模型（快且省免费 Neurons）。
pub const DEFAULT_CLOUDFLARE_MODEL: &str = "@cf/black-forest-labs/flux-1-schnell";

/// 已知被 Cloudflare 下线（HTTP 410 / code 5028）的旧模型。
/// 即使线上环境变量还没来得及改，也自动切到活跃模型。
const DEPRECATED_CLOUDFLARE_MODELS: &[&str] = &[
    "@cf/stabilityai/stable-diffusion-xl-base-1.0",
    "@cf/bytedance/stable-diffusion-xl-lightning",
    "@cf/lykon/dreamshaper-8-lcm",
];

/// 主模型失败或下线时的 Cloudflare 备选模型顺序。
const FALLBACK_CLOUDFLARE_MODELS: &[&str] = &[
    DEFAULT_CLOUDFLARE_MODEL,
    "@cf/leonardo/lucid-origin",
    "@cf/leonardo/phoenix-1.0",
];

/// 暴露给前端下拉框的生图模型选项。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ImageModelOption {
    pub id: String,
    pub label: String,
    pub provider: &'static str,
}

const CLOUDFLARE_CATALOG: &[(&str, &str)] = &[
    (DEFAULT_CLOUDFLARE_MODEL, "FLUX.1 Schnell（快·省额度）"),
    ("@cf/leonardo/lucid-origin", "Leonardo Lucid Origin"),
    ("@cf/leonardo/phoenix-1.0", "Leonardo Phoenix 1.0"),
];

/// 上游返回的一张图。
pub struct GeneratedImage {
    /// 临时下载地址。上游直接给图片字节时为空。
    pub url: String,
    /// 上游直接返回的图片字节。有值时不用再下载。
    pub bytes: Option<Vec<u8>>,
    /// 实际调用的模型名。
    pub model: String,
    /// 归一化后的尺寸，形如 `1024*1024`。
    pub size: String,
    /// 上游请求号。没有时为空。
    pub request_id: String,
    /// 像素宽。上游没给时为 0。
    pub width: i32,
    /// 像素高。上游没给时为 0。
    pub height: i32,
}

/// 生图没有得到可用图片。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImageGenError {
    /// 两个服务的密钥都是空的。
    #[error("生图还没有配置")]
    NotConfigured,
    /// Agnes 以内容策略拒绝了提示词。
    #[error("{PROMPT_REJECTED_MESSAGE}")]
    PromptRejected,
    /// 上游没有返回图片。具体原因只写进日志。
    #[error("{AGNES_FAILED}")]
    Provider,
    /// 所有已配置上游都失败，携带最后一个上游的原始状态/错误，供接口透传诊断。
    #[error("{AGNES_FAILED}")]
    ProviderDetail(String),
}

/// 只接受 Go 版开放的三种尺寸，其它值回到方图。
pub fn normalize_size(size: &str) -> &'static str {
    match size.trim() {
        "1024*1024" => "1024*1024",
        "1280*720" => "1280*720",
        "720*1280" => "720*1280",
        _ => "1024*1024",
    }
}

/// Go 的提示词归一化：去掉首尾空白，中间连续空白压成一个空格。
pub fn normalize_prompt(prompt: &str) -> String {
    prompt.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 至少一个生图上游已经配置。
pub fn configured(cfg: &Config) -> bool {
    cloudflare_ready(cfg) || !cfg.agnes_api_key.is_empty() || !cfg.dashscope_api_key.is_empty()
}

/// Cloudflare Workers AI 是否可用。
fn cloudflare_ready(cfg: &Config) -> bool {
    !cfg.cloudflare_ai_token.is_empty() && !cfg.cloudflare_account_id.is_empty()
}

/// 实际生效的 Cloudflare 模型：空值或已知下线模型自动回落到默认活跃模型。
pub fn effective_cloudflare_model(cfg: &Config) -> &str {
    let model = cfg.cloudflare_ai_model.trim();
    if model.is_empty()
        || DEPRECATED_CLOUDFLARE_MODELS
            .iter()
            .any(|deprecated| deprecated.eq_ignore_ascii_case(model))
    {
        DEFAULT_CLOUDFLARE_MODEL
    } else {
        model
    }
}

/// Cloudflare 尝试顺序：首选模型在前，随后依次回退备选活跃模型（去重）。
fn cloudflare_model_candidates(cfg: &Config) -> Vec<&str> {
    let primary = effective_cloudflare_model(cfg);
    let mut out = vec![primary];
    for fallback in FALLBACK_CLOUDFLARE_MODELS {
        if !out.iter().any(|item| item.eq_ignore_ascii_case(fallback)) {
            out.push(fallback);
        }
    }
    out
}

/// 配额接口展示的模型名。优先 Cloudflare，其次 Agnes，最后百炼。
pub fn public_model(cfg: &Config) -> &str {
    if cloudflare_ready(cfg) {
        effective_cloudflare_model(cfg)
    } else if !cfg.agnes_api_key.is_empty() || cfg.dashscope_api_key.is_empty() {
        &cfg.agnes_image_model
    } else {
        &cfg.dashscope_image_model
    }
}

/// 所有已配置且允许前端自由选择的生图模型列表。
pub fn available_models(cfg: &Config) -> Vec<ImageModelOption> {
    let mut out = Vec::new();
    let mut push_unique = |id: &str, label: String, provider: &'static str| {
        let id = id.trim();
        if id.is_empty() || out.iter().any(|item: &ImageModelOption| item.id == id) {
            return;
        }
        out.push(ImageModelOption {
            id: id.to_string(),
            label,
            provider,
        });
    };
    if cloudflare_ready(cfg) {
        let primary = effective_cloudflare_model(cfg);
        if !CLOUDFLARE_CATALOG
            .iter()
            .any(|(id, _)| id.eq_ignore_ascii_case(primary))
        {
            push_unique(primary, primary.to_string(), "cloudflare");
        }
        for (id, label) in CLOUDFLARE_CATALOG {
            push_unique(id, (*label).to_string(), "cloudflare");
        }
    }
    if !cfg.agnes_api_key.is_empty() {
        let id = cfg.agnes_image_model.trim();
        push_unique(id, format!("Agnes · {id}"), "agnes");
    }
    if !cfg.dashscope_api_key.is_empty() {
        let id = cfg.dashscope_image_model.trim();
        push_unique(id, format!("通义万相 · {id}"), "dashscope");
    }
    out
}

/// 校验前端指定的生图模型是否在白名单内。
pub fn is_allowed_model(cfg: &Config, requested: &str) -> bool {
    let requested = requested.trim();
    !requested.is_empty()
        && available_models(cfg)
            .iter()
            .any(|item| item.id == requested)
}

/// Agnes 的图片生成地址。基址已经带 `/v1` 时不再重复添加。
pub fn agnes_endpoint(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/images/generations")
    } else {
        format!("{base}/v1/images/generations")
    }
}

/// 百炼多模态生图地址。
pub fn dashscope_endpoint(base: &str) -> String {
    format!(
        "{}/services/aigc/multimodal-generation/generation",
        base.trim().trim_end_matches('/')
    )
}

/// 从 Agnes 的 `data[].url` 取出第一张图。
pub fn agnes_image_url(payload: &Value) -> Option<String> {
    payload
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().find_map(|row| {
                row.get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(str::to_string)
            })
        })
}

/// 百炼可能把图放在消息内容里，也可能放在旧的 `results` 数组里。
pub fn dashscope_image(payload: &Value) -> Option<GeneratedImage> {
    let url = choice_image(payload).or_else(|| result_image(payload))?;
    let width = payload
        .pointer("/usage/width")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let height = payload
        .pointer("/usage/height")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Some(GeneratedImage {
        url,
        bytes: None,
        model: String::new(),
        size: String::new(),
        request_id: payload
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        width: i32::try_from(width).unwrap_or(0),
        height: i32::try_from(height).unwrap_or(0),
    })
}

/// 支持按用户选择的模型生图；未指定或 `"auto"` 时走自动优先与降级链。
pub async fn generate_with_model(
    http: &reqwest::Client,
    cfg: &Config,
    prompt: &str,
    size: &str,
    requested_model: Option<&str>,
) -> Result<GeneratedImage, ImageGenError> {
    let chosen = requested_model
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"));
    let Some(model) = chosen else {
        return generate(http, cfg, prompt, size).await;
    };
    let size = normalize_size(size);
    let Some(option) = available_models(cfg)
        .into_iter()
        .find(|item| item.id == model)
    else {
        return Err(ImageGenError::ProviderDetail(format!(
            "unsupported model: {model}"
        )));
    };
    match option.provider {
        "cloudflare" => request_cloudflare_model(http, cfg, &option.id, prompt, size).await,
        "agnes" => request_agnes(http, cfg, prompt, size).await,
        _ => request_dashscope(http, cfg, prompt, size).await,
    }
}

/// 调用已配置的上游。Cloudflare 优先于 Agnes，Agnes 优先于百炼。
/// 某个上游临时失败（Provider）时自动降级到下一个已配置上游；
/// 提示词被内容策略拒绝（PromptRejected）不降级，直接返回让用户改词。
pub async fn generate(
    http: &reqwest::Client,
    cfg: &Config,
    prompt: &str,
    size: &str,
) -> Result<GeneratedImage, ImageGenError> {
    let size = normalize_size(size);
    let mut candidates: Vec<&str> = Vec::new();
    if cloudflare_ready(cfg) {
        candidates.push("cloudflare");
    }
    if !cfg.agnes_api_key.is_empty() {
        candidates.push("agnes");
    }
    if !cfg.dashscope_api_key.is_empty() {
        candidates.push("dashscope");
    }
    if candidates.is_empty() {
        return Err(ImageGenError::NotConfigured);
    }
    let mut last_detail = String::new();
    for provider in candidates {
        let result = match provider {
            "cloudflare" => request_cloudflare(http, cfg, prompt, size).await,
            "agnes" => request_agnes(http, cfg, prompt, size).await,
            _ => request_dashscope(http, cfg, prompt, size).await,
        };
        match result {
            Ok(image) => return Ok(image),
            Err(ImageGenError::PromptRejected) => return Err(ImageGenError::PromptRejected),
            Err(ImageGenError::ProviderDetail(detail)) => {
                tracing::warn!(provider, %detail, "image provider failed; trying next configured provider");
                last_detail = format!("{provider}: {detail}");
            }
            Err(error) => {
                tracing::warn!(provider, %error, "image provider failed; trying next configured provider");
                last_detail = format!("{provider}: {error}");
            }
        }
    }
    Err(ImageGenError::ProviderDetail(last_detail))
}

async fn request_agnes(
    http: &reqwest::Client,
    cfg: &Config,
    prompt: &str,
    size: &str,
) -> Result<GeneratedImage, ImageGenError> {
    let agnes_size = size.replace('*', "x");
    let payload = send(
        http,
        &agnes_endpoint(&cfg.agnes_base_url),
        &cfg.agnes_api_key,
        json!({
            "model": cfg.agnes_image_model,
            "prompt": prompt,
            "size": agnes_size,
            "extra_body": {"response_format": "url"}
        }),
    )
    .await?;
    if payload.status != 200 && prompt_rejected(payload.status, &payload.body) {
        return Err(ImageGenError::PromptRejected);
    }
    if !(200..300).contains(&payload.status) {
        log_provider("agnes", payload.status, &payload.body);
        return Err(ImageGenError::ProviderDetail(provider_detail(
            "agnes",
            payload.status,
            &payload.body,
        )));
    }
    let url = agnes_image_url(&payload.body).ok_or_else(|| {
        log_provider("agnes", payload.status, &payload.body);
        ImageGenError::ProviderDetail(provider_detail("agnes", payload.status, &payload.body))
    })?;
    Ok(GeneratedImage {
        url,
        bytes: None,
        model: cfg.agnes_image_model.clone(),
        size: size.to_string(),
        request_id: String::new(),
        width: 0,
        height: 0,
    })
}

async fn request_dashscope(
    http: &reqwest::Client,
    cfg: &Config,
    prompt: &str,
    size: &str,
) -> Result<GeneratedImage, ImageGenError> {
    let payload = send(
        http,
        &dashscope_endpoint(&cfg.dashscope_base_url),
        &cfg.dashscope_api_key,
        json!({
            "model": cfg.dashscope_image_model,
            "input": {
                "messages": [{
                    "role": "user",
                    "content": [{"text": prompt}]
                }]
            },
            "parameters": {
                "size": size,
                "n": 1,
                "prompt_extend": false,
                "watermark": false
            }
        }),
    )
    .await?;
    if !(200..300).contains(&payload.status) {
        log_provider("dashscope", payload.status, &payload.body);
        return Err(ImageGenError::ProviderDetail(provider_detail(
            "dashscope",
            payload.status,
            &payload.body,
        )));
    }
    let mut image = dashscope_image(&payload.body).ok_or_else(|| {
        log_provider("dashscope", payload.status, &payload.body);
        ImageGenError::ProviderDetail(provider_detail("dashscope", payload.status, &payload.body))
    })?;
    image.model = cfg.dashscope_image_model.clone();
    image.size = size.to_string();
    Ok(image)
}

/// Cloudflare Workers AI 的生图地址。
pub fn cloudflare_endpoint(account: &str, model: &str) -> String {
    format!(
        "https://api.cloudflare.com/client/v4/accounts/{}/ai/run/{}",
        account.trim(),
        model.trim().trim_start_matches('/')
    )
}

/// `1024*1024` 这种尺寸拆成宽高。坏值回到 1024。
pub fn size_pair(size: &str) -> (i32, i32) {
    let (width, height) = size.split_once('*').unwrap_or(("1024", "1024"));
    (
        width.trim().parse().unwrap_or(1024),
        height.trim().parse().unwrap_or(1024),
    )
}

/// Workers AI 的图有两种返回：`image/*` 响应体直接是图片字节（SDXL 等），
/// 或 JSON 里 `result/image` 放 base64（flux 等）。两种都收。
pub fn cloudflare_image(content_type: &str, body: &[u8]) -> Option<Vec<u8>> {
    let content_type = content_type.split(';').next().unwrap_or("").trim();
    if content_type.starts_with("image/") && !body.is_empty() {
        return Some(body.to_vec());
    }
    if content_type.contains("json") {
        let payload: Value = serde_json::from_slice(body).ok()?;
        let encoded = payload.pointer("/result/image").and_then(Value::as_str)?;
        return base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .ok()
            .filter(|raw| !raw.is_empty());
    }
    None
}

/// 宽高被模型 schema 拒绝（如 flux 只收 prompt）时，退回只传 prompt 重试。
fn schema_rejected(payload: &Value) -> bool {
    payload
        .get("errors")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter().any(|row| {
                row.get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|message| message.contains("not allowed"))
            })
        })
        .unwrap_or(false)
}

async fn request_cloudflare_model(
    http: &reqwest::Client,
    cfg: &Config,
    model: &str,
    prompt: &str,
    size: &str,
) -> Result<GeneratedImage, ImageGenError> {
    let (width, height) = size_pair(size);
    let url = cloudflare_endpoint(&cfg.cloudflare_account_id, model);
    // flux-1-schnell 只接收 prompt（传 width/height 会直接 400），省掉一次无效往返。
    let prompt_only = model.eq_ignore_ascii_case(DEFAULT_CLOUDFLARE_MODEL);
    let initial_body = if prompt_only {
        json!({"prompt": prompt})
    } else {
        json!({"prompt": prompt, "width": width, "height": height})
    };
    let mut raw = send_raw(http, &url, &cfg.cloudflare_ai_token, &initial_body).await?;
    if !prompt_only && schema_rejected(&raw.body) {
        raw = send_raw(
            http,
            &url,
            &cfg.cloudflare_ai_token,
            &json!({"prompt": prompt}),
        )
        .await?;
    }
    if !(200..300).contains(&raw.status) {
        log_provider("cloudflare", raw.status, &raw.body);
        return Err(ImageGenError::ProviderDetail(provider_detail(
            model,
            raw.status,
            &raw.body,
        )));
    }
    let bytes = cloudflare_image(&raw.content_type, &raw.bytes).ok_or_else(|| {
        log_provider("cloudflare", raw.status, &raw.body);
        ImageGenError::ProviderDetail(provider_detail(model, raw.status, &raw.body))
    })?;
    Ok(GeneratedImage {
        url: String::new(),
        bytes: Some(bytes),
        model: model.to_string(),
        size: size.to_string(),
        request_id: String::new(),
        width,
        height,
    })
}

async fn request_cloudflare(
    http: &reqwest::Client,
    cfg: &Config,
    prompt: &str,
    size: &str,
) -> Result<GeneratedImage, ImageGenError> {
    let mut last_error = ImageGenError::Provider;
    for model in cloudflare_model_candidates(cfg) {
        match request_cloudflare_model(http, cfg, model, prompt, size).await {
            Ok(image) => return Ok(image),
            Err(error) => {
                tracing::warn!(model, %error, "cloudflare image model failed; trying fallback model");
                last_error = error;
            }
        }
    }
    Err(last_error)
}

struct UpstreamBody {
    status: u16,
    body: Value,
}

async fn send(
    http: &reqwest::Client,
    url: &str,
    key: &str,
    body: Value,
) -> Result<UpstreamBody, ImageGenError> {
    let response = http
        .post(url)
        .timeout(std::time::Duration::from_secs(90))
        .bearer_auth(key)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            tracing::error!(%error, "image provider request failed");
            ImageGenError::ProviderDetail(format!("transport: {error}").chars().take(200).collect())
        })?;
    let status = response.status().as_u16();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    Ok(UpstreamBody { status, body })
}

/// Cloudflare 的响应可能是图片字节也可能是 JSON，不能复用 JSON 版 `send`。
struct UpstreamRaw {
    status: u16,
    content_type: String,
    bytes: Vec<u8>,
    body: Value,
}

async fn send_raw(
    http: &reqwest::Client,
    url: &str,
    key: &str,
    body: &Value,
) -> Result<UpstreamRaw, ImageGenError> {
    let response = http
        .post(url)
        .timeout(std::time::Duration::from_secs(120))
        .bearer_auth(key)
        .json(body)
        .send()
        .await
        .map_err(|error| {
            tracing::error!(%error, "image provider request failed");
            ImageGenError::ProviderDetail(format!("transport: {error}").chars().take(200).collect())
        })?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = response
        .bytes()
        .await
        .map(|item| item.to_vec())
        .unwrap_or_default();
    let parsed = if content_type.contains("json") {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(UpstreamRaw {
        status,
        content_type,
        bytes,
        body: parsed,
    })
}

fn prompt_rejected(status: u16, payload: &Value) -> bool {
    if status != 400 {
        return false;
    }
    let (code, message) = error_summary(payload);
    let code = code.to_ascii_lowercase();
    let message = message.to_ascii_lowercase();
    code.contains("policy") || code.contains("safety") || message.contains("content policy")
}

fn error_summary(payload: &Value) -> (String, String) {
    let first_cf_error = payload
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first());
    let error = payload.get("error").or(first_cf_error);
    let code = error
        .and_then(|value| json_text_or_int(value, &["code", "type", "error_code"]))
        .or_else(|| json_text_or_int(payload, &["code", "type", "error_code"]))
        .unwrap_or_default();
    let message = error
        .and_then(|value| match value {
            Value::String(text) => nonempty(text),
            _ => json_text(value, &["message", "msg", "detail", "error_description"]),
        })
        .or_else(|| json_text(payload, &["message", "msg", "detail", "error_description"]))
        .unwrap_or_default();
    (code, message)
}

fn json_text_or_int(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| match value.get(*key) {
        Some(Value::String(text)) => nonempty(text),
        Some(Value::Number(num)) => Some(num.to_string()),
        _ => None,
    })
}

fn json_text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str).and_then(nonempty))
}

fn nonempty(value: &str) -> Option<String> {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

fn choice_image(payload: &Value) -> Option<String> {
    payload
        .pointer("/output/choices")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|choice| {
            choice
                .pointer("/message/content")
                .and_then(Value::as_array)?
                .iter()
                .find_map(|item| {
                    item.get("image")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|url| !url.is_empty())
                        .map(str::to_string)
                })
        })
}

fn result_image(payload: &Value) -> Option<String> {
    payload
        .pointer("/output/results")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|item| {
            item.get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_string)
        })
}

fn log_provider(provider: &str, status: u16, payload: &Value) {
    let (code, message) = error_summary(payload);
    tracing::error!(provider, status, code = %code, message = %message, "image provider rejected the request");
}

/// 上游失败的原始摘要（状态 + 错误码/信息），截断到 200 字符供接口透传诊断。
fn provider_detail(provider: &str, status: u16, payload: &Value) -> String {
    let (code, message) = error_summary(payload);
    format!("{provider} HTTP {status} {code} {message}")
        .chars()
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn size_and_endpoints_follow_the_go_client() {
        assert_eq!(normalize_size("720*1280"), "720*1280");
        assert_eq!(normalize_size("999*999"), "1024*1024");
        assert_eq!(normalize_prompt("  一只  猫\n\t在睡觉  "), "一只 猫 在睡觉");
        assert_eq!(
            agnes_endpoint("https://apihub.agnes-ai.com"),
            "https://apihub.agnes-ai.com/v1/images/generations"
        );
        assert_eq!(
            agnes_endpoint("https://example.test/v1/"),
            "https://example.test/v1/images/generations"
        );
        assert_eq!(
            dashscope_endpoint("https://dashscope.aliyuncs.com/api/v1"),
            "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
        );
    }

    #[test]
    fn parsers_accept_agnes_and_both_dashscope_shapes() {
        let agnes = json!({"data": [{"url": " https://cdn.example/a.png "}]});
        assert_eq!(
            agnes_image_url(&agnes).as_deref(),
            Some("https://cdn.example/a.png")
        );
        let choices = json!({
            "request_id": "req-1",
            "output": {"choices": [{"message": {"content": [{"image": "https://cdn.example/b.png"}]}}]},
            "usage": {"width": 1280, "height": 720}
        });
        let image = dashscope_image(&choices).expect("choices");
        assert_eq!(image.url, "https://cdn.example/b.png");
        assert_eq!(image.request_id, "req-1");
        assert_eq!((image.width, image.height), (1280, 720));
        let results = json!({"output": {"results": [{"url": "https://cdn.example/c.png"}]}});
        assert_eq!(
            dashscope_image(&results).expect("results").url,
            "https://cdn.example/c.png"
        );
    }

    #[test]
    fn only_an_agnes_policy_rejection_is_a_prompt_error() {
        let payload = json!({"error": {"code": "content_policy_violation", "message": "blocked"}});
        assert!(prompt_rejected(400, &payload));
        assert!(!prompt_rejected(500, &payload));
        assert!(!prompt_rejected(
            400,
            &json!({"error": {"message": "busy"}})
        ));
    }

    #[test]
    fn model_name_prefers_agnes_when_that_key_exists() {
        let mut cfg = Config::for_test();
        assert!(!configured(&cfg));
        assert_eq!(public_model(&cfg), "agnes-image-2.1-flash");
        cfg.dashscope_api_key = "dash".into();
        assert_eq!(public_model(&cfg), "z-image-turbo");
        cfg.agnes_api_key = "agnes".into();
        assert_eq!(public_model(&cfg), "agnes-image-2.1-flash");
    }

    #[test]
    fn cloudflare_wins_over_agnes_when_configured() {
        let mut cfg = Config::for_test();
        cfg.agnes_api_key = "agnes".into();
        cfg.cloudflare_account_id = "account".into();
        cfg.cloudflare_ai_token = "token".into();
        assert!(configured(&cfg));
        assert_eq!(public_model(&cfg), cfg.cloudflare_ai_model);
    }

    #[test]
    fn cloudflare_size_and_response_parsing() {
        assert_eq!(size_pair("1280*720"), (1280, 720));
        assert_eq!(size_pair("坏值"), (1024, 1024));
        // image/* 响应体直接是图片字节（SDXL）。
        assert_eq!(
            cloudflare_image("image/png", b"\x89PNGdata").unwrap(),
            b"\x89PNGdata".to_vec()
        );
        // flux 的 JSON base64（解出来是 JPEG 也照收）。
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff");
        let payload = format!("{{\"result\":{{\"image\":\"{encoded}\"}}}}");
        assert_eq!(
            cloudflare_image("application/json", payload.as_bytes()).unwrap(),
            vec![0xff, 0xd8, 0xff]
        );
        assert!(cloudflare_image("application/json", b"{}").is_none());
        assert!(cloudflare_image("text/plain", b"hello").is_none());
    }

    #[test]
    fn schema_rejection_triggers_the_prompt_only_retry() {
        let rejected = json!({"errors":[{"message":"Additional properties '/width' not allowed","code":5006}]});
        assert!(schema_rejected(&rejected));
        assert!(!schema_rejected(&json!({"errors":[{"message":"busy"}]})));
    }

    #[test]
    fn deprecated_cloudflare_model_falls_back_to_active_default() {
        let mut cfg = Config::for_test();
        cfg.cloudflare_account_id = "account".into();
        cfg.cloudflare_ai_token = "token".into();
        cfg.cloudflare_ai_model = "@cf/stabilityai/stable-diffusion-xl-base-1.0".into();
        assert_eq!(public_model(&cfg), DEFAULT_CLOUDFLARE_MODEL);
        assert_eq!(
            cloudflare_model_candidates(&cfg),
            vec![
                DEFAULT_CLOUDFLARE_MODEL,
                "@cf/leonardo/lucid-origin",
                "@cf/leonardo/phoenix-1.0"
            ]
        );

        cfg.cloudflare_ai_model = "@cf/leonardo/lucid-origin".into();
        assert_eq!(public_model(&cfg), "@cf/leonardo/lucid-origin");
        assert_eq!(
            cloudflare_model_candidates(&cfg),
            vec![
                "@cf/leonardo/lucid-origin",
                DEFAULT_CLOUDFLARE_MODEL,
                "@cf/leonardo/phoenix-1.0"
            ]
        );
        assert!(is_allowed_model(&cfg, DEFAULT_CLOUDFLARE_MODEL));
        assert!(is_allowed_model(&cfg, "@cf/leonardo/phoenix-1.0"));
        assert!(!is_allowed_model(&cfg, "@cf/evil/not-allowed"));
    }

    #[test]
    fn error_summary_reads_cloudflare_errors_array() {
        let payload = json!({
            "errors": [{"message": "Model has been deprecated", "code": 5028}],
            "success": false
        });
        assert_eq!(
            error_summary(&payload),
            ("5028".into(), "Model has been deprecated".into())
        );
    }
}
