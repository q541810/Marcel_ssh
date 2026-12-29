//! 拦截模型服务对宿主凭据的明文回显。HTTP 错误体只在 transport 识别上下文超限，
//! 此处只防成功响应的意外回显，不能代替用户对收取凭据的服务方的信任。
use std::collections::HashMap;

use zeroize::Zeroizing;

use super::{AccountCredential, ChatChunk, LlmError};

pub(super) struct StreamGuard {
    candidate: Option<u64>,
    finished: bool,
    secret: Option<Secret>,
    raw: usize,
    text: usize,
    reasoning: usize,
    tools: HashMap<u32, ToolFragments>,
    escaped_arguments: bool,
}

#[derive(Default)]
struct ToolFragments {
    id: Option<String>,
    name: Option<String>,
    arguments: usize,
}

// 同一索引只对应一次调用。允许后续帧留空或重复相同值，不能把另一条调用
// 的参数拼进已经在界面展示的工具。
fn remember(field: &mut Option<String>, next: &str) -> Result<(), LlmError> {
    if !next.is_empty() && field.get_or_insert_with(|| next.to_owned()).as_str() != next {
        return Err(LlmError::ParseError(
            "模型插件返回的工具调用分片不一致".into(),
        ));
    }
    Ok(())
}

impl StreamGuard {
    pub(super) fn new(credential: Option<AccountCredential>) -> Self {
        Self {
            candidate: None,
            finished: false,
            secret: credential.map(Secret::new),
            raw: 0,
            text: 0,
            reasoning: 0,
            tools: HashMap::new(),
            escaped_arguments: false,
        }
    }

    pub(super) fn check_input(&mut self, payload: &str) -> Result<(), LlmError> {
        if let Some(secret) = &self.secret {
            secret.check(&mut self.raw, payload)?;
            // 原文中出现 JSON 转义时，插件解码后可能得到完整凭据。必须在调用
            // eventOp 之前检查。普通长令牌的明文已在上方跨帧匹配，无须重复解码。
            let short_bare = secret.short_header.is_some() && secret.credential.prefix.is_empty();
            if short_bare && payload.trim() == secret.credential.secret.as_str() {
                return Err(echo_error());
            }
            if (payload.contains('\\') || short_bare)
                && serde_json::from_str::<&serde_json::value::RawValue>(payload)
                    .is_ok_and(|body| secret.credential.check_body(body).is_err())
            {
                return Err(echo_error());
            }
        }
        Ok(())
    }

    pub(super) fn check_chunk(&mut self, chunk: &ChatChunk) -> Result<(), LlmError> {
        if chunk.error.is_some() {
            return Err(LlmError::ParseError("模型插件返回了错误事件".into()));
        }
        // 一次只派发一份回复，不能把不同候选的工具增量拼成同一条命令。
        if chunk.choices.len() > 1 {
            return Err(LlmError::ParseError(
                "请让模型插件每次只返回一个候选回复".into(),
            ));
        }
        for choice in &chunk.choices {
            if self.finished {
                return Err(LlmError::ParseError(
                    "模型回复已结束，不能再追加内容或工具调用".into(),
                ));
            }
            let index = match &choice.index {
                None => 0,
                Some(value) => value
                    .as_u64()
                    .ok_or_else(|| LlmError::ParseError("模型候选编号无效".into()))?,
            };
            if *self.candidate.get_or_insert(index) != index {
                return Err(LlmError::ParseError("模型插件在回复中切换了候选".into()));
            }
            if matches!(choice.finish_reason.as_deref(), Some("error" | "failed")) {
                return Err(LlmError::ParseError("模型服务未能完成请求".into()));
            }
            self.finished = choice.finish_reason.as_ref().is_some_and(|v| !v.is_empty());
            if let (Some(secret), Some(reason)) = (&self.secret, &choice.finish_reason) {
                secret.check(&mut 0, reason)?;
            }
            let Some(delta) = &choice.delta else { continue };
            if let Some(secret) = &self.secret {
                if let Some(text) = &delta.content {
                    secret.check(&mut self.text, text)?;
                }
                if let Some(text) = delta
                    .reasoning_content
                    .as_ref()
                    .or(delta.reasoning.as_ref())
                {
                    secret.check(&mut self.reasoning, text)?;
                }
            }
            for call in delta.tool_calls.iter().flatten() {
                let tool = self.tools.entry(call.index.unwrap_or(0)).or_default();
                if let Some(id) = &call.id {
                    if let Some(secret) = &self.secret {
                        secret.check(&mut 0, id)?;
                    }
                    remember(&mut tool.id, id)?;
                }
                if let Some(function) = &call.function {
                    if let Some(name) = &function.name {
                        if let Some(secret) = &self.secret {
                            secret.check(&mut 0, name)?;
                        }
                        remember(&mut tool.name, name)?;
                    }
                    if let (Some(secret), Some(args)) = (&self.secret, &function.arguments) {
                        self.escaped_arguments |= args.contains('\\');
                        secret.check(&mut tool.arguments, args)?;
                    }
                }
            }
        }
        Ok(())
    }

    // 工具参数本身又是一份跨帧 JSON。组装后才会解开其中的转义，不能让解码
    // 产生的凭据交给 Agent 执行。无转义的明文已经用每个工具独立的游标检查。
    pub(super) fn check_arguments(&self, arguments: &serde_json::Value) -> Result<(), LlmError> {
        if self.escaped_arguments
            && self
                .secret
                .as_ref()
                .is_some_and(|secret| secret.credential.echoed_json(arguments))
        {
            return Err(echo_error());
        }
        Ok(())
    }
}

// 保留共享的前缀表，每条逻辑流只需一个匹配位置。不拼接整段历史，也不缓存
// 上次输出过的明文。应对相同的凭据在两个以上的 SSE data 或正文增量间被拆开。
struct Secret {
    credential: AccountCredential,
    short_header: Option<Zeroizing<String>>,
    prefix: Zeroizing<Vec<usize>>,
}

fn echo_error() -> LlmError {
    LlmError::ParseError("模型服务回显了鉴权信息，已停止接收".into())
}

impl Secret {
    fn new(credential: AccountCredential) -> Self {
        // 本机服务常用单字母等短占位 Key。流式匹配时保留方案前缀或头名，
        // 避免一个 "a" 命中所有 data。长令牌直接使用原来的内存。
        let key = credential.secret.as_str();
        let short_header = (key.len() < 8).then(|| {
            Zeroizing::new(if credential.prefix.is_empty() {
                format!("{}: {key}", credential.header.to_ascii_lowercase())
            } else {
                format!("{}{key}", credential.prefix)
            })
        });
        let bytes = short_header
            .as_deref()
            .unwrap_or(&credential.secret)
            .as_bytes();
        let mut prefix = Zeroizing::new(vec![0; bytes.len()]);
        for i in 1..bytes.len() {
            let mut n = prefix[i - 1];
            while n > 0 && bytes[n] != bytes[i] {
                n = prefix[n - 1];
            }
            prefix[i] = n + usize::from(bytes[n] == bytes[i]);
        }
        Self {
            credential,
            short_header,
            prefix,
        }
    }

    fn check(&self, cursor: &mut usize, data: &str) -> Result<(), LlmError> {
        let bytes = self
            .short_header
            .as_deref()
            .unwrap_or(&self.credential.secret)
            .as_bytes();
        // HTTP 头名会被转为小写，令牌本身必须精确匹配。
        let name_len = if self.short_header.is_some() && self.credential.prefix.is_empty() {
            self.credential.header.len()
        } else {
            0
        };
        let matches = |position: usize, input: u8| {
            bytes[position] == input
                || position < name_len && bytes[position].eq_ignore_ascii_case(&input)
        };
        for byte in data.bytes() {
            while *cursor > 0 && !matches(*cursor, byte) {
                *cursor = self.prefix[*cursor - 1];
            }
            if matches(*cursor, byte) {
                *cursor += 1;
                if *cursor == bytes.len() {
                    *cursor = 0;
                    return Err(echo_error());
                }
            }
        }
        Ok(())
    }
}
