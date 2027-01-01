//! 文件管理器的服务只处理用户核对的文本或单项元信息。文件、路径和传输队列
//! 均留在宿主。即使插件声明了其他服务，也不能从这里申请文件选择器或句柄。
use futures::future::BoxFuture;
use serde_json::Value;

use super::{
    artifacts::valid_name, execution::Target, valid_label, ExtensionCall, ExtensionContext,
    PluginError, PluginManager, ProviderBinding, ProviderKind, Result,
};

fn source_name(name: &str) -> bool {
    let drive_prefix =
        matches!(name.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    valid_label(name) && !matches!(name, "." | "..") && !name.contains(['/', '\\']) && !drive_prefix
}

fn text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.contains('\0'))
}

fn check_input(kind: ProviderKind, input: &Value) -> Result<()> {
    // 先限定整个对象的形状，不能把额外字段带入多步协议。
    if input.as_object().is_some_and(|map| map.len() == 2)
        && input["name"].as_str().is_some_and(source_name)
        && match kind {
            ProviderKind::FilePreview | ProviderKind::FileEdit => text(&input["text"]),
            ProviderKind::FileTransfer => {
                matches!(input["direction"].as_str(), Some("upload" | "download"))
            }
            _ => false,
        }
    {
        return Ok(());
    }
    Err(PluginError::Invalid(
        "请重新选择一个文件或打开文本编辑器".into(),
    ))
}

fn check_result(kind: ProviderKind, result: &Value) -> Result<()> {
    let valid = result.as_object().is_some_and(|map| {
        match kind {
            // html 只通过现有隔离页面的宿主控件集展示。不接收脚本和操作列表。
            ProviderKind::FilePreview => {
                map.len() == 1 && (text(&result["text"]) || text(&result["html"]))
            }
            ProviderKind::FileEdit => map.len() == 1 && text(&result["text"]),
            ProviderKind::FileTransfer => {
                map.is_empty()
                    || map.len() == 1
                        && (result["name"].as_str().is_some_and(valid_name)
                            || result["deny"].as_str().is_some_and(valid_label))
            }
            _ => false,
        }
    });
    if !valid {
        return Err(PluginError::Invalid(
            "文件插件的结果格式或目标文件名无效".into(),
        ));
    }
    Ok(())
}

impl PluginManager {
    pub(crate) async fn run_file_service(
        &self,
        binding: &ProviderBinding,
        input: Value,
        request_id: String,
        before_guest: BoxFuture<'_, Result<()>>,
    ) -> Result<Value> {
        check_input(binding.kind, &input)?;
        let target = binding.target()?;
        let call = ExtensionCall::Provider(binding.kind);
        // 选择器和编辑器离开时也能通过 plugin_cancel 中止排队、网络和等待。
        let mut ticket = self
            .execution
            .start(request_id, Some(Target::from(&target)))?;
        let output = ticket
            .wait(self.invoke_extension_checked(
                &target,
                call,
                input,
                ExtensionContext::default(),
                Some(before_guest),
            ))
            .await?;
        check_result(binding.kind, &output.result)?;
        ticket
            .wait(self.verify_extension_target(&target, call))
            .await?;
        ticket.before_commit()?;
        Ok(output.result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{test_plugin_bundle, ExtensionTarget};
    use serde_json::json;
    use ProviderKind::{FileEdit, FilePreview, FileTransfer};

    #[test]
    fn file_services_never_pass_extra_host_fields_or_bytes_to_guests() {
        for kind in [FileEdit, FilePreview] {
            check_input(kind, &json!({"name":"文档.txt","text":"文字\n"})).unwrap();
            for bad in [
                json!({"name":"a","text":"\0"}),
                json!({"name":"a","text":"a","sessionId":"bad"}),
                json!({"name":"a","files":[]}),
                json!({"name":"a","direction":"download"}),
            ] {
                assert!(check_input(kind, &bad).is_err());
            }
        }
        for direction in ["download", "upload"] {
            check_input(
                FileTransfer,
                &json!({"direction":direction,"name":"文件.txt"}),
            )
            .unwrap();
            for name in [
                ".",
                "..",
                "a\n.txt",
                "C:x",
                "/etc/secret",
                r"..\secret",
                "content://1",
            ] {
                assert!(
                    check_input(FileTransfer, &json!({"direction":direction,"name":name})).is_err()
                );
            }
        }
        for bad in [
            json!({"name":"x","direction":"copy"}),
            json!({"name":"x","direction":"upload","text":"secret"}),
            json!({"name":"x","direction":"download","path":"secret"}),
            json!({"name":"x","direction":"download","base64":"YQ=="}),
        ] {
            assert!(check_input(FileTransfer, &bad).is_err());
        }
        assert!(check_input(ProviderKind::Memory, &json!({"name":"x","text":"secret"})).is_err());
    }

    #[test]
    fn file_service_results_cannot_write_execute_or_redirect() {
        check_result(FilePreview, &json!({"html":"<b>预览</b>"})).unwrap();
        check_result(FileEdit, &json!({"text":""})).unwrap();
        assert!(check_result(FileEdit, &json!({"html":"no"})).is_err());
        for kind in [FilePreview, FileEdit] {
            check_result(kind, &json!({"text":"草稿"})).unwrap();
            for bad in [
                json!({"text":null}),
                json!({"text":"\0"}),
                json!({"text":"x","save":true}),
                json!({"html":"x","script":"run()"}),
                json!({"html":"x","text":"y"}),
                json!({"text":"x","name":"path"}),
                json!(["x"]),
            ] {
                assert!(check_result(kind, &bad).is_err());
            }
        }
        for good in [
            json!({}),
            json!({"name":"新名字.txt"}),
            json!({"deny":"请先处理"}),
        ] {
            check_result(FileTransfer, &good).unwrap();
        }
        for bad in [
            json!({"name":null}),
            json!({"deny":" "}),
            json!({"deny":"no","name":"y"}),
            json!({"name":"x","target":"secret"}),
            json!({"text":""}),
            json!([]),
        ] {
            assert!(check_result(FileTransfer, &bad).is_err());
        }
        for name in [
            "",
            "C:x",
            "a:b",
            r"..\x",
            "a/b",
            "..",
            "a\u{202e}txt",
            "CON",
            "aux.txt",
            "LPT1",
            "COM².log",
            "x.",
        ] {
            assert!(check_result(FileTransfer, &json!({"name":name})).is_err());
        }
    }

    #[tokio::test]
    async fn file_service_handoff_rechecks_the_binding_and_original_session() {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let result = r#"{"result":{"text":"draft"}}"#;
        let code = format!(
            r#"(data (i32.const 8192) {result:?})
               (func (export "run") (param i32 i32) (result i32)
                 local.get 0 i32.const 2 i32.ne if unreachable end
                 i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
            n = result.len()
        );
        let bytes = test_plugin_bundle("file.test", "1.0.0", &code, |m| {
            m["api"] = json!("^2.7");
            m["permissions"] = json!({"required":["provider:fileEdit"],"optional":[]});
            m["services"] = json!({"providers":[{"kind":"fileEdit","op":2}]});
        });
        let preview = host
            .inspect(async { Ok(bytes.clone()) }, "inspect".into())
            .await
            .unwrap();
        let item = host
            .install(
                async { Ok(bytes) },
                preview.digest,
                None,
                vec!["provider:fileEdit".into()],
                "install".into(),
            )
            .await
            .unwrap();
        host.select_provider(FileEdit, String::new(), Some(ExtensionTarget::from(&item)))
            .await
            .unwrap();
        let binding = host.provider_binding(FileEdit).await.unwrap();
        let run = |same_session| {
            host.run_file_service(
                &binding,
                json!({"name":"a.txt","text":"abc"}),
                "file".into(),
                Box::pin(async move {
                    if same_session {
                        Ok(())
                    } else {
                        Err(PluginError::Conflict)
                    }
                }),
            )
        };
        assert_eq!(run(true).await.unwrap(), json!({"text":"draft"}));
        assert!(matches!(run(false).await, Err(PluginError::Conflict)));
        host.select_provider(FileEdit, binding.selection.clone(), None)
            .await
            .unwrap();
        assert!(matches!(run(true).await, Err(PluginError::Conflict)));
    }
}
