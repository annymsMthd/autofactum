//! One-shot, worker-only OpenAI-compatible artifact transport.
use reqwest::{Client, StatusCode, Url, header::HeaderValue};
use serde::{Deserialize, de};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::PathBuf, time::Duration};
use thiserror::Error;

pub const MAX_REQUEST_BYTES: usize = 128 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_CREDENTIAL_BYTES: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(60);

pub struct LiteLlmProducer {
    client: Client,
    endpoint: Url,
    alias: String,
    credential: PathBuf,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LiteLlmError {
    #[error("LiteLLM producer configuration rejected")]
    Configuration,
    #[error("LiteLLM producer credential unavailable")]
    Credential,
    #[error("LiteLLM producer request rejected locally")]
    Request,
    #[error("LiteLLM producer transport failed (not retried)")]
    Transport,
    #[error("LiteLLM producer HTTP response rejected")]
    HttpStatus,
    #[error("LiteLLM producer response exceeded its limit")]
    ResponseLimit,
    #[error("LiteLLM producer completion envelope rejected: {0}")]
    InvalidCompletion(#[from] CompletionRejection),
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum CompletionRejection {
    #[error("json_syntax")]
    JsonSyntax,
    #[error("envelope_schema")]
    EnvelopeSchema,
    #[error("envelope_unknown_field")]
    EnvelopeUnknownField,
    #[error("usage_unknown_field")]
    UsageUnknownField,
    #[error("usage_rejected_cost")]
    UsageRejectedCost,
    #[error("usage_rejected_server_tool_use")]
    UsageRejectedServerToolUse,
    #[error("usage_rejected_cache_creation_input_tokens")]
    UsageRejectedCacheCreationInputTokens,
    #[error("usage_rejected_cache_read_input_tokens")]
    UsageRejectedCacheReadInputTokens,
    #[error("usage_rejected_cache_creation")]
    UsageRejectedCacheCreation,
    #[error("usage_rejected_cache_write_tokens")]
    UsageRejectedCacheWriteTokens,
    #[error("usage_rejected_cache_creation_tokens")]
    UsageRejectedCacheCreationTokens,
    #[error("usage_rejected_cached_tokens")]
    UsageRejectedCachedTokens,
    #[error("usage_rejected_prompt_cache_hit_tokens")]
    UsageRejectedPromptCacheHitTokens,
    #[error("usage_rejected_prompt_cache_miss_tokens")]
    UsageRejectedPromptCacheMissTokens,
    #[error("usage_rejected_server_side_tool_usage_details")]
    UsageRejectedServerSideToolUsageDetails,
    #[error("usage_rejected_tool_usage")]
    UsageRejectedToolUsage,
    #[error("usage_rejected_cost_details")]
    UsageRejectedCostDetails,
    #[error("usage_rejected_input_tokens_cost")]
    UsageRejectedInputTokensCost,
    #[error("usage_rejected_output_tokens_cost")]
    UsageRejectedOutputTokensCost,
    #[error("prompt_details_unknown_field")]
    PromptDetailsUnknownField,
    #[error("prompt_details_rejected_cache_creation_token_details")]
    PromptCacheCreationTokenDetails,
    #[error("prompt_details_rejected_character_count")]
    PromptCharacterCount,
    #[error("prompt_details_rejected_query_count")]
    PromptQueryCount,
    #[error("prompt_details_rejected_video_length_seconds")]
    PromptVideoLengthSeconds,
    #[error("prompt_details_rejected_image_count")]
    PromptImageCount,
    #[error("prompt_details_rejected_audio_length_seconds")]
    PromptAudioLengthSeconds,
    #[error("prompt_details_rejected_cached_tokens_details")]
    PromptCachedTokensDetails,
    #[error("prompt_details_rejected_tool_use_tokens")]
    PromptToolUseTokens,
    #[error("prompt_details_rejected_cache_type")]
    PromptCacheType,
    #[error("completion_details_unknown_field")]
    CompletionDetailsUnknownField,
    #[error("tool_usage_unknown_field")]
    ToolUsageUnknownField,
    #[error("web_search_unknown_field")]
    WebSearchUnknownField,
    #[error("image_gen_unknown_field")]
    ImageGenUnknownField,
    #[error("image_input_details_unknown_field")]
    ImageInputDetailsUnknownField,
    #[error("image_output_details_unknown_field")]
    ImageOutputDetailsUnknownField,
    #[error("image_settings_unknown_field")]
    ImageSettingsUnknownField,
    #[error("access_programs_unknown_field")]
    AccessProgramsUnknownField,
    #[error("envelope_duplicate_field")]
    EnvelopeDuplicateField,
    #[error("envelope_metadata_type")]
    EnvelopeMetadataType,
    #[error("choices_schema")]
    ChoicesSchema,
    #[error("choice_count")]
    ChoiceCount,
    #[error("choice_schema")]
    ChoiceSchema,
    #[error("choice_unknown_field")]
    ChoiceUnknownField,
    #[error("choice_duplicate_field")]
    ChoiceDuplicateField,
    #[error("choice_index")]
    ChoiceIndex,
    #[error("finish_type")]
    FinishType,
    #[error("finish_null")]
    FinishNull,
    #[error("finish_reason")]
    FinishReason,
    #[error("logprobs_non_null")]
    LogprobsNonNull,
    #[error("message_schema")]
    MessageSchema,
    #[error("message_unknown_field")]
    MessageUnknownField,
    #[error("message_duplicate_field")]
    MessageDuplicateField,
    #[error("message_role")]
    MessageRole,
    #[error("content_type")]
    ContentType,
    #[error("content_missing")]
    ContentMissing,
    #[error("content_blank")]
    ContentBlank,
    #[error("tool_calls_non_null")]
    ToolCallsNonNull,
    #[error("function_call_non_null")]
    FunctionCallNonNull,
    #[error("audio_non_null")]
    AudioNonNull,
    #[error("refusal_non_null")]
    RefusalNonNull,
    #[error("reasoning_non_null")]
    ReasoningNonNull,
    #[error("annotations_non_null")]
    AnnotationsNonNull,
    #[error("provider_metadata_non_null")]
    ProviderMetadataNonNull,
    #[error("content_credential")]
    ContentCredential,
}

impl LiteLlmProducer {
    pub fn new(
        endpoint: &str,
        alias: String,
        credential: PathBuf,
        allow_private_http: bool,
    ) -> Result<Self, LiteLlmError> {
        let endpoint = Url::parse(endpoint).map_err(|_| LiteLlmError::Configuration)?;
        let private = match endpoint.host() {
            Some(url_host) => match url_host
                .to_string()
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
            {
                Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
                Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
                Err(_) => false,
            },
            None => false,
        };
        if !(endpoint.scheme() == "https"
            || (endpoint.scheme() == "http" && allow_private_http && private))
            || !endpoint.has_host()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || endpoint.path() != "/v1/chat/completions"
            || alias.is_empty()
            || alias.len() > 128
            || !alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            || !credential.is_absolute()
        {
            return Err(LiteLlmError::Configuration);
        }
        let client = build_client(TIMEOUT)?;
        Ok(Self {
            client,
            endpoint,
            alias,
            credential,
        })
    }

    pub async fn generate(
        &self,
        instruction: &str,
        data: &Value,
    ) -> Result<(String, [u8; 32]), LiteLlmError> {
        let body = serde_json::to_vec(&json!({
            "model": self.alias,
            "messages": [
                {"role": "system", "content": instruction},
                {"role": "user", "content": data.to_string()}
            ],
            "n": 1,
            "stream": false,
            "max_tokens": 4096
        }))
        .map_err(|_| LiteLlmError::Request)?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(LiteLlmError::Request);
        }
        let credential = self.credential.clone();
        let key = tokio::task::spawn_blocking(move || read_key(&credential))
            .await
            .map_err(|_| LiteLlmError::Credential)??;
        if instruction.contains(&key)
            || contains_secret(data, &key)
            || self.alias.contains(&key)
            || self.endpoint.as_str().contains(&key)
        {
            return Err(LiteLlmError::Request);
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| LiteLlmError::Credential)?;
        authorization.set_sensitive(true);
        let mut provenance = Sha256::new();
        provenance.update(b"autofactum/litellm-producer/v1\0");
        provenance.update(self.endpoint.as_str().as_bytes());
        provenance.update([0]);
        provenance.update(Sha256::digest(&body));
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| LiteLlmError::Transport)?;
        if response.status() != StatusCode::OK {
            return Err(LiteLlmError::HttpStatus);
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_RESPONSE_BYTES as u64)
        {
            return Err(LiteLlmError::ResponseLimit);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| LiteLlmError::Transport)?
        {
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err(LiteLlmError::ResponseLimit);
            }
            bytes.extend_from_slice(&chunk);
        }
        let content = validate_completion(&bytes, &key)?;
        Ok((content, provenance.finalize().into()))
    }
}

fn validate_completion(bytes: &[u8], key: &str) -> Result<String, CompletionRejection> {
    use CompletionRejection::*;
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    // Keep strict typed deserialization, including duplicate and unknown field rejection.
    let Object(completion): Object<Completion> =
        serde_path_to_error::deserialize(&mut decoder).map_err(classify_completion_error)?;
    decoder.end().map_err(|_| JsonSyntax)?;
    // LiteLLM mirrors cache writes under two names. Never accept a partial pair.
    if let Some(Object(Usage {
        _prompt_details: Some(Object(details)),
        ..
    })) = &completion._usage
        && details.cache_write_tokens.is_some() != details.cache_creation_tokens.is_some()
    {
        return Err(EnvelopeMetadataType);
    }
    let [Object(choice)] = completion.choices.as_slice() else {
        return Err(ChoiceCount);
    };
    let Object(message) = &choice.message;
    if choice.logprobs.is_some() {
        return Err(LogprobsNonNull);
    }
    let content = message.content.as_ref().ok_or(ContentMissing)?;
    if content.trim().is_empty() {
        return Err(ContentBlank);
    }
    if choice.index != 0 {
        return Err(ChoiceIndex);
    }
    if choice.finish_reason != "stop" {
        return Err(FinishReason);
    }
    if message.role != "assistant" {
        return Err(MessageRole);
    }
    for (field, reason) in [
        (&message.tool_calls, ToolCallsNonNull),
        (&message.function_call, FunctionCallNonNull),
        (&message.audio, AudioNonNull),
        (&message.refusal, RefusalNonNull),
        (&message.reasoning_content, ReasoningNonNull),
        (&message.annotations, AnnotationsNonNull),
        (&message.provider_specific_fields, ProviderMetadataNonNull),
    ] {
        if field.is_some() {
            return Err(reason);
        }
    }
    if content.contains(key)
        || serde_json::from_str::<Value>(content).is_ok_and(|value| contains_secret(&value, key))
    {
        return Err(ContentCredential);
    }
    Ok(content.clone())
}

fn classify_completion_error(
    error: serde_path_to_error::Error<serde_json::Error>,
) -> CompletionRejection {
    use CompletionRejection::*;
    use serde_path_to_error::Segment::{Map, Seq};

    if !error.inner().is_data() {
        return JsonSyntax;
    }

    // Serde has no structured unknown/duplicate-field discriminator. Inspect
    // only fixed Serde prefixes here; never return the text or path of the error.
    let detail = error.inner().to_string();
    let unknown = detail.starts_with("unknown field `");
    let duplicate = detail.starts_with("duplicate field `");
    let finish_null = detail.starts_with("invalid type: null,");
    let mut path = error.path().iter();
    // Keep the same fixed diagnostic for malformed or extended cache details.
    if matches!(error.path().iter().take(3).collect::<Vec<_>>().as_slice(),
        [Map { key: a }, Map { key: b }, Map { key: c }]
        if a == "usage" && b == "prompt_tokens_details" && c == "cache_creation_token_details")
    {
        return PromptCacheCreationTokenDetails;
    }
    if unknown {
        // Isolate the unknown leaf. Match only fixed schema names; never
        // format a peer-controlled key, index, or path into a diagnostic.
        let parents: Vec<_> = path
            .by_ref()
            .take(error.path().iter().len().saturating_sub(1))
            .map(|segment| match segment {
                Map { key } => key.as_str(),
                Seq { .. } => "[]",
                _ => "",
            })
            .collect();
        return match parents.as_slice() {
            ["choices", "[]", "message"] => MessageUnknownField,
            ["choices", "[]"] => ChoiceUnknownField,
            ["usage"] => match path.next() {
                // Fixed codes only. Provider extensions can carry arbitrary key names.
                Some(Map { key }) => match key.as_str() {
                    "cost" => UsageRejectedCost,
                    "server_tool_use" => UsageRejectedServerToolUse,
                    "cache_creation_input_tokens" => UsageRejectedCacheCreationInputTokens,
                    "cache_read_input_tokens" => UsageRejectedCacheReadInputTokens,
                    "cache_creation" => UsageRejectedCacheCreation,
                    "cache_write_tokens" => UsageRejectedCacheWriteTokens,
                    "cache_creation_tokens" => UsageRejectedCacheCreationTokens,
                    "cached_tokens" => UsageRejectedCachedTokens,
                    "prompt_cache_hit_tokens" => UsageRejectedPromptCacheHitTokens,
                    "prompt_cache_miss_tokens" => UsageRejectedPromptCacheMissTokens,
                    "server_side_tool_usage_details" => UsageRejectedServerSideToolUsageDetails,
                    "tool_usage" => UsageRejectedToolUsage,
                    "cost_details" => UsageRejectedCostDetails,
                    "input_tokens_cost" => UsageRejectedInputTokensCost,
                    "output_tokens_cost" => UsageRejectedOutputTokensCost,
                    _ => UsageUnknownField,
                },
                _ => UsageUnknownField,
            },
            ["usage", "prompt_tokens_details"] => match path.next() {
                // Diagnostic only: these fields remain forbidden. Never echo arbitrary keys.
                Some(Map { key }) => match key.as_str() {
                    "character_count" => PromptCharacterCount,
                    "query_count" => PromptQueryCount,
                    "video_length_seconds" => PromptVideoLengthSeconds,
                    "image_count" => PromptImageCount,
                    "audio_length_seconds" => PromptAudioLengthSeconds,
                    "cached_tokens_details" => PromptCachedTokensDetails,
                    "tool_use_tokens" => PromptToolUseTokens,
                    "cache_type" => PromptCacheType,
                    _ => PromptDetailsUnknownField,
                },
                _ => PromptDetailsUnknownField,
            },
            ["usage", "completion_tokens_details"] => CompletionDetailsUnknownField,
            ["tool_usage"] => ToolUsageUnknownField,
            ["tool_usage", "web_search"] => WebSearchUnknownField,
            ["tool_usage", "image_gen"] => ImageGenUnknownField,
            ["tool_usage", "image_gen", "input_tokens_details"] => ImageInputDetailsUnknownField,
            ["tool_usage", "image_gen", "output_tokens_details"] => ImageOutputDetailsUnknownField,
            ["image"] => ImageSettingsUnknownField,
            ["access_programs"] => AccessProgramsUnknownField,
            _ => EnvelopeUnknownField,
        };
    }
    match path.next() {
        Some(Map { key }) if key == "choices" => match path.next() {
            Some(Seq { .. }) => match path.next() {
                _ if duplicate && error.path().iter().len() == 3 => MessageDuplicateField,
                Some(Map { key }) if key == "message" => match path.next() {
                    Some(Map { key }) if key == "content" => ContentType,
                    Some(Map { key }) if key == "role" => MessageRole,
                    _ => MessageSchema,
                },
                _ if duplicate => ChoiceDuplicateField,
                Some(Map { key }) if key == "index" => ChoiceIndex,
                Some(Map { key }) if key == "finish_reason" && finish_null => FinishNull,
                Some(Map { key }) if key == "finish_reason" => FinishType,
                _ => ChoiceSchema,
            },
            _ => ChoicesSchema,
        },
        _ if duplicate => EnvelopeDuplicateField,
        Some(Map { key })
            if matches!(
                key.as_str(),
                "id" | "object" | "created" | "model" | "system_fingerprint" | "service_tier"
            ) =>
        {
            EnvelopeMetadataType
        }
        _ => EnvelopeSchema,
    }
}

fn build_client(timeout: Duration) -> Result<Client, LiteLlmError> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .pool_max_idle_per_host(0)
        .timeout(timeout)
        .build()
        .map_err(|_| LiteLlmError::Configuration)
}

fn contains_secret(value: &Value, key: &str) -> bool {
    match value {
        Value::String(text) => text.contains(key),
        Value::Array(items) => items.iter().any(|item| contains_secret(item, key)),
        Value::Object(entries) => entries
            .iter()
            .any(|(name, value)| name.contains(key) || contains_secret(value, key)),
        _ => false,
    }
}

fn read_key(path: &std::path::Path) -> Result<String, LiteLlmError> {
    fn private(metadata: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            false
        }
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| LiteLlmError::Credential)?;
    if !private(&metadata) {
        return Err(LiteLlmError::Credential);
    }
    let file = File::open(path).map_err(|_| LiteLlmError::Credential)?;
    if !private(&file.metadata().map_err(|_| LiteLlmError::Credential)?) {
        return Err(LiteLlmError::Credential);
    }
    let mut key = String::new();
    file.take((MAX_CREDENTIAL_BYTES + 1) as u64)
        .read_to_string(&mut key)
        .map_err(|_| LiteLlmError::Credential)?;
    let trimmed = key.trim_end_matches(['\r', '\n']);
    if key.len() > MAX_CREDENTIAL_BYTES
        || trimmed.is_empty()
        || !trimmed.bytes().all(|byte| matches!(byte, b'!'..=b'~'))
    {
        return Err(LiteLlmError::Credential);
    }
    Ok(trimmed.to_owned())
}

// JSON structs must arrive as objects, not as Serde's positional sequences.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct MapOnly<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for MapOnly<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }

        d.deserialize_map(MapOnly(std::marker::PhantomData))
    }
}

// Unlike an ordinary optional counter, explicit null cannot prove inactivity.
fn present_zero<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ZeroActivity>, D::Error> {
    ZeroActivity::deserialize(d).map(Some)
}

fn present_tool_usage<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Object<ToolUsage>>, D::Error> {
    Object::deserialize(d).map(Some)
}

// LiteLLM's ChatGPT bridge may include accounting even for text-only
// completions. If present, require the full known shape and zero activity.
#[derive(Deserialize)]
#[serde(try_from = "u64")]
struct ZeroActivity;

impl TryFrom<u64> for ZeroActivity {
    type Error = &'static str;
    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if value == 0 {
            Ok(Self)
        } else {
            Err("unexpected tool activity")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenDetails {
    #[serde(rename = "text_tokens")]
    _text: ZeroActivity,
    #[serde(rename = "image_tokens")]
    _image: ZeroActivity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageUsage {
    #[serde(rename = "input_tokens")]
    _input: ZeroActivity,
    #[serde(rename = "output_tokens")]
    _output: ZeroActivity,
    #[serde(rename = "total_tokens")]
    _total: ZeroActivity,
    #[serde(rename = "input_tokens_details")]
    _input_details: Object<TokenDetails>,
    #[serde(rename = "output_tokens_details")]
    _output_details: Object<TokenDetails>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchUsage {
    #[serde(rename = "num_requests")]
    _requests: ZeroActivity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolUsage {
    #[serde(rename = "image_gen")]
    _image: Object<ImageUsage>,
    #[serde(rename = "web_search")]
    _search: Object<SearchUsage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageSettings {
    #[serde(rename = "context_compression")]
    _compression: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessPrograms {
    #[serde(rename = "cyber")]
    _cyber: String,
}

// The ChatGPT bridge attributes one request and one reply. These counts
// are not artifact content. Reject extra records, tool IDs and cache writes.
fn present_attribution<'de, D: de::Deserializer<'de>>(
    d: D,
) -> Result<Option<Object<Attribution>>, D::Error> {
    Object::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribution {
    #[serde(rename = "items", deserialize_with = "message_pair")]
    _items: (),
    #[serde(rename = "request_fields")]
    _request: Object<RequestFields>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFields {
    #[serde(rename = "instructions")]
    _instructions: Object<Counts<ZeroActivity>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts<T> {
    #[serde(rename = "input_tokens")]
    _input: u64,
    #[serde(rename = "cached_tokens")]
    _cached: u64,
    #[serde(rename = "cache_write_tokens")]
    _write: ZeroActivity,
    #[serde(rename = "output_tokens")]
    _output: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageCounts {
    #[serde(rename = "input_tokens")]
    _input: u64,
    #[serde(rename = "cached_tokens")]
    _cached: u64,
    #[serde(rename = "cache_write_tokens")]
    _write: ZeroActivity,
    output_tokens: u64,
    content: [Object<Counts<u64>>; 1],
}

fn message_pair<'de, D: de::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    struct Pair;
    impl<'de> de::Visitor<'de> for Pair {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("two distinct attributed messages")
        }
        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut first = None;
            let mut replies = 0;
            for _ in 0..2 {
                let id = map
                    .next_key::<String>()?
                    .ok_or_else(|| de::Error::custom("missing message"))?;
                if first.as_ref() == Some(&id)
                    || !id.strip_prefix("msg_").is_some_and(|suffix| {
                        suffix.len() == 50
                            && suffix
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    })
                {
                    return Err(de::Error::custom("invalid message attribution"));
                }
                first = Some(id);
                let Object(item) = map.next_value::<Object<MessageCounts>>()?;
                if item.output_tokens != 0 || item.content[0].0._output != 0 {
                    replies += 1;
                }
            }
            if replies > 1 || map.next_key::<de::IgnoredAny>()?.is_some() {
                return Err(de::Error::custom("extra attributed output"));
            }
            Ok(())
        }
    }
    d.deserialize_map(Pair)
}

// Allow only standard token accounting. Text/cached/reasoning token counts
// are metadata; non-text or prediction activity is disallowed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Usage {
    #[serde(
        default,
        rename = "attribution",
        deserialize_with = "present_attribution"
    )]
    _attribution: Option<Object<Attribution>>,
    #[serde(rename = "prompt_tokens")]
    _prompt: Option<u64>,
    #[serde(rename = "completion_tokens")]
    _completion: Option<u64>,
    #[serde(rename = "total_tokens")]
    _total: Option<u64>,
    #[serde(rename = "prompt_tokens_details")]
    _prompt_details: Option<Object<PromptTokenDetails>>,
    #[serde(rename = "completion_tokens_details")]
    _completion_details: Option<Object<CompletionTokenDetails>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheLifetimes {
    #[serde(rename = "ephemeral_30m_input_tokens")]
    _short: ZeroActivity,
    #[serde(rename = "ephemeral_12h_input_tokens")]
    _long: ZeroActivity,
    // FastAPI may retain null placeholders that the proxy dump omits.
    #[serde(rename = "ephemeral_5m_input_tokens")]
    _five_minutes: Option<()>,
    #[serde(rename = "ephemeral_1h_input_tokens")]
    _one_hour: Option<()>,
}

fn present_lifetimes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Object<CacheLifetimes>>, D::Error> {
    Object::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptTokenDetails {
    #[serde(
        default,
        rename = "cache_creation_token_details",
        deserialize_with = "present_lifetimes"
    )]
    _lifetimes: Option<Object<CacheLifetimes>>,
    #[serde(default, deserialize_with = "present_zero")]
    cache_write_tokens: Option<ZeroActivity>,
    #[serde(default, deserialize_with = "present_zero")]
    cache_creation_tokens: Option<ZeroActivity>,
    #[serde(
        default,
        rename = "web_search_requests",
        deserialize_with = "present_zero"
    )]
    _web_search: Option<ZeroActivity>,
    #[serde(
        default,
        rename = "google_maps_grounding_requests",
        deserialize_with = "present_zero"
    )]
    _maps: Option<ZeroActivity>,
    // LiteLLM emits these placeholders for text-only usage. Missing or JSON null only.
    #[serde(rename = "text_tokens")]
    _text_tokens: Option<()>,
    #[serde(rename = "image_tokens")]
    _image_tokens: Option<()>,
    #[serde(rename = "video_tokens")]
    _video_tokens: Option<()>,
    #[serde(rename = "initial_prompt_tokens")]
    _initial_prompt_tokens: Option<()>,
    #[serde(rename = "cached_tokens")]
    _cached: Option<u64>,
    #[serde(rename = "audio_tokens")]
    _audio: Option<ZeroActivity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionTokenDetails {
    // LiteLLM emits these placeholders for text-only usage. Missing or JSON null only.
    #[serde(rename = "text_tokens")]
    _text_tokens: Option<()>,
    #[serde(rename = "image_tokens")]
    _image_tokens: Option<()>,
    #[serde(rename = "video_tokens")]
    _video_tokens: Option<()>,
    #[serde(rename = "reasoning_tokens")]
    _reasoning: Option<u64>,
    #[serde(rename = "audio_tokens")]
    _audio: Option<ZeroActivity>,
    #[serde(rename = "accepted_prediction_tokens")]
    _accepted_prediction: Option<ZeroActivity>,
    #[serde(rename = "rejected_prediction_tokens")]
    _rejected_prediction: Option<ZeroActivity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    #[serde(
        default,
        rename = "tool_usage",
        deserialize_with = "present_tool_usage"
    )]
    _tool_usage: Option<Object<ToolUsage>>,
    #[serde(default, rename = "input_transformations")]
    _transformations: [Value; 0],
    #[serde(rename = "frequency_penalty")]
    _frequency_penalty: Option<f64>,
    #[serde(rename = "presence_penalty")]
    _presence_penalty: Option<f64>,
    #[serde(rename = "access_programs")]
    _programs: Option<Object<AccessPrograms>>,
    #[serde(rename = "image")]
    _image: Option<Object<ImageSettings>>,
    choices: Vec<Object<Choice>>,
    #[serde(default, rename = "id")]
    _id: Option<String>,
    #[serde(default, rename = "object")]
    _object: Option<String>,
    #[serde(default, rename = "created")]
    _created: Option<u64>,
    #[serde(default, rename = "model")]
    _model: Option<String>,
    #[serde(default, rename = "usage")]
    _usage: Option<Object<Usage>>,
    #[serde(default, rename = "system_fingerprint")]
    _system_fingerprint: Option<String>,
    #[serde(default, rename = "service_tier")]
    _service_tier: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    index: usize,
    finish_reason: String,
    message: Object<Message>,
    logprobs: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: Option<String>,
    tool_calls: Option<Value>,
    function_call: Option<Value>,
    audio: Option<Value>,
    refusal: Option<Value>,
    reasoning_content: Option<Value>,
    annotations: Option<Value>,
    // LiteLLM's ChatGPT bridge emits this as null for plain text. Non-null
    // metadata can carry tool output, so it must still fail closed.
    provider_specific_fields: Option<Value>,
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::HeaderMap,
        response::{IntoResponse, Redirect},
        routing::post,
    };
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const KEY: &str = "fixture-key-never-log";

    fn completion(content: &str) -> Value {
        json!({"object":"chat.completion","choices":[{"index":0,"finish_reason":"stop",
            "message":{"role":"assistant","content":content,"tool_calls":null}}]})
    }

    #[test]
    fn litellm_cache_lifetimes_require_complete_inactive_object() {
        let check = |details: Value| {
            let mut body = completion("fixture");
            body["usage"] = json!({"prompt_tokens_details":details});
            validate_completion(&serde_json::to_vec(&body).unwrap(), KEY)
        };
        let pair = json!({"ephemeral_30m_input_tokens":0,"ephemeral_12h_input_tokens":0});
        let mut full = pair.clone();
        full["ephemeral_5m_input_tokens"] = Value::Null;
        full["ephemeral_1h_input_tokens"] = Value::Null;
        for valid in [pair.clone(), full] {
            let mut details = json!({"cached_tokens":3,"cache_creation_token_details":valid});
            assert_eq!(check(details.clone()), Ok("fixture".into()));
            details["cache_write_tokens"] = json!(0);
            assert!(check(details.clone()).is_err());
            details["cache_creation_tokens"] = json!(0);
            assert_eq!(check(details), Ok("fixture".into()));
        }
        let reject = |bad: Value| {
            assert_eq!(
                check(json!({"cache_creation_token_details":bad})),
                Err(CompletionRejection::PromptCacheCreationTokenDetails)
            )
        };
        for bad in [
            Value::Null,
            json!({}),
            json!([0, 0]),
            json!("0"),
            json!({"ephemeral_30m_input_tokens":0}),
            json!({"ephemeral_12h_input_tokens":0}),
        ] {
            reject(bad);
        }
        for key in [
            "ephemeral_30m_input_tokens",
            "ephemeral_12h_input_tokens",
            "ephemeral_5m_input_tokens",
            "ephemeral_1h_input_tokens",
            "private peer field",
        ] {
            for value in [
                json!(1),
                json!(-1),
                json!(0.0),
                json!("0"),
                json!(false),
                json!({"tool_calls":KEY}),
                json!([]),
                if matches!(
                    key,
                    "ephemeral_30m_input_tokens" | "ephemeral_12h_input_tokens"
                ) {
                    Value::Null
                } else {
                    json!(0)
                },
            ] {
                let mut bad = pair.clone();
                bad[key] = value;
                reject(bad);
            }
        }
        let mut body = completion("fixture");
        body["usage"] = json!({"prompt_tokens_details":{"cache_creation_token_details":pair}});
        let duplicate = body.to_string().replace(
            r#""ephemeral_30m_input_tokens":0"#,
            r#""ephemeral_30m_input_tokens":0,"ephemeral_30m_input_tokens":0"#,
        );
        assert!(validate_completion(duplicate.as_bytes(), KEY).is_err());
    }

    #[test]
    fn litellm_attribution_is_a_strict_message_pair() {
        let a = format!("msg_{}", "a".repeat(50));
        let b = format!("msg_{}", "b".repeat(50));
        let counts =
            json!({"input_tokens":4,"cached_tokens":0,"cache_write_tokens":0,"output_tokens":0});
        let mut item = counts.clone();
        item["content"] = json!([counts]);
        let mut valid =
            json!({"items":{(&a):item,(&b):item},"request_fields":{"instructions":counts}});
        valid["items"][&b]["output_tokens"] = json!(2);
        valid["items"][&b]["content"][0]["output_tokens"] = json!(2);
        let wire = |v: &Value| {
            let mut body = completion("fixture");
            body["usage"] = json!({"attribution":v});
            body.to_string()
        };
        let check = |v: &Value| validate_completion(wire(v).as_bytes(), KEY);
        assert_eq!(check(&valid), Ok("fixture".into()));
        for bad in [Value::Null, json!([]), json!({})] {
            assert!(check(&bad).is_err());
        }
        for path in [
            "/cache_write_tokens",
            "/content/0/cache_write_tokens",
            "/output_tokens",
            "/content/0/output_tokens",
        ] {
            let mut bad = valid.clone();
            *bad["items"][&a].pointer_mut(path).unwrap() = json!(1);
            assert!(check(&bad).is_err());
        }
        for bad_item in [
            json!([]),
            json!([counts, counts]),
            json!([{"tool_calls":KEY}]),
            json!([[0, 0, 0, 0]]),
        ] {
            let mut bad = valid.clone();
            bad["items"][&a]["content"] = bad_item;
            assert!(check(&bad).is_err());
        }
        for id in [&a[..], "fc_123", "msg_abc"] {
            assert!(validate_completion(wire(&valid).replace(&b, id).as_bytes(), KEY).is_err());
        }
        let mut bad = valid.clone();
        bad["request_fields"]["instructions"]["output_tokens"] = json!(1);
        assert!(check(&bad).is_err());
        let mut bad = valid.clone();
        bad["items"]["extra"] = item;
        assert!(check(&bad).is_err());
        let mut bad = valid.clone();
        bad["items"][&a]["tool_calls"] = json!(KEY);
        assert!(check(&bad).is_err());
    }

    #[test]
    fn litellm_usage_diagnostics_reject_and_redact_extensions() {
        let reject = |field: &str, value: Value| {
            let mut body = completion("private peer details");
            body["usage"] = json!({(field):value});
            validate_completion(&serde_json::to_vec(&body).unwrap(), KEY).unwrap_err()
        };
        for field in [
            "cost",
            "server_tool_use",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
            "cache_creation",
            "cache_write_tokens",
            "cache_creation_tokens",
            "cached_tokens",
            "prompt_cache_hit_tokens",
            "prompt_cache_miss_tokens",
            "server_side_tool_usage_details",
            "tool_usage",
            "cost_details",
            "input_tokens_cost",
            "output_tokens_cost",
        ] {
            for value in [
                Value::Null,
                json!(0),
                json!(KEY),
                json!({"private peer field":KEY}),
            ] {
                assert_eq!(
                    reject(field, value).to_string(),
                    format!("usage_rejected_{field}")
                );
            }
        }
        for field in [
            KEY,
            "cost.private",
            "cost\nsecret",
            "server_tool_use/secret",
            "Cost",
        ] {
            assert_eq!(
                reject(field, json!(KEY)),
                CompletionRejection::UsageUnknownField
            );
        }
        let mut body = completion("fixture");
        body["usage"] = json!({"prompt_tokens_details":{"cost":0}});
        assert_eq!(
            validate_completion(&serde_json::to_vec(&body).unwrap(), KEY),
            Err(CompletionRejection::PromptDetailsUnknownField)
        );
    }

    #[test]
    fn litellm_prompt_diagnostics_only_identify_known_schema_keys() {
        for field in [
            "cache_creation_token_details",
            "character_count",
            "query_count",
            "video_length_seconds",
            "image_count",
            "audio_length_seconds",
            "cached_tokens_details",
            "tool_use_tokens",
            "cache_type",
        ] {
            for value in [Value::Null, json!(KEY), json!({"private peer field": KEY})] {
                let mut body = completion("private peer details");
                body["usage"] = json!({"prompt_tokens_details":{(field):value}});
                let err =
                    validate_completion(&serde_json::to_vec(&body).unwrap(), KEY).unwrap_err();
                assert_eq!(err.to_string(), format!("prompt_details_rejected_{field}"));
            }
        }
        for field in [
            KEY,
            "cached_tokens_details.private",
            "cache_type\nsecret",
            "cache_type/secret",
        ] {
            let mut body = completion("private peer details");
            body["usage"] = json!({"prompt_tokens_details":{(field):KEY}});
            assert_eq!(
                validate_completion(&serde_json::to_vec(&body).unwrap(), KEY),
                Err(CompletionRejection::PromptDetailsUnknownField)
            );
        }
    }

    #[test]
    fn litellm_prompt_accounting_requires_exact_zero_counters() {
        let check = |details: Value| {
            let mut body = completion("fixture");
            body["usage"] = json!({"prompt_tokens_details":details});
            validate_completion(&serde_json::to_vec(&body).unwrap(), KEY)
        };
        let cache = json!({"cache_write_tokens":0,"cache_creation_tokens":0});
        for details in [
            cache.clone(),
            json!({"web_search_requests":0}),
            json!({"google_maps_grounding_requests":0}),
        ] {
            assert_eq!(check(details), Ok("fixture".to_owned()));
        }
        for field in [
            "cache_write_tokens",
            "cache_creation_tokens",
            "web_search_requests",
            "google_maps_grounding_requests",
        ] {
            for value in [
                json!(null),
                json!(1),
                json!(-1),
                json!(0.0),
                json!("0"),
                json!(false),
                json!([]),
                json!({"tool_calls":[]}),
            ] {
                let mut bad = cache.clone();
                bad[field] = value;
                assert!(check(bad).is_err(), "{field}");
            }
        }
        for bad in [
            json!({"cache_write_tokens":0}),
            json!({"cache_creation_tokens":0}),
            json!({"unknown":0}),
            json!({"tool_use_tokens":0}),
            json!({"cached_tokens_details":{"image_tokens":1}}),
        ] {
            assert!(check(bad).is_err());
        }
        let duplicate=br#"{"usage":{"prompt_tokens_details":{"web_search_requests":0,"web_search_requests":0}},"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#;
        assert!(validate_completion(duplicate, KEY).is_err());
    }

    #[test]
    fn litellm_text_usage_null_placeholders() {
        let mut body = completion("fixture");
        body["usage"] = json!({"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,
            "prompt_tokens_details":{"cached_tokens":3,"audio_tokens":null,"text_tokens":null,
                "image_tokens":null,"video_tokens":null,"initial_prompt_tokens":null},
            "completion_tokens_details":{"reasoning_tokens":1,"audio_tokens":null,
                "accepted_prediction_tokens":null,"rejected_prediction_tokens":null,
                "text_tokens":null,"image_tokens":null,"video_tokens":null}});
        let check = |v: &Value| validate_completion(&serde_json::to_vec(v).unwrap(), KEY);
        assert_eq!(check(&body), Ok("fixture".to_owned()));
        for section in ["prompt_tokens_details", "completion_tokens_details"] {
            for field in [
                "text_tokens",
                "image_tokens",
                "video_tokens",
                "initial_prompt_tokens",
            ] {
                for value in [json!(0), json!(1), json!({"tool_calls":[]}), json!([])] {
                    let mut bad = body.clone();
                    bad["usage"][section][field] = value;
                    assert!(check(&bad).is_err());
                }
            }
        }
    }

    #[test]
    fn litellm_chatgpt_accounting_requires_inactive_tools() {
        let mut body = completion("fixture");
        let details = json!({"text_tokens":0,"image_tokens":0});
        body["tool_usage"] = json!({"web_search":{"num_requests":0},"image_gen":{
            "input_tokens":0,"output_tokens":0,"total_tokens":0,
            "input_tokens_details":details,"output_tokens_details":details}});
        body["input_transformations"] = json!([]);
        body["access_programs"] = json!({"cyber":"fixture"});
        body["image"] = json!({"context_compression":"fixture"});
        body["frequency_penalty"] = json!(0.0);
        body["presence_penalty"] = json!(0.0);
        let check = |v: &Value| validate_completion(&serde_json::to_vec(v).unwrap(), KEY);
        assert_eq!(check(&body).unwrap(), "fixture");
        for (parent, field, value) in [
            ("", "tool_usage", Value::Null),
            ("", "tool_usage", json!({})),
            ("", "input_transformations", json!([{}])),
            ("/tool_usage", "extra", json!(0)),
            ("/tool_usage/web_search", "num_requests", json!(1)),
            ("/tool_usage/image_gen", "total_tokens", json!("0")),
            ("/tool_usage/image_gen", "input_tokens", json!(1)),
            (
                "/tool_usage/image_gen/output_tokens_details",
                "image_tokens",
                json!(1),
            ),
            ("/image", "output", json!("private")),
            ("/access_programs", "unknown", json!(true)),
        ] {
            let mut invalid = body.clone();
            invalid.pointer_mut(parent).unwrap()[field] = value;
            assert!(check(&invalid).is_err());
        }
    }

    #[test]
    fn litellm_requires_objects_for_completion_and_accounting() {
        let mut body = completion("fixture");
        let details = json!({"text_tokens":0,"image_tokens":0});
        body["tool_usage"] = json!({"web_search":{"num_requests":0},"image_gen":{
            "input_tokens":0,"output_tokens":0,"total_tokens":0,
            "input_tokens_details":details,"output_tokens_details":details}});
        body["image"] = json!({"context_compression":"fixture"});
        body["access_programs"] = json!({"cyber":"fixture"});
        body["usage"] = json!({"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,
            "prompt_tokens_details":{"cached_tokens":3,"audio_tokens":0},
            "completion_tokens_details":{"reasoning_tokens":1,"audio_tokens":null,
            "accepted_prediction_tokens":0,"rejected_prediction_tokens":0}});
        body["choices"][0]["logprobs"] = Value::Null;

        let check = |v: &Value| validate_completion(&serde_json::to_vec(v).unwrap(), KEY);
        assert_eq!(check(&body).unwrap(), "fixture");
        for (section, code) in [
            ("/usage", "usage_unknown_field"),
            (
                "/usage/prompt_tokens_details",
                "prompt_details_unknown_field",
            ),
            (
                "/usage/completion_tokens_details",
                "completion_details_unknown_field",
            ),
            ("/tool_usage", "tool_usage_unknown_field"),
            ("/tool_usage/web_search", "web_search_unknown_field"),
            ("/tool_usage/image_gen", "image_gen_unknown_field"),
            (
                "/tool_usage/image_gen/input_tokens_details",
                "image_input_details_unknown_field",
            ),
            (
                "/tool_usage/image_gen/output_tokens_details",
                "image_output_details_unknown_field",
            ),
            ("/image", "image_settings_unknown_field"),
            ("/access_programs", "access_programs_unknown_field"),
        ] {
            let mut invalid = body.clone();
            invalid.pointer_mut(section).unwrap()["private.peer/field"] = json!(KEY);
            assert_eq!(check(&invalid).unwrap_err().to_string(), code, "{section}");
        }
        for path in [
            "/usage",
            "/usage/prompt_tokens_details",
            "/usage/completion_tokens_details",
        ] {
            let mut nullable = body.clone();
            *nullable.pointer_mut(path).unwrap() = Value::Null;
            assert_eq!(check(&nullable).unwrap(), "fixture", "{path}");
        }

        for (path, value) in [
            (
                "",
                json!([
                    body["tool_usage"],
                    [],
                    null,
                    null,
                    null,
                    null,
                    body["choices"],
                    null,
                    null,
                    null,
                    null,
                    body["usage"],
                    null,
                    null
                ]),
            ),
            (
                "/choices/0",
                json!([0, "stop", body["choices"][0]["message"], null]),
            ),
            (
                "/choices/0/message",
                json!([
                    "assistant",
                    "fixture",
                    null,
                    null,
                    null,
                    null,
                    null,
                    null,
                    null
                ]),
            ),
            ("/image", json!(["fixture"])),
            ("/access_programs", json!(["fixture"])),
            (
                "/tool_usage",
                json!([
                    body["tool_usage"]["image_gen"],
                    body["tool_usage"]["web_search"]
                ]),
            ),
            ("/tool_usage/image_gen", json!([0, 0, 0, details, details])),
            ("/tool_usage/image_gen/input_tokens_details", json!([0, 0])),
            ("/tool_usage/image_gen/output_tokens_details", json!([0, 0])),
            ("/tool_usage/web_search", json!([0])),
            ("/usage", json!([10, 2, 12, null, null])),
            ("/usage", json!("not accounting")),
            ("/usage", json!({"tool_calls":[]})),
            ("/usage/prompt_tokens_details", json!([3, 0])),
            ("/usage/prompt_tokens_details", json!({"tool_calls":[]})),
            ("/usage/prompt_tokens_details/audio_tokens", json!(1)),
            ("/usage/completion_tokens_details", json!([1, 0, 0, 0])),
            (
                "/usage/completion_tokens_details",
                json!({"image_tokens":1}),
            ),
            ("/usage/completion_tokens_details/audio_tokens", json!(1)),
            (
                "/usage/completion_tokens_details/accepted_prediction_tokens",
                json!(1),
            ),
            (
                "/usage/completion_tokens_details/rejected_prediction_tokens",
                json!(1),
            ),
            ("/usage/completion_tokens", json!(-1)),
            ("/usage/prompt_tokens", json!("10")),
            ("/usage/total_tokens", json!(12.5)),
        ] {
            let mut invalid = body.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(check(&invalid).is_err(), "accepted {path}: {invalid}");
        }

        for value in [json!({}), json!([]), json!(false)] {
            let mut invalid = body.clone();
            invalid["choices"][0]["logprobs"] = value;
            assert_eq!(check(&invalid), Err(CompletionRejection::LogprobsNonNull));
        }
        let duplicate = body.to_string().replace(
            r#""cached_tokens":3"#,
            r#""cached_tokens":3,"cached_tokens":0"#,
        );
        assert!(validate_completion(duplicate.as_bytes(), KEY).is_err());
    }

    async fn listener() -> (tokio::net::TcpListener, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        (listener, url)
    }

    fn fixture(url: &str) -> (tempfile::TempDir, LiteLlmProducer) {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("key");
        std::fs::write(&key, format!("{KEY}\n")).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let provider = LiteLlmProducer::new(url, "fixed-alias".into(), key, true).unwrap();
        (directory, provider)
    }

    #[tokio::test]
    async fn litellm_rejects_invalid_envelopes_and_never_logs_peer_content() {
        let correct = completion("{\"ok\":true}");
        // Plain non-streaming proxy serialization from LiteLLM v1.115.0.
        let proxy = json!({
            "id": "mock-local", "created": 1, "model": "fixed-alias", "object": "chat.completion",
            "choices": [{"finish_reason": "stop", "index": 0,
                "message": {"content": "fixture", "role": "assistant"}}]
        });
        // ChatGPT Responses SSE -> LiteLLM v1.115.0 Chat Completions -> FastAPI JSON.
        let chatgpt = r#"{"id":"resp_fixture","created":1,"model":"gpt-fixture","object":"chat.completion","system_fingerprint":null,"choices":[{"finish_reason":"stop","index":0,"message":{"content":"fixture","role":"assistant","tool_calls":null,"function_call":null,"provider_specific_fields":null}}],"usage":{"completion_tokens":0,"prompt_tokens":0,"total_tokens":0,"completion_tokens_details":null,"prompt_tokens_details":null}}"#;
        use CompletionRejection::*;
        const SECRET: &str = "private peer value never log";
        let cases = [
            ("", "id", json!(SECRET), None),
            ("", "created", Value::Null, None),
            ("", "id", json!([SECRET]), Some(EnvelopeMetadataType)),
            ("", "created", json!(SECRET), Some(EnvelopeMetadataType)),
            ("", SECRET, json!(null), Some(EnvelopeUnknownField)),
            ("", "choices", json!([]), Some(ChoiceCount)),
            (
                "",
                "choices",
                json!([correct["choices"][0], correct["choices"][0]]),
                Some(ChoiceCount),
            ),
            ("", "choices", json!(SECRET), Some(ChoicesSchema)),
            ("", "choices", json!([SECRET]), Some(ChoiceSchema)),
            ("/choices/0", SECRET, json!(null), Some(ChoiceUnknownField)),
            ("/choices/0", "index", json!(1), Some(ChoiceIndex)),
            ("/choices/0", "index", json!(-1), Some(ChoiceIndex)),
            (
                "/choices/0",
                "finish_reason",
                json!(SECRET),
                Some(FinishReason),
            ),
            (
                "/choices/0",
                "finish_reason",
                json!([SECRET]),
                Some(FinishType),
            ),
            ("/choices/0", "finish_reason", Value::Null, Some(FinishNull)),
            ("/choices/0", "message", json!(SECRET), Some(MessageSchema)),
            (
                "/choices/0/message",
                SECRET,
                json!(null),
                Some(MessageUnknownField),
            ),
            (
                "/choices/0/message",
                "reasoning_items",
                json!([{"type":"reasoning"}]),
                Some(MessageUnknownField),
            ),
            (
                "/choices/0/message",
                "role",
                json!(SECRET),
                Some(MessageRole),
            ),
            (
                "/choices/0/message",
                "tool_calls",
                json!([]),
                Some(ToolCallsNonNull),
            ),
            (
                "/choices/0/message",
                "function_call",
                json!({"name":SECRET}),
                Some(FunctionCallNonNull),
            ),
            (
                "/choices/0/message",
                "audio",
                json!(SECRET),
                Some(AudioNonNull),
            ),
            (
                "/choices/0/message",
                "refusal",
                json!(SECRET),
                Some(RefusalNonNull),
            ),
            (
                "/choices/0/message",
                "reasoning_content",
                json!(SECRET),
                Some(ReasoningNonNull),
            ),
            (
                "/choices/0/message",
                "annotations",
                json!([]),
                Some(AnnotationsNonNull),
            ),
            (
                "/choices/0/message",
                "provider_specific_fields",
                json!({"tool_search_items":[{}]}),
                Some(ProviderMetadataNonNull),
            ),
            (
                "/choices/0/message",
                "provider_specific_fields",
                json!({}),
                Some(ProviderMetadataNonNull),
            ),
            (
                "/choices/0/message",
                "content",
                json!([SECRET]),
                Some(ContentType),
            ),
            (
                "/choices/0/message",
                "content",
                json!(null),
                Some(ContentMissing),
            ),
            (
                "/choices/0/message",
                "content",
                json!(" "),
                Some(ContentBlank),
            ),
            (
                "/choices/0/message",
                "content",
                json!(KEY),
                Some(ContentCredential),
            ),
            (
                "/choices/0/message",
                "content",
                json!(r#"{"key":"fixture-key-never-\u006cog"}"#),
                Some(ContentCredential),
            ),
        ];
        let malformed = [
            ("{".into(), Some(JsonSyntax)),
            (format!("{correct} {correct}"), Some(JsonSyntax)),
            (json!(SECRET).to_string(), Some(EnvelopeSchema)),
            ("{}".into(), Some(EnvelopeSchema)),
            (format!(r#"{{"choices":[],"choices":{correct}}}"#), Some(EnvelopeDuplicateField)),
            (correct.to_string().replace(r#""index":0"#, r#""index":0,"index":1"#), Some(ChoiceDuplicateField)),
            (correct.to_string().replace(r#""tool_calls":null"#, r#""tool_calls":[{}],"tool_calls":null"#), Some(MessageDuplicateField)),
            (chatgpt.replace(r#""provider_specific_fields":null"#, r#""provider_specific_fields":{"tool_search_items":[{}]},"provider_specific_fields":null"#), Some(MessageDuplicateField)),
        ];
        let mut cases: Vec<_> = [
            (correct.to_string(), None),
            (proxy.to_string(), None),
            (chatgpt.into(), None),
        ]
        .into_iter()
        .chain(cases.into_iter().map(|(path, field, value, reason)| {
            let mut answer = correct.clone();
            answer.pointer_mut(path).unwrap()[field] = value;
            (answer.to_string(), reason)
        }))
        .chain(malformed)
        .map(|(body, reason)| {
            (
                body,
                reason.map_or(Ok(()), |reason| {
                    Err(LiteLlmError::InvalidCompletion(reason))
                }),
            )
        })
        .collect();
        cases.push((
            "x".repeat(MAX_RESPONSE_BYTES + 1),
            Err(LiteLlmError::ResponseLimit),
        ));
        for (answer, expected) in cases {
            let (listener, url) = listener().await;
            let (_directory, provider) = fixture(&url);
            let count = Arc::new(AtomicUsize::new(0));
            let observed = count.clone();
            let router = Router::new().route(
                "/v1/chat/completions",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
                    assert_eq!(
                        body,
                        json!({"model":"fixed-alias","messages":[
                    {"role":"system","content":"instruction"},
                    {"role":"user","content":"{}"}],"stream":false,"n":1,"max_tokens":4096})
                    );
                    observed.fetch_add(1, Ordering::SeqCst);
                    async move { answer }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let result = provider
                .generate("instruction", &json!({}))
                .await
                .map(|_| ());
            assert_eq!(result, expected);
            if let Err(error) = result {
                let reported = format!("{error}: {error:?}");
                assert!(!reported.contains(SECRET));
                assert!(!reported.contains(KEY));
                assert!(!reported.contains("reasoning_items"));
            }
            assert_eq!(count.load(Ordering::SeqCst), 1);
            server.abort();
        }
    }

    #[tokio::test]
    async fn litellm_denies_redirect_retry_and_timeout() {
        let (listener, url) = listener().await;
        let (_directory, mut provider) = fixture(&url);
        provider.client = build_client(Duration::from_millis(500)).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let router = Router::new()
            .route(
                "/v1/chat/completions",
                post(move || {
                    let case = observed.fetch_add(1, Ordering::SeqCst);
                    async move {
                        match case {
                            0 => Redirect::temporary("/must-not-hit").into_response(),
                            1 => (StatusCode::SERVICE_UNAVAILABLE, KEY).into_response(),
                            2 => {
                                tokio::time::sleep(Duration::from_secs(4)).await;
                                Json(completion("{}")).into_response()
                            }
                            _ => panic!("unexpected retry"),
                        }
                    }
                }),
            )
            .route(
                "/must-not-hit",
                post(|| async {
                    panic!("redirect followed");
                    #[allow(unreachable_code)]
                    StatusCode::OK
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for (index, error) in [
            LiteLlmError::HttpStatus,
            LiteLlmError::HttpStatus,
            LiteLlmError::Transport,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                provider.generate("instruction", &json!({})).await,
                Err(error)
            );
            assert_eq!(count.load(Ordering::SeqCst), index + 1);
        }
        server.abort();
    }

    #[tokio::test]
    async fn litellm_caps_chunked_response_without_content_length() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (listener, url) = listener().await;
        let (_directory, provider) = fixture(&url);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            let mut body = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
            body.extend_from_slice(format!("{:x}\r\n", MAX_RESPONSE_BYTES + 1).as_bytes());
            body.extend_from_slice(&vec![b'x'; MAX_RESPONSE_BYTES + 1]);
            body.extend_from_slice(b"\r\n0\r\n\r\n");
            let _ = socket.write_all(&body).await;
        });
        assert_eq!(
            provider.generate("instruction", &json!({})).await,
            Err(LiteLlmError::ResponseLimit)
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn litellm_rejects_local_errors_without_connecting() {
        let (listener, url) = listener().await;
        let (_directory, provider) = fixture(&url);
        assert_eq!(
            provider
                .generate("instruction", &json!({"x":"x".repeat(MAX_REQUEST_BYTES)}))
                .await,
            Err(LiteLlmError::Request)
        );
        assert_eq!(
            provider.generate("instruction", &json!({"x":KEY})).await,
            Err(LiteLlmError::Request)
        );
        std::fs::set_permissions(&provider.credential, std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert_eq!(
            provider.generate("instruction", &json!({})).await,
            Err(LiteLlmError::Credential)
        );
        std::fs::remove_file(&provider.credential).unwrap();
        assert_eq!(
            provider.generate("instruction", &json!({})).await,
            Err(LiteLlmError::Credential)
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
        for endpoint in [
            "http://192.0.2.1/v1/chat/completions",
            "http://localhost/v1/chat/completions",
            "https://user@example.invalid/v1/chat/completions",
            "https://example.invalid/v1/chat/completions?key=1",
            "https://example.invalid/wrong/path",
        ] {
            assert!(matches!(
                LiteLlmProducer::new(endpoint, "alias".into(), provider.credential.clone(), true),
                Err(LiteLlmError::Configuration)
            ));
        }
        assert!(matches!(
            LiteLlmProducer::new(&url, "alias".into(), provider.credential.clone(), false),
            Err(LiteLlmError::Configuration)
        ));
    }
}
