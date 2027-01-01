//! 同一宿主实际安装工具、服务、订阅者。三个模块都从自己的 WASM 缓冲区读取
//! 当前有效句柄，任何一环沿用上一个模块的编号都无法读到文件。
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::plugins::{
    test_plugin_bundle, ExchangeChange, ExchangeKind, ExtensionCall, ExtensionOutput,
    ExtensionTarget, Installed,
};

const CURRENT: &str = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx";
const SAVED: &str = "yyyyyyyy-yyyy-yyyy-yyyy-yyyyyyyyyyyy";

fn guest(steps: &[Value]) -> String {
    let mut data = String::new();
    let mut code = String::new();
    let mut offset = 8192;
    for (step, output) in steps.iter().enumerate() {
        let text = output.to_string();
        let n = text.len();
        writeln!(data, "(data (i32.const {offset}) {text:?})").unwrap();
        writeln!(code, "global.get $step i32.const {step} i32.eq if").unwrap();
        // 共享区的前 4096 字节会在每次 run 后清空，保存到客体自己的工作区。
        if let Some(at) = text.find(CURRENT) {
            writeln!(
                code,
                "i32.const 4096 local.get 1 call $file_id i32.const 36 memory.copy
                 i32.const {} i32.const 4096 i32.const 36 memory.copy",
                offset + at
            )
            .unwrap();
        }
        if let Some(at) = text.find(SAVED) {
            writeln!(
                code,
                "i32.const {} i32.const 4096 i32.const 36 memory.copy",
                offset + at
            )
            .unwrap();
        }
        writeln!(
            code,
            "i32.const {} global.set $step
             i32.const 0 i32.const {offset} i32.const {n} memory.copy
             i32.const {n} return end",
            step + 1
        )
        .unwrap();
        offset += n;
    }
    // 在这些测试输入中只有文件描述包含 UUID 格式的 id。查找 "id":"…"
    // 时跳过较短的能力标识，不依赖外层 JSON 字段顺序。
    format!(
        r#"
        {data}
        (global $step (mut i32) (i32.const 0))
        (func $file_id (param $len i32) (result i32) (local $i i32)
          loop
            local.get $i i32.const 43 i32.add local.get $len i32.gt_u if unreachable end
            local.get $i i32.load i32.const 0x22646922 i32.eq
            local.get $i i32.load16_u offset=4 i32.const 0x223a i32.eq i32.and
            local.get $i i32.load8_u offset=14 i32.const 45 i32.eq i32.and
            local.get $i i32.load8_u offset=42 i32.const 34 i32.eq i32.and
            if local.get $i i32.const 6 i32.add return end
            local.get $i i32.const 1 i32.add local.set $i
            br 0
          end
          unreachable)
        (func (export "run") (param i32 i32) (result i32) {code} unreachable)
    "#
    )
}

async fn install(
    host: &PluginManager,
    id: &str,
    services: Value,
    grants: &[&str],
    steps: &[Value],
) -> Installed {
    let bytes = test_plugin_bundle(id, "1.0.0", &guest(steps), |manifest| {
        manifest["api"] = json!("^2.5");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":grants,"optional":[]});
        manifest["services"] = services;
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, Uuid::new_v4().to_string())
        .await
        .unwrap();
    host.install(
        async { Ok(bytes) },
        preview.digest,
        None,
        grants.iter().copied().map(String::from).collect(),
        Uuid::new_v4().to_string(),
    )
    .await
    .unwrap()
}

async fn pipeline(
    host: &PluginManager,
    share: bool,
    receiver_reads: bool,
) -> Result<(ExtensionTarget, ExtensionOutput)> {
    let mut sender_grants = vec![
        "tool:edit",
        "require:image.edit",
        "publish:image.ready",
        FILES_READ,
        FILES_WRITE,
    ];
    if share {
        sender_grants.push(FILES_SHARE);
    }
    let sender = install(host, "example.sender", json!({
        "tools":[{"id":"edit","op":1,"name":"编辑","description":"编辑文件","parameters":{"type":"object"}}],
        "requires":[{"id":"image.edit","name":"编辑","version":"^1"}],
        "publishes":[{"id":"image.ready","name":"完成","version":"1.0.0"}],
    }), &sender_grants, &[
        json!({"file":{"op":"pick"}}),
        json!({"call":{"id":"image.edit","input":{},"files":[CURRENT]}}),
        json!({"emit":{"id":"image.ready","input":{},"files":[CURRENT]}}),
        json!({"result":{"text":"完成","files":[SAVED]}}),
    ]).await;
    let service = install(
        host,
        "example.editor",
        json!({
            "provides":[{"id":"image.edit","op":1,"name":"编辑","version":"1.1.0"}],
        }),
        &["provide:image.edit", FILES_READ, FILES_WRITE],
        &[
            json!({"file":{"op":"read","id":CURRENT,"offset":0,"length":3}}),
            json!({"file":{"op":"create","name":"output.txt","base64":"b2s="}}),
            json!({"result":{"done":true,"files":[CURRENT]}}),
        ],
    )
    .await;
    let mut observer_grants = vec!["subscribe:image.ready"];
    if receiver_reads {
        observer_grants.push(FILES_READ);
    }
    let subscriber = install(
        host,
        "example.observer",
        json!({
            "subscribes":[{"id":"image.ready","name":"完成","version":"^1","op":1}],
        }),
        &observer_grants,
        &[
            json!({"file":{"op":"read","id":CURRENT,"offset":0,"length":2}}),
            json!({"progress":{"message":"received","percent":100}}),
            json!({"result":{}}),
        ],
    )
    .await;
    for row in host.exchange_bindings().await.unwrap() {
        let (consumer, provider) = match row.kind {
            ExchangeKind::Capability => (&sender, &service),
            ExchangeKind::Event => (&subscriber, &sender),
            ExchangeKind::Component => unreachable!("文件转交示例不声明界面组件"),
        };
        host.select_exchange(ExchangeChange {
            consumer_id: consumer.manifest.id.clone(),
            consumer_revision: consumer.revision.clone(),
            kind: row.kind,
            id: row.id,
            selection: row.selection,
            plugin_id: Some(provider.manifest.id.clone()),
            revision: Some(provider.revision.clone()),
        })
        .await
        .unwrap();
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let picker = host.clone();
    let context = ExtensionContext {
        pick: Some(Arc::new(move || {
            let mut temp = picker.new_temp_file().unwrap();
            temp.write_all(b"abc").unwrap();
            Box::pin(async move { PluginFile::from_selection(temp, "chosen.txt") })
        })),
        progress: Some(Arc::new(move |p| tx.send(p.message).unwrap())),
        ..Default::default()
    };
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        host.invoke_extension(
            &ExtensionTarget::from(&sender),
            ExtensionCall::Tool("edit"),
            json!({"arguments":{}}),
            context,
        ),
    )
    .await
    .expect("嵌套服务和事件不应互相等待");
    if !share || !receiver_reads {
        assert!(rx.try_recv().is_err());
    }
    let output = output?;
    assert!(rx.try_recv().unwrap().contains("received"));
    assert_eq!(output.result, json!({"text":"完成"}));
    assert_eq!(output.files.len(), 1);
    assert_eq!(output.files[0].name, "output.txt");
    assert_eq!(std::fs::read(output.files[0].path()).unwrap(), b"ok");
    Ok((ExtensionTarget::from(&sender), output))
}

impl PluginManager {
    /// 用真实的跨包调用结果验证上层归档窗口，另装一个可切换但还没被选中的实现。
    pub(crate) async fn test_exchange_attachment(&self) -> (ExtensionTarget, ExtensionOutput) {
        install(
            self,
            "example.alternate",
            json!({"provides":[{"id":"image.edit","op":1,"name":"另一实现","version":"1.0.0"}]}),
            &["provide:image.edit"],
            &[json!({"result":{}})],
        )
        .await;
        pipeline(self, true, true).await.unwrap()
    }
}

#[tokio::test]
async fn real_wasm_passes_a_selected_file_to_a_service_then_emits_its_result() {
    for (share, reads) in [(true, true), (false, true), (true, false)] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let result = pipeline(&host, share, reads).await;
        if share && reads {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(PluginError::Denied(_))));
        }
    }
}
