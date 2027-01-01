//! 只分享这里生成、交给用户核对过的文本，不转发工具原始记录、命令、句柄或路径。
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::agent::{
    hooks::{
        tool::execution::{projection, public_text, search_projection},
        visible::shareable,
    },
    tools::ToolOutput,
};

pub(super) fn public_result(result: &Value) -> Option<String> {
    projection("", result, true)
}

pub(super) fn project(name: &str, output: &ToolOutput) -> Option<String> {
    if !output.success || output.image_paths.is_some() {
        return None;
    }
    if name == "connection_info" {
        // 地址、用户名和会话标识均不转交。
        let port = output
            .output
            .lines()
            .find_map(|line| line.strip_prefix("Port: "))?;
        return Some(json!({"connected":true,"port":port.parse::<u16>().ok()?}).to_string());
    }
    let data = output.metadata.as_ref()?;
    match name {
        "read_file" => read_page(&output.output, data),
        "search_files" => search_projection(&output.output, data),
        "list_directory" => directory(data),
        "system_info" => system(&output.output, data),
        "job_list" | "web_search" | "http_get" => projection(name, data, false),
        _ => None,
    }
}

fn directory(data: &Value) -> Option<String> {
    let mut entries = Vec::new();
    for entry in data["entries"].as_array()? {
        let name = entry["name"].as_str()?;
        if !public_text(name) || name.contains(['/', '\n', '\r']) {
            continue;
        }
        let kind = entry["kind"].as_str()?;
        if matches!(kind, "file" | "dir" | "symlink" | "other") {
            entries.push(json!({"name":name, "kind":kind, "size":entry["size"].as_u64()?}));
        }
    }
    Some(
        json!({
            "entries": entries, "totalEntries":data["total_entries"].as_u64()?,
            "nextOffset":data["next_offset"].as_u64(),
        })
        .to_string(),
    )
}

/// 只解析操作系统、CPU 和内存命令里的公开字段，不把主机名、地址、路由表、
/// 挂载点或整段终端输出交给插件。其他类别只给出行数。
fn system(body: &str, data: &Value) -> Option<String> {
    let category = data["category"].as_str()?;
    let mut fields = serde_json::Map::new();
    for line in body.lines() {
        let Some((key, value)) = line.split_once([':', '=']) else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if matches!(
            key,
            "PRETTY_NAME"
                | "VERSION_ID"
                | "Model name"
                | "CPU(s)"
                | "Architecture"
                | "Mem"
                | "Swap"
        ) && public_text(value)
        {
            fields.insert(key.to_owned(), json!(value));
        }
    }
    Some(json!({"category":category, "lines":body.lines().count(), "fields":fields}).to_string())
}

fn read_page(body: &str, data: &Value) -> Option<String> {
    let mut page = json!({
        "bytes":data["bytes"].as_u64()?, "totalLines":data["total_lines"].as_u64()?,
        "startLine":data["start_line"].as_u64()?, "endLine":data["end_line"].as_u64()?,
        "nextLine":data["next_line"].as_u64(),
    });
    // 必须看到完整文件才能排除截在两页间的私钥、二进制片段和多行凭据。
    if data["start_line"] != 1
        || data["returned_lines"] != data["total_lines"]
        || data["truncated"] != false
        || data["lossy_utf8"] != false
    {
        page["omitted"] = json!("仅提供文件概况，分页、截断或非 UTF-8 内容无法完整核对");
        return Some(page.to_string());
    }
    let withheld = |mut page: Value| {
        page["omitted"] = json!("仅提供文件概况，正文可能包含密钥或无法安全展示的内容");
        Some(page.to_string())
    };
    let path = data["path"]
        .as_str()?
        .rsplit('/')
        .next()?
        .to_ascii_lowercase();
    if matches!(
        path.as_str(),
        "shadow"
            | "gshadow"
            | ".netrc"
            | "credentials"
            | "environ"
            | "id_rsa"
            | "id_ed25519"
            | "id_dsa"
            | "id_ecdsa"
            | ".env"
    ) || path.starts_with(".env.")
        || path.ends_with(".key")
        || path.ends_with(".pem")
    {
        return withheld(page);
    }
    let numbered = data["show_line_numbers"].as_bool()?;
    let mut lines = Vec::new();
    let mut joined = Zeroizing::new(String::new());
    let mut hidden = 0;
    for (index, line) in body.lines().enumerate() {
        let text = if numbered && data["total_lines"] != 0 {
            line.strip_prefix(&format!("{:>6}: ", index + 1))?
        } else {
            line
        };
        let lower = Zeroizing::new(text.to_ascii_lowercase());
        // 单行出现敏感字段就不展示整篇，不能猜 YAML、续行、跨行引号的边界。
        // 再检查去除换行和行尾反斜杠的全文，避免被换行切开的凭据标记。
        joined.push_str(text.trim().trim_end_matches('\\'));
        if lower.contains("private key")
            || lower.contains("-----begin")
            || lower.contains("-----end")
            || lower.contains("<think")
            || text.chars().any(|c| c.is_control() && c != '\t')
            || text
                .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '/' | '_' | '-'))
                .any(|part| part.len() >= 64)
            || !shareable(text)
            || !shareable(&Zeroizing::new(format!("{text}:")))
        {
            return withheld(page);
        }
        if text.trim().is_empty() || public_text(text) {
            lines.push(text);
        } else {
            lines.push("[已隐藏]");
            hidden += 1;
        }
    }
    if !shareable(&joined) || Zeroizing::new(joined.to_ascii_lowercase()).contains("-----begin") {
        return withheld(page);
    }
    if data["total_lines"] == 0 {
        lines.clear();
    }
    page["text"] = json!(lines.join("\n"));
    page["hiddenLines"] = json!(hidden);
    Some(page.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_file_projection_only_shares_reviewable_complete_text() {
        let mut meta = json!({
            "bytes":51,"total_lines":2,"returned_lines":2,"start_line":1,
            "end_line":2,"next_line":null,"lossy_utf8":false,"truncated":false,
            "show_line_numbers":true,"path":"/private/real"
        });
        let text = read_page("     1: 服务就绪\n     2: /private/fixture\n", &meta).unwrap();
        assert!(text.contains("服务就绪") && text.contains("已隐藏"));
        assert!(!text.contains("fixture") && !text.contains("/private/real"));
        let key = read_page(
            "     1: -----BEGIN OPENSSH PRIVATE KEY-----\n     2: fixture\n",
            &meta,
        )
        .unwrap();
        assert!(key.contains("omitted") && !key.contains("fixture") && !key.contains("OPENSSH"));
        for first in [
            "password: |-",
            "token: >",
            "password=fixture",
            "password=\"part",
            "token=",
            "api_key: !tag",
            "pass\\",
        ] {
            let text =
                read_page(&format!("     1: {first}\n     2:   word=fixture\n"), &meta).unwrap();
            assert!(
                text.contains("omitted") && !text.contains("fixture"),
                "{first:?}"
            );
        }
        meta["truncated"] = json!(true);
        let truncated = read_page("     1: fixture", &meta).unwrap();
        assert!(truncated.contains("omitted") && !truncated.contains("fixture"));
        meta["truncated"] = json!(false);
        meta["start_line"] = json!(2);
        assert!(!read_page("fixture", &meta).unwrap().contains("fixture"));
    }

    #[test]
    fn nested_projections_exclude_paths_addresses_commands_and_non_public_results() {
        let output = ToolOutput::ok("", "Host: 192.168.2.3\nPort: 22\nAddress: 192.168.2.3:22");
        let text = project("connection_info", &output).unwrap();
        assert!(text.contains("22") && !text.contains("192.168"));
        let data = json!({"jobs":[{"status":"running","command":"private"}]});
        let output = ToolOutput::ok("", "private").with_metadata(data);
        assert!(!project("job_list", &output).unwrap().contains("private"));
        let text = directory(&json!({"total_entries":2,"path":"/private","entries":[
            {"name":"app.log","kind":"file","size":5,"permissions":1234},
            {"name":"/private","kind":"file","size":1}
        ]}))
        .unwrap();
        assert!(text.contains("app.log") && !text.contains("private") && !text.contains("1234"));
        let text = system(
            "Mem: 12 GB\nlink 192.168.2.3\nPRETTY_NAME=Test OS",
            &json!({"category":"all"}),
        )
        .unwrap();
        assert!(text.contains("12 GB") && text.contains("Test OS") && !text.contains("192.168"));
        assert!(public_result(&json!({"text":"private"})).is_none());
        assert!(public_result(&json!({"publicText":"ok","files":[]})).is_none());
        assert_eq!(
            public_result(&json!({"text":"private","publicText":"ok"})).unwrap(),
            "ok"
        );
    }
}
