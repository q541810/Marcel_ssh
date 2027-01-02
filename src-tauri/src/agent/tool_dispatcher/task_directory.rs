//! 任务目录是已获准的远程起点，不是访问边界。只改写声明了远程语义的实际工具；
//! 原调用与插件提案各从未处理的参数独立解析一次，不从路径或命令文本猜测是否已处理。

use std::sync::Arc;

use super::{CallFacts, DispatchResult, Disposition, RiskAssessor, ToolCall, ToolDispatcher};
use crate::agent::hooks::tool::ToolChange;
use crate::agent::risk::{split_command_chain, Assessment};
use crate::agent::tools::{shell_escape, TaskDirectoryInput, TaskTarget, ToolContext};
use crate::error::AppError;
use crate::multi_host::{optional_host, resolve_connection, ResolvedTarget};

#[derive(Default)]
pub(in crate::agent) struct PreparedCall {
    pub(in crate::agent) change: Option<ToolChange>,
    original_target: Option<Arc<TaskTarget>>,
    pub(super) target: Option<Arc<TaskTarget>>,
}

impl ToolDispatcher {
    /// 插件只能看到原提案，不能拿到宿主拼好的命令再将它改派给另一台机器。
    pub(in crate::agent) async fn prepare_call(
        &self,
        original: &ToolCall,
        ctx: &mut ToolContext,
    ) -> Result<(Option<ToolCall>, PreparedCall), String> {
        ctx.verify_task_context().await.map_err(|e| e.to_string())?;
        let (initial, target) = self.bind_directory(original, ctx).await?;
        self.hooks
            .verify_workflow_target(original, target.as_deref())?;
        ctx.task_target = target.clone();
        let effective = initial.as_ref().unwrap_or(original);
        let Some((proposal, reason)) = self.propose_tool_change(original, effective, ctx).await?
        else {
            return Ok((
                initial,
                PreparedCall {
                    target,
                    ..Default::default()
                },
            ));
        };
        ctx.verify_task_context().await.map_err(|e| e.to_string())?;
        let (modified, final_target) = self.bind_directory(&proposal, ctx).await?;
        Ok((
            Some(modified.unwrap_or(proposal)),
            PreparedCall {
                change: Some(ToolChange {
                    original: initial.unwrap_or_else(|| original.clone()),
                    reason,
                }),
                original_target: target,
                target: final_target,
            },
        ))
    }

    async fn bind_directory(
        &self,
        call: &ToolCall,
        ctx: &ToolContext,
    ) -> Result<(Option<ToolCall>, Option<Arc<TaskTarget>>), String> {
        let Some(directory) = ctx.task_context.as_ref().and_then(|s| s.directory()) else {
            return Ok((None, None));
        };
        let Some(input) = self
            .registry
            .get(&call.name)
            .and_then(|t| t.task_directory_input())
        else {
            return Ok((None, None));
        };
        if ctx.local_side {
            return Ok((None, None));
        }
        // 只有 bash 实际识别 host。文件工具不会换机，不能让多余的 host 字段跳过解析。
        if input == TaskDirectoryInput::Command {
            if let Some(host) = optional_host(&call.arguments) {
                // 审批前只读白名单；禁止用会静默建连的 resolve_target 预取。
                let current = ctx.ssh.get_connection_id(&ctx.session_id).await;
                let selected = resolve_connection(&self.state, &host, current.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                if current.as_deref() != Some(selected.id.as_str()) {
                    return Ok((None, Some(Arc::new(TaskTarget::OtherHost(selected.id)))));
                }
            }
        }
        let Some((call, target)) = apply_directory(call, input, directory)? else {
            return Ok((None, None));
        };
        Ok((Some(call), Some(Arc::new(target))))
    }

    /// 预取与实际执行必须用同一对原始/生效调用、同一入口和各自最新的系统策略。
    pub(super) async fn resolve_prepared<'t>(
        &self,
        tc: &'t ToolCall,
        ctx: &mut ToolContext,
        prepared: Option<&PreparedCall>,
    ) -> Result<CallFacts<'t>, DispatchResult> {
        if ctx.task_context.is_some() && prepared.is_none() {
            return Err(DispatchResult::blocked(
                "工具尚未准备",
                "未能确认本次调用的任务上下文，未执行",
                Disposition::Deny,
            ));
        }
        verify_context(ctx).await?;
        if let Some(plan) = prepared {
            if let Some(change) = &plan.change {
                ctx.task_target = plan.original_target.clone();
                self.resolve_call(&change.original, ctx)?;
            }
            ctx.task_target = plan.target.clone();
        }
        self.resolve_call(tc, ctx)
    }
}

pub(super) async fn verify_context(ctx: &ToolContext) -> Result<(), DispatchResult> {
    ctx.verify_task_context()
        .await
        .map_err(|e| DispatchResult::blocked("任务上下文已失效", e.to_string(), Disposition::Deny))
}

impl ToolContext {
    pub(super) async fn verify_task_context(&self) -> Result<(), AppError> {
        if let Some(snapshot) = &self.task_context {
            snapshot.verify().await.map_err(|_| {
                AppError::Agent("任务目录或参考资料已失效，请重新确认后再试".into())
            })?;
        }
        Ok(())
    }

    pub(in crate::agent) fn check_task_target(
        &self,
        config_id: &str,
        current: bool,
    ) -> Result<(), AppError> {
        check_target(self.task_target.as_deref(), config_id, current)
    }

    pub(in crate::agent) async fn verify_task_target(
        &self,
        target: &ResolvedTarget,
    ) -> Result<(), AppError> {
        self.verify_task_context().await?;
        if self.task_target.is_some() {
            // 建连或借用可能等待了很久，复核真实会话，不再根据展示名重选机器。
            let live = self.ssh.get_connection_id(&target.session_id).await;
            check_live_target(
                self.task_target.as_deref(),
                &self.session_id,
                target,
                live.as_deref(),
            )?;
        }
        Ok(())
    }
}

fn check_live_target(
    expected: Option<&TaskTarget>,
    session: &str,
    target: &ResolvedTarget,
    live: Option<&str>,
) -> Result<(), AppError> {
    if live != Some(target.config_id.as_str()) {
        return Err(target_changed());
    }
    check_target(expected, &target.config_id, target.session_id == session)
}

fn target_changed() -> AppError {
    AppError::Agent("审批后目标机器已变化，未执行任务命令".into())
}

fn check_target(
    expected: Option<&TaskTarget>,
    config_id: &str,
    current: bool,
) -> Result<(), AppError> {
    match expected {
        Some(TaskTarget::Command(_)) if !current => Err(target_changed()),
        Some(TaskTarget::OtherHost(id)) if current || config_id != id.as_str() => {
            Err(target_changed())
        }
        _ => Ok(()),
    }
}

fn join_remote(directory: &str, path: &str) -> String {
    // 不用宿主 Path：Windows 分隔符不是远程分隔符；不折叠符号链接后的 ..。
    let separator = if directory.ends_with('/') { "" } else { "/" };
    format!("{directory}{separator}{path}")
}

/// 仅供系统规则追加复核。POSIX 的 `..` 不能越过根目录；宿主的 Path
/// 可能保留多余的 `..` 或按 Windows 分隔符拆分，不能拿来改写远程实参。
pub(super) fn risk_path(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

pub(super) fn apply_directory(
    call: &ToolCall,
    input: TaskDirectoryInput,
    directory: &str,
) -> Result<Option<(ToolCall, TaskTarget)>, String> {
    if !directory.starts_with('/') || directory.chars().any(char::is_control) {
        return Err("任务目录须为不含控制字符的远程绝对路径".into());
    }
    let key = match input {
        TaskDirectoryInput::Command => "command",
        TaskDirectoryInput::Directory(key) => key,
        TaskDirectoryInput::File | TaskDirectoryInput::SftpFile => "path",
    };
    let raw = match call.arguments.get(key) {
        None if matches!(input, TaskDirectoryInput::Directory(_)) && call.arguments.is_object() => {
            "."
        }
        Some(serde_json::Value::String(raw)) => raw.as_str(),
        _ => return Err(format!("工具参数 {key} 须为字符串")),
    };
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(format!("工具参数 {key} 不能为空或含有空字符"));
    }
    let (resolved, target) = if input == TaskDirectoryInput::Command {
        // 独立一行并在失败时退出整个 shell。`cd ... && cmd` 不能约束原文里的 ;、|| 或换行。
        let command = format!(
            "cd -P {} || exit 1\n{}",
            shell_escape(directory),
            raw.trim()
        );
        (command, TaskTarget::Command(raw.to_owned()))
    } else {
        if raw.starts_with('/') {
            return Ok(None);
        }
        let path = if raw == "." && matches!(input, TaskDirectoryInput::Directory(_)) {
            directory.to_owned()
        } else {
            join_remote(directory, raw)
        };
        let path = if input == TaskDirectoryInput::SftpFile {
            crate::util::validate_sftp_remote_path(&path).map_err(|e| e.to_string())?
        } else {
            path
        };
        (path, TaskTarget::Path(raw.to_owned()))
    };
    let mut effective = call.clone();
    effective.arguments[key] = resolved.into();
    Ok(Some((effective, target)))
}

/// 命令本身与宿主包装分别过系统规则。再将字面相对参数、重定向按起始目录投影给
/// 同一评估器，避免 `rm -rf etc` 在 / 下或 `>hosts` 在 /etc 下漏判。投影从不执行。
pub(super) fn command_risk(assessor: &RiskAssessor, directory: &str, raw: &str) -> Assessment {
    let mut risk = assessor.assess_command(raw);
    if risk.disposition == Disposition::Deny {
        return risk;
    }
    let Ok(segments) = split_command_chain(raw) else {
        return risk;
    };
    for segment in segments {
        if let Some(projected) = project_segment(&segment, directory) {
            risk = risk.worst(assessor.assess_command(&projected));
            if risk.disposition == Disposition::Deny {
                break;
            }
        }
    }
    risk
}

/// 在去引号之前划分重定向，避免把字符串里的 `>` 当成写入，或合并相邻的多次写入。
/// 命令链、引号完整性由风险评估器的 split_command_chain 先处理。
fn word_end(text: &str) -> usize {
    let mut quote = None;
    let mut chars = text.char_indices();
    while let Some((index, ch)) = chars.next() {
        match (quote, ch) {
            (None, ' ' | '\t' | '<' | '>') => return index,
            (None, '\'' | '"') => quote = Some(ch),
            (Some(open), _) if open == ch => quote = None,
            (None | Some('"'), '\\') => {
                chars.next();
            }
            _ => {}
        }
    }
    text.len()
}

/// 保留原命令、包装参数和子命令的位置，只追加待复核的路径；不凭工具名另设读写规则。
/// 例如 `systemctl status nginx` 的首个参数仍是 `status`，不会变成 `/work/status`。
fn project_segment(segment: &str, directory: &str) -> Option<String> {
    let mut rest = segment;
    let mut words = Vec::new();
    let mut extra = String::new();
    let mut redirect = None;
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.is_empty() || rest.starts_with('#') {
            break;
        }
        if rest.starts_with(['<', '>']) {
            redirect = Some(rest.starts_with('>') || rest.starts_with("<>"));
            rest = rest.trim_start_matches(['<', '>']);
            continue;
        }
        let (word, tail) = rest.split_at(word_end(rest));
        rest = tail;
        let write = match redirect.take() {
            Some(false) => continue,
            Some(true) => true,
            None => {
                // 紧贴操作符的纯数字是文件描述符，不是文件名。
                if tail.starts_with(['<', '>']) && word.bytes().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                words.push(word);
                if words.len() == 1 {
                    continue;
                }
                false
            }
        };
        let Some(path) = shell_words::split(word).ok().and_then(|mut w| w.pop()) else {
            continue;
        };
        if path.is_empty() || word.starts_with(['~', '$', '&']) {
            continue;
        }
        if !write && (path.starts_with(['/', '-']) || path.contains('=')) {
            continue;
        }
        let resolved = if path.starts_with('/') {
            risk_path(&path)
        } else {
            risk_path(&join_remote(directory, &path))
        };
        extra.push_str(if write { " > " } else { " " });
        extra.push_str(&shell_escape(&resolved));
    }
    if extra.is_empty() {
        return None;
    }
    // 独立 `>file` 也会创建或截断文件，给检查器提供一个无副作用的命令位置。
    if words.is_empty() {
        words.push(":");
    }
    Some(words.join(" ") + &extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::ToolRegistry;
    use serde_json::{json, Value};

    fn resolve(name: &str, arguments: Value, directory: &str) -> Result<ToolCall, String> {
        let call = ToolCall {
            id: "same-id".into(),
            name: name.into(),
            arguments,
        };
        let input = ToolRegistry::with_builtins()
            .get(name)
            .unwrap()
            .task_directory_input()
            .unwrap();
        Ok(apply_directory(&call, input, directory)?.map_or(call, |(effective, _)| effective))
    }

    #[test]
    fn paths_and_defaults_are_resolved_only_on_the_actual_remote_tool() {
        for name in ["read_file", "write_file", "edit_file", "view_image"] {
            let resolved =
                resolve(name, json!({"path":"sub/file", "host":"ignored"}), "/work/").unwrap();
            assert_eq!(resolved.id, "same-id");
            assert_eq!(resolved.arguments["path"], "/work/sub/file");
            assert_eq!(
                resolve(name, json!({"path":"/outside"}), "/work")
                    .unwrap()
                    .arguments["path"],
                "/outside"
            );
            assert!(resolve(name, json!({"path":""}), "/work").is_err());
        }
        for (name, field) in [("list_directory", "path"), ("search_files", "directory")] {
            assert_eq!(
                resolve(name, json!({}), "/work").unwrap().arguments[field],
                "/work"
            );
            assert_eq!(
                resolve(name, json!({field: "src"}), "/").unwrap().arguments[field],
                "/src"
            );
            assert!(resolve(name, json!({field: false}), "/work").is_err());
        }
        assert_eq!(
            resolve("read_file", json!({"path":"link/../x"}), "/work")
                .unwrap()
                .arguments["path"],
            "/work/link/../x"
        );
        assert_eq!(risk_path("/work/../../../etc/hosts"), "/etc/hosts");
        assert!(resolve("view_image", json!({"path":"../x"}), "/work").is_err());
        assert!(resolve("read_file", json!({"path":"x"}), "relative").is_err());
    }

    #[test]
    fn quote_the_directory_and_never_trust_a_model_supplied_prefix() {
        let raw = "cd -P '/tmp' || exit 1\nfalse || printf ok; pwd";
        let call = resolve(
            "bash",
            json!({"command":raw, "description":"check"}),
            "/a b's",
        )
        .unwrap();
        assert_eq!(
            call.arguments["command"],
            format!("cd -P '/a b'\\''s' || exit 1\n{raw}")
        );
        assert_eq!(call.arguments["description"], "check");
        assert!(resolve("bash", json!({"command":"   "}), "/work").is_err());
        assert!(resolve("bash", json!({"command":"pwd"}), "/a\nb").is_err());
    }

    #[test]
    fn approval_cannot_be_replayed_on_a_different_machine() {
        let same = TaskTarget::Command("pwd".into());
        let other = TaskTarget::OtherHost("b".into());
        assert!(check_target(Some(&same), "a", true).is_ok());
        assert!(check_target(Some(&other), "a", true).is_err());
        // 当前会话已断开，即使同一个配置能另建会话也不能转移工作目录。
        assert!(check_target(Some(&same), "a", false).is_err());
        assert!(check_target(Some(&other), "b", false).is_ok());
        assert!(check_target(None, "b", false).is_ok());

        // 模拟重名目标在等待审批时改指另一配置；检查不通过不能开始建连。
        let mut connects = 0;
        let result = check_target(Some(&other), "c", false).map(|()| connects += 1);
        assert!(result.is_err());
        assert_eq!(connects, 0);

        let target = ResolvedTarget {
            session_id: "second".into(),
            config_id: "b".into(),
            host_label: "same".into(),
        };
        assert!(check_live_target(Some(&other), "s", &target, Some("b")).is_ok());
        assert!(check_live_target(Some(&other), "s", &target, Some("c")).is_err());
        assert!(check_live_target(Some(&other), "s", &target, None).is_err());
        assert!(check_live_target(Some(&same), "s", &target, Some("b")).is_err());
    }

    #[test]
    fn projection_keeps_queries_and_quoted_data_distinct_from_writes() {
        let policy = crate::agent::risk::SecurityPolicy::from_user_settings(
            &["/work/logs".to_string()],
            180,
        );
        let assessor = RiskAssessor::new(policy);
        for raw in [
            "systemctl status nginx",
            "service nginx status",
            "printf '%s' 'x>logs/report'",
            r#"echo "x>logs/report""#,
            r"echo x\>logs/report",
            "echo ok # >logs/report",
            "cat <logs/report",
        ] {
            assert_eq!(
                command_risk(&assessor, "/work", raw).disposition,
                assessor.assess_command(raw).disposition,
                "{raw}"
            );
        }
        for raw in [
            "sudo systemctl status nginx",
            "systemctl restart nginx",
            "rm -rf /",
        ] {
            let original = assessor.assess_command(raw);
            let projected = command_risk(&assessor, "/work", raw);
            assert!(projected.disposition >= original.disposition, "{raw}");
            assert!(original.hits.iter().all(|hit| projected.hits.contains(hit)));
        }
        let expected = assessor.assess_command("echo x > /work/logs/report");
        assert_eq!(expected.disposition, Disposition::ForceApproval);
        for raw in [
            "echo x>logs/report>other",
            "echo x>other>logs/report",
            "printf x 2>>'logs/file name'>other",
            "echo x>logs/report<input",
            ">logs/report",
        ] {
            let actual = command_risk(&assessor, "/work", raw);
            assert_eq!(actual.disposition, expected.disposition, "{raw}");
            assert_eq!(actual.rule_id, expected.rule_id, "{raw}");
        }
    }

    #[test]
    fn command_risk_only_increases_and_uses_the_configured_protection() {
        let assessor = RiskAssessor::default();
        assert_eq!(
            command_risk(&assessor, "/tmp", "rm -rf /").disposition,
            Disposition::Deny
        );
        for raw in ["rm -rf etc", "rm -rf ../../../etc"] {
            assert_eq!(
                command_risk(&assessor, "/", raw).disposition,
                assessor.assess_command("rm -rf /etc").disposition
            );
        }
        for raw in [
            "echo x >hosts",
            "printf x>hosts",
            ">hosts",
            "echo x 2>> hosts",
        ] {
            assert_eq!(
                command_risk(&assessor, "/etc", raw).disposition,
                assessor.assess_command("echo x >/etc/hosts").disposition,
                "{raw}"
            );
        }
        assert_eq!(
            command_risk(&assessor, "/etc", "cat hosts").disposition,
            assessor.assess_command("cat /etc/hosts").disposition
        );
    }
}
